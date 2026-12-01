use std::{
    fmt::Write,
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use async_zip::{Compression, ZipEntryBuilder, base::write::ZipFileWriter};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_lite::StreamExt;
use tokio::{
    io::{AsyncWrite, BufReader, duplex},
    sync::OwnedRwLockReadGuard,
    time::{Instant, Sleep},
};
use tokio_util::{compat::FuturesAsyncWriteCompatExt, io::ReaderStream};
use tracing::Instrument;

use crate::{
    storage::Storage,
    web::{
        AppState,
        error::{ApiError, Result},
    },
};

use super::{Entry, manifest};

const ARCHIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

async fn lock_share(state: &AppState, token: &str) -> Result<(String, OwnedRwLockReadGuard<()>)> {
    let id: String = sqlx::query_scalar("SELECT id FROM shares WHERE token = ? AND kind = 'files'")
        .bind(token)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(ApiError::missing)?;
    let guard = state.storage.read_guard(&id).await;
    // The caller rechecks metadata after taking the read guard; the lookup can race revocation.
    Ok((id, guard))
}

fn attachment(name: &str) -> HeaderValue {
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            write!(encoded, "%{byte:02X}").expect("write to string");
        }
    }
    HeaderValue::from_str(&format!(
        "attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}"
    ))
    .expect("generated attachment header is ASCII")
}

pub async fn file(
    State(state): State<AppState>,
    Path((token, entry_id)): Path<(String, String)>,
) -> Result<Response> {
    let (id, guard) = lock_share(&state, &token).await?;
    let entry: Entry = sqlx::query_as(
        "SELECT share_entries.id, share_entries.path, share_entries.kind, share_entries.size, share_entries.file_key
         FROM share_entries JOIN shares ON share_entries.share_id = shares.id
         WHERE shares.id = ? AND shares.token = ? AND share_entries.id = ? AND share_entries.kind = 'file'",
    ).bind(&id).bind(token).bind(entry_id).fetch_optional(&state.db).await?.ok_or_else(ApiError::missing)?;
    let key = entry.file_key.as_deref().ok_or_else(ApiError::missing)?;
    let file = state
        .storage
        .file(&id, key)
        .await
        .map_err(ApiError::storage)?;
    let stream = async_stream::stream! {
        let _guard = guard;
        let mut reader = ReaderStream::with_capacity(file, 64 * 1024);
        while let Some(chunk) = reader.next().await {
            yield chunk;
        }
    };
    let name = entry.path.rsplit('/').next().unwrap_or(&entry.path);
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::CONTENT_DISPOSITION, attachment(name)),
            (header::CONTENT_LENGTH, HeaderValue::from(entry.size)),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

pub async fn archive(State(state): State<AppState>, Path(token): Path<String>) -> Result<Response> {
    let (id, guard) = lock_share(&state, &token).await?;
    let slot = state
        .storage
        .archives
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            tracing::warn!(
                event = "archive.busy",
                share_id = %id,
                "Archive rejected because concurrency limit reached"
            );
            ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "archives_busy",
                "The server is preparing other archives. Try again shortly.",
            )
            .retryable()
        })?;
    let mut tx = state.db.begin().await?;
    let title: String = sqlx::query_scalar("SELECT title FROM shares WHERE id = ? AND token = ?")
        .bind(&id)
        .bind(token)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(ApiError::missing)?;
    let entries: Vec<Entry> = sqlx::query_as(
        "SELECT id, path, kind, size, file_key FROM share_entries WHERE share_id = ? ORDER BY path",
    )
    .bind(&id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    tracing::info!(
        event = "archive.started",
        share_id = %id,
        entry_count = entries.len(),
        "Started ZIP archive stream"
    );
    let (reader, writer) = duplex(128 * 1024);
    let span = tracing::Span::current();
    let task = tokio::spawn(
        async move {
            let (_guard, _slot) = (guard, slot);
            let writer = IdleTimeoutWriter::new(writer, ARCHIVE_IDLE_TIMEOUT);
            let result = tokio::time::timeout(
                Duration::from_secs(60 * 60),
                write_zip(&state.storage, &id, entries, writer),
            )
            .await
            .map_err(io::Error::other)
            .and_then(|result| result.map_err(io::Error::other));
            if let Err(error) = &result {
                tracing::warn!(
                    event = "archive.interrupted",
                    share_id = %id,
                    %error,
                    "ZIP stream interrupted"
                );
            }
            result
        }
        .instrument(span),
    );
    let stream = async_stream::stream! {
        let mut reader = ReaderStream::with_capacity(reader, 64 * 1024);
        while let Some(chunk) = reader.next().await {
            yield chunk;
        }
        if let Err(error) = task.await.map_err(io::Error::other).and_then(|result| result) {
            yield Err(error);
        }
    };
    let archive_name = archive_filename(&title);
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/zip"),
            ),
            (header::CONTENT_DISPOSITION, attachment(&archive_name)),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

struct IdleTimeoutWriter<W> {
    inner: W,
    timeout: Duration,
    sleep: Pin<Box<Sleep>>,
    armed: bool,
}

impl<W> IdleTimeoutWriter<W> {
    fn new(inner: W, timeout: Duration) -> Self {
        Self {
            inner,
            timeout,
            sleep: Box::pin(tokio::time::sleep(timeout)),
            armed: false,
        }
    }

    fn check_timeout(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if !self.armed {
            self.sleep.as_mut().reset(Instant::now() + self.timeout);
            self.armed = true;
        }
        if self.sleep.as_mut().poll(cx).is_ready() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "archive download timed out",
            ));
        }
        Ok(())
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for IdleTimeoutWriter<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write(cx, buf) {
            Poll::Ready(result) => {
                self.armed = false;
                Poll::Ready(result)
            }
            Poll::Pending => match self.check_timeout(cx) {
                Ok(()) => Poll::Pending,
                Err(error) => Poll::Ready(Err(error)),
            },
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_flush(cx) {
            Poll::Ready(result) => {
                self.armed = false;
                Poll::Ready(result)
            }
            Poll::Pending => match self.check_timeout(cx) {
                Ok(()) => Poll::Pending,
                Err(error) => Poll::Ready(Err(error)),
            },
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_shutdown(cx) {
            Poll::Ready(result) => {
                self.armed = false;
                Poll::Ready(result)
            }
            Poll::Pending => match self.check_timeout(cx) {
                Ok(()) => Poll::Pending,
                Err(error) => Poll::Ready(Err(error)),
            },
        }
    }
}

fn archive_filename(title: &str) -> String {
    let trimmed = title.trim();
    let base = if trimmed.len() >= 4
        && trimmed.as_bytes()[trimmed.len() - 4..].eq_ignore_ascii_case(b".zip")
    {
        trimmed[..trimmed.len() - 4].trim_end()
    } else {
        trimmed
    };
    let name = base.replace(['/', '\\'], "-");
    let name = name.trim_matches(['.', ' ']).trim();
    if name.is_empty() {
        "share.zip".to_owned()
    } else if manifest::is_reserved_stem(name) {
        format!("share-{name}.zip")
    } else {
        format!("{name}.zip")
    }
}

async fn write_zip(
    storage: &Storage,
    object: &str,
    entries: Vec<Entry>,
    writer: impl AsyncWrite + Unpin,
) -> anyhow::Result<()> {
    // Config caps file bytes, entry counts, and path lengths below classic ZIP offsets.
    let mut zip = ZipFileWriter::with_tokio(writer).force_no_zip64();
    for entry in entries {
        if let Some(key) = entry.file_key {
            let file = storage.file(object, &key).await?;
            let mut item = zip
                .write_entry_stream(ZipEntryBuilder::new(entry.path.into(), Compression::Stored))
                .await?
                .compat_write();
            let mut reader = BufReader::with_capacity(64 * 1024, file);
            tokio::io::copy_buf(&mut reader, &mut item).await?;
            item.into_inner().close().await?;
        } else {
            let name = entry.path + "/";
            zip.write_entry_whole(
                ZipEntryBuilder::new(name.into(), Compression::Stored)
                    .external_file_attribute(0x10),
                &[],
            )
            .await?;
        }
    }
    zip.close().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{IdleTimeoutWriter, archive_filename};
    use std::{io, time::Duration};
    use tokio::io::{AsyncWriteExt, duplex};

    #[test]
    fn sanitizes_archive_filenames_safely() {
        assert_eq!(archive_filename("handoff"), "handoff.zip");
        assert_eq!(archive_filename("bundle.zip"), "bundle.zip");
        assert_eq!(archive_filename("Bundle.ZIP"), "Bundle.zip");
        assert_eq!(archive_filename(".zip"), "share.zip");
        assert_eq!(archive_filename("   .ZIP  "), "share.zip");
        assert_eq!(archive_filename("..."), "share.zip");
        assert_eq!(archive_filename(".env"), "env.zip");
        assert_eq!(archive_filename("CON"), "share-CON.zip");
        assert_eq!(archive_filename("a/b\\c"), "a-b-c.zip");
        assert_eq!(archive_filename("😀a"), "😀a.zip");
        assert_eq!(archive_filename("   "), "share.zip");
    }

    #[tokio::test]
    async fn idle_timeout_writer_fails_when_reader_stalls() {
        let (_reader, writer) = duplex(16);
        let mut timed = IdleTimeoutWriter::new(writer, Duration::from_millis(30));
        let error = timed.write_all(&[0u8; 64]).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
