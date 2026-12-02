use std::{
    cmp::Ordering,
    fmt::Write,
    future::Future,
    io::{self, SeekFrom},
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use async_zip::{Compression, ZipEntryBuilder, base::write::ZipFileWriter};
use axum::{
    body::Body,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_lite::StreamExt;
use serde::Deserialize;
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWrite, BufReader, duplex},
    sync::OwnedRwLockReadGuard,
    time::{Instant, Sleep},
};
use tokio_util::{compat::FuturesAsyncWriteCompatExt, io::ReaderStream};
use tracing::Instrument;

use crate::{
    db,
    storage::Storage,
    web::{
        AppState,
        error::{ApiError, Result},
    },
};

use super::{Entry, manifest};

const ARCHIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

async fn lock_share(state: &AppState, token: &str) -> Result<(String, OwnedRwLockReadGuard<()>)> {
    let id: String = sqlx::query_scalar(concat!(
        "SELECT id FROM shares WHERE token = ? AND kind = 'files' AND ",
        live!()
    ))
    .bind(token)
    .bind(db::now())
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(ApiError::missing)?;
    let guard = state.storage.read_guard(&id).await;
    // The caller rechecks metadata after taking the read guard; the lookup can race revocation.
    Ok((id, guard))
}

#[derive(Deserialize)]
pub(crate) struct FileQuery {
    download: Option<String>,
}

impl FileQuery {
    fn force_download(&self) -> bool {
        self.download.as_deref().is_some_and(|value| {
            value.is_empty() || value == "1" || value.eq_ignore_ascii_case("true")
        })
    }
}

fn content_disposition(kind: &str, name: &str) -> HeaderValue {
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
        "{kind}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}"
    ))
    .expect("generated content-disposition header is ASCII")
}

fn inline_content_type(name: &str) -> Option<&'static str> {
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    if name.eq_ignore_ascii_case("Dockerfile")
        || matches!(
            ext.as_deref(),
            Some(
                "rs" | "toml"
                    | "ts"
                    | "tsx"
                    | "jsx"
                    | "md"
                    | "markdown"
                    | "yaml"
                    | "yml"
                    | "log"
                    | "ini"
                    | "conf"
                    | "cfg"
                    | "env"
                    | "sh"
                    | "bash"
                    | "zsh"
                    | "py"
                    | "go"
                    | "sql"
                    | "gitignore"
                    | "dockerfile"
            )
        )
    {
        return Some("text/plain");
    }
    mime_guess::from_path(name).first_raw().filter(|mime| {
        matches!(
            *mime,
            "application/pdf" | "application/json" | "application/xml" | "application/xhtml+xml"
        ) || ["text/", "image/", "audio/", "video/"]
            .iter()
            .any(|prefix| mime.starts_with(prefix))
    })
}

fn inline_csp(mime: &str) -> HeaderValue {
    if mime == "application/pdf" {
        // Allow the browser's native PDF viewer to embed the response.
        HeaderValue::from_static(
            "default-src 'none'; object-src 'self'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        )
    } else if mime.starts_with("video/") || mime.starts_with("audio/") {
        // Keep native media documents same-origin so byte-range seek requests are not blocked by CORS.
        HeaderValue::from_static(
            "default-src 'none'; media-src 'self'; style-src 'unsafe-inline'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        )
    } else {
        HeaderValue::from_static(
            "sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'; font-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteRange {
    Satisfiable { start: u64, end: u64 },
    Unsatisfiable,
}

fn is_ascii_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn cmp_decimal(left: &str, right: &str) -> Ordering {
    let left = left.trim_start_matches('0');
    let right = right.trim_start_matches('0');
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

fn parse_byte_range(headers: &HeaderMap, total_size: u64) -> Option<ByteRange> {
    if headers.contains_key(header::IF_RANGE) {
        return None;
    }
    let mut ranges = headers.get_all(header::RANGE).iter();
    let raw = ranges.next()?.to_str().ok()?;
    if ranges.next().is_some() {
        return None;
    }
    let (unit, spec) = raw.trim().split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") || spec.contains(',') {
        return None;
    }
    let (start_str, end_str) = spec.split_once('-')?;
    if (start_str.is_empty() && end_str.is_empty())
        || (!start_str.is_empty() && !is_ascii_digits(start_str))
        || (!end_str.is_empty() && !is_ascii_digits(end_str))
    {
        return None;
    }
    if start_str.is_empty() {
        if end_str.bytes().all(|byte| byte == b'0') || total_size == 0 {
            return Some(ByteRange::Unsatisfiable);
        }
        let start = end_str
            .parse::<u64>()
            .map_or(0, |suffix| total_size.saturating_sub(suffix));
        return Some(ByteRange::Satisfiable {
            start,
            end: total_size - 1,
        });
    }
    if !end_str.is_empty() && cmp_decimal(start_str, end_str).is_gt() {
        return None;
    }
    let Ok(start) = start_str.parse::<u64>() else {
        return Some(ByteRange::Unsatisfiable);
    };
    if start >= total_size {
        return Some(ByteRange::Unsatisfiable);
    }
    let last = total_size - 1;
    let end = if end_str.is_empty() {
        last
    } else {
        end_str.parse::<u64>().map_or(last, |end| end.min(last))
    };
    Some(ByteRange::Satisfiable { start, end })
}

pub(crate) async fn file(
    State(state): State<AppState>,
    Path((token, entry_id)): Path<(String, String)>,
    query: std::result::Result<Query<FileQuery>, QueryRejection>,
    headers: HeaderMap,
    method: Method,
) -> Result<Response> {
    let Query(query) = query.map_err(|_| ApiError::invalid("Invalid file options."))?;
    let force_download = query.force_download();
    let (id, guard) = lock_share(&state, &token).await?;
    let entry: Entry = sqlx::query_as(concat!(
        "SELECT share_entries.id, share_entries.path, share_entries.kind, share_entries.size, share_entries.file_key
         FROM share_entries JOIN shares ON share_entries.share_id = shares.id
         WHERE shares.id = ? AND shares.token = ? AND share_entries.id = ? AND share_entries.kind = 'file' AND ",
        live!()
    )).bind(&id).bind(token).bind(entry_id).bind(db::now()).fetch_optional(&state.db).await?.ok_or_else(ApiError::missing)?;
    let total_size =
        u64::try_from(entry.size).map_err(|_| ApiError::storage("negative entry size"))?;
    let key = entry.file_key.as_deref().ok_or_else(ApiError::missing)?;
    let range = if method == Method::GET {
        parse_byte_range(&headers, total_size)
    } else {
        None
    };
    let (status, start, length, content_range) = match range {
        Some(ByteRange::Unsatisfiable) => {
            drop(guard);
            let mut response = ApiError::new(
                StatusCode::RANGE_NOT_SATISFIABLE,
                "range_not_satisfiable",
                "The requested byte range is outside the file.",
            )
            .into_response();
            response
                .headers_mut()
                .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            response.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{total_size}"))
                    .expect("valid content-range header"),
            );
            return Ok(response);
        }
        Some(ByteRange::Satisfiable { start, end }) => (
            StatusCode::PARTIAL_CONTENT,
            start,
            end - start + 1,
            Some(
                HeaderValue::from_str(&format!("bytes {start}-{end}/{total_size}"))
                    .expect("valid content-range header"),
            ),
        ),
        None => (StatusCode::OK, 0, total_size, None),
    };
    let mut file = state
        .storage
        .file(&id, key)
        .await
        .map_err(ApiError::storage)?;
    let name = entry.path.rsplit('/').next().unwrap_or(&entry.path);
    let preview_type = if force_download {
        None
    } else {
        inline_content_type(name)
    };
    let (disposition, content_type) = match preview_type {
        Some(mime) if mime.starts_with("text/") => (
            "inline",
            HeaderValue::from_str(&format!("{mime}; charset=utf-8")).expect("valid MIME type"),
        ),
        Some(mime) => ("inline", HeaderValue::from_static(mime)),
        None => (
            "attachment",
            HeaderValue::from_static("application/octet-stream"),
        ),
    };
    let body = if method == Method::HEAD {
        drop(file);
        drop(guard);
        Body::empty()
    } else {
        tracing::info!(
            event = "file.served",
            share_id = %id,
            entry_id = %entry.id,
            disposition,
            content_type = %content_type.to_str().expect("ASCII MIME type"),
            bytes = length,
            partial = content_range.is_some(),
            "Served shared file"
        );
        if length == 0 {
            drop(file);
            drop(guard);
            Body::empty()
        } else {
            if start > 0 {
                file.seek(SeekFrom::Start(start))
                    .await
                    .map_err(ApiError::storage)?;
            }
            let capacity = usize::try_from(length).unwrap_or(usize::MAX).min(64 * 1024);
            let stream = async_stream::stream! {
                let _guard = guard;
                let mut reader = ReaderStream::with_capacity(file.take(length), capacity);
                while let Some(chunk) = reader.next().await {
                    yield chunk;
                }
            };
            Body::from_stream(stream)
        }
    };
    let mut response = (
        status,
        [
            (header::CONTENT_TYPE, content_type),
            (
                header::CONTENT_DISPOSITION,
                content_disposition(disposition, name),
            ),
            (header::ACCEPT_RANGES, HeaderValue::from_static("bytes")),
            (header::CONTENT_LENGTH, HeaderValue::from(length)),
        ],
        body,
    )
        .into_response();
    if let Some(content_range) = content_range {
        response
            .headers_mut()
            .insert(header::CONTENT_RANGE, content_range);
    }
    if let Some(mime) = preview_type {
        response
            .headers_mut()
            .insert(header::CONTENT_SECURITY_POLICY, inline_csp(mime));
    }
    Ok(response)
}

pub async fn archive(
    State(state): State<AppState>,
    Path(token): Path<String>,
    method: Method,
) -> Result<Response> {
    if method == Method::HEAD {
        let title: String = sqlx::query_scalar(concat!(
            "SELECT title FROM shares WHERE token = ? AND kind = 'files' AND ",
            live!()
        ))
        .bind(token)
        .bind(db::now())
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(ApiError::missing)?;
        let archive_name = archive_filename(&title);
        return Ok((
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/zip"),
                ),
                (
                    header::CONTENT_DISPOSITION,
                    content_disposition("attachment", &archive_name),
                ),
            ],
            Body::empty(),
        )
            .into_response());
    }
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
    let title: String = sqlx::query_scalar(concat!(
        "SELECT title FROM shares WHERE id = ? AND token = ? AND kind = 'files' AND ",
        live!()
    ))
    .bind(&id)
    .bind(token)
    .bind(db::now())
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
            (
                header::CONTENT_DISPOSITION,
                content_disposition("attachment", &archive_name),
            ),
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
    fn poll_with_timeout<T>(
        &mut self,
        cx: &mut Context<'_>,
        poll: impl FnOnce(&mut W, &mut Context<'_>) -> Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        match poll(&mut self.inner, cx) {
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

impl<W: AsyncWrite + Unpin> AsyncWrite for IdleTimeoutWriter<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_with_timeout(cx, |inner, cx| Pin::new(inner).poll_write(cx, buf))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_with_timeout(cx, |inner, cx| Pin::new(inner).poll_flush(cx))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_with_timeout(cx, |inner, cx| Pin::new(inner).poll_shutdown(cx))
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
    use super::{
        ByteRange, IdleTimeoutWriter, archive_filename, inline_content_type, inline_csp,
        parse_byte_range,
    };
    use axum::http::{HeaderMap, HeaderValue, header};
    use std::{io, time::Duration};
    use tokio::io::{AsyncWriteExt, duplex};

    fn range_headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn parses_byte_range_headers() {
        assert_eq!(parse_byte_range(&HeaderMap::new(), 100), None);
        assert_eq!(
            parse_byte_range(&range_headers("bytes=0-0"), 100),
            Some(ByteRange::Satisfiable { start: 0, end: 0 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=10-19"), 100),
            Some(ByteRange::Satisfiable { start: 10, end: 19 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=05-09"), 100),
            Some(ByteRange::Satisfiable { start: 5, end: 9 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=80-999"), 100),
            Some(ByteRange::Satisfiable { start: 80, end: 99 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=0-"), 100),
            Some(ByteRange::Satisfiable { start: 0, end: 99 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("BYTES=99-"), 100),
            Some(ByteRange::Satisfiable { start: 99, end: 99 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=-1"), 100),
            Some(ByteRange::Satisfiable { start: 99, end: 99 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=-100"), 100),
            Some(ByteRange::Satisfiable { start: 0, end: 99 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=-500"), 100),
            Some(ByteRange::Satisfiable { start: 0, end: 99 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=-99999999999999999999999999"), 100),
            Some(ByteRange::Satisfiable { start: 0, end: 99 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=5-99999999999999999999999999"), 100),
            Some(ByteRange::Satisfiable { start: 5, end: 99 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("  bytes=0-5\t"), 100),
            Some(ByteRange::Satisfiable { start: 0, end: 5 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=0000000000000000000000000-5"), 100),
            Some(ByteRange::Satisfiable { start: 0, end: 5 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=0-0"), 1),
            Some(ByteRange::Satisfiable { start: 0, end: 0 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=-1"), 1),
            Some(ByteRange::Satisfiable { start: 0, end: 0 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=1-"), 1),
            Some(ByteRange::Unsatisfiable)
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=0-"), u64::MAX),
            Some(ByteRange::Satisfiable {
                start: 0,
                end: u64::MAX - 1,
            })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=0-0"), u64::MAX),
            Some(ByteRange::Satisfiable { start: 0, end: 0 })
        );
        assert_eq!(
            parse_byte_range(&range_headers("bytes=-1"), u64::MAX),
            Some(ByteRange::Satisfiable {
                start: u64::MAX - 1,
                end: u64::MAX - 1,
            })
        );

        for unsatisfiable in [
            "bytes=100-",
            "bytes=100-120",
            "bytes=-0",
            "bytes=-000",
            "bytes=99999999999999999999999999-",
            "bytes=99999999999999999999999999-99999999999999999999999999",
            "bytes=99999999999999999999999999-999999999999999999999999999",
        ] {
            assert_eq!(
                parse_byte_range(&range_headers(unsatisfiable), 100),
                Some(ByteRange::Unsatisfiable),
                "{unsatisfiable}"
            );
        }
        for empty_unsatisfiable in [
            "bytes=0-",
            "bytes=0-0",
            "bytes=-0",
            "bytes=-1",
            "bytes=-99999999999999999999999999",
        ] {
            assert_eq!(
                parse_byte_range(&range_headers(empty_unsatisfiable), 0),
                Some(ByteRange::Unsatisfiable),
                "{empty_unsatisfiable}"
            );
        }
        for empty_ignored in ["bytes=5-2", "bytes=-", "items=0-0"] {
            assert_eq!(
                parse_byte_range(&range_headers(empty_ignored), 0),
                None,
                "{empty_ignored}"
            );
        }

        for ignored in [
            "items=0-5",
            "bytes=",
            "bytes=-",
            "bytes=20-10",
            "bytes=005-002",
            "bytes=99999999999999999999999999-5",
            "bytes=+1-5",
            "bytes=1-+5",
            "bytes=-+5",
            "bytes=a-b",
            "bytes=0-5, 10-15",
            "bytes=0-5,",
            "bytes=,0-5",
            "bytes=0-5-10",
            "bytes=--5",
            "bytes =0-5",
            "bytes=0 - 5",
        ] {
            assert_eq!(
                parse_byte_range(&range_headers(ignored), 100),
                None,
                "{ignored}"
            );
        }

        let mut non_ascii = HeaderMap::new();
        non_ascii.insert(
            header::RANGE,
            HeaderValue::from_bytes(b"bytes=0-\x80").unwrap(),
        );
        assert_eq!(parse_byte_range(&non_ascii, 100), None);

        let mut duplicate = range_headers("bytes=0-5");
        duplicate.append(header::RANGE, HeaderValue::from_static("bytes=6-10"));
        assert_eq!(parse_byte_range(&duplicate, 100), None);

        let mut with_if_range = range_headers("bytes=0-5");
        with_if_range.insert(header::IF_RANGE, HeaderValue::from_static("\"etag\""));
        assert_eq!(parse_byte_range(&with_if_range, 100), None);
    }

    #[test]
    fn guesses_supported_preview_types() {
        assert_eq!(inline_content_type("photo.png"), Some("image/png"));
        assert_eq!(inline_content_type("clip.mp4"), Some("video/mp4"));
        assert_eq!(inline_content_type("clip.webm"), Some("video/webm"));
        assert_eq!(inline_content_type("sound.mp3"), Some("audio/mpeg"));
        assert_eq!(inline_content_type("data.json"), Some("application/json"));
        for code in ["app.TS", "script.sh", "setup.sql", "Dockerfile", ".env"] {
            assert_eq!(inline_content_type(code), Some("text/plain"), "{code}");
        }
        for binary in ["archive.zip", "app.exe", "file.unknownbinext"] {
            assert_eq!(inline_content_type(binary), None, "{binary}");
        }
    }

    #[test]
    fn chooses_csp_for_inline_preview_types() {
        let pdf = inline_csp("application/pdf").to_str().unwrap().to_owned();
        assert!(!pdf.starts_with("sandbox;"));
        assert!(pdf.contains("object-src 'self'"));

        for media in ["video/mp4", "video/webm", "audio/mpeg"] {
            let csp = inline_csp(media).to_str().unwrap().to_owned();
            assert!(!csp.starts_with("sandbox;"), "{media}: {csp}");
            assert!(csp.contains("default-src 'none'"), "{media}: {csp}");
            assert!(csp.contains("media-src 'self'"), "{media}: {csp}");
            assert!(csp.contains("object-src 'none'"), "{media}: {csp}");
            assert!(csp.contains("frame-ancestors 'none'"), "{media}: {csp}");
            assert!(csp.contains("base-uri 'none'"), "{media}: {csp}");
            assert!(csp.contains("form-action 'none'"), "{media}: {csp}");
        }

        for sandboxed in ["text/html", "image/svg+xml", "text/plain"] {
            let csp = inline_csp(sandboxed).to_str().unwrap().to_owned();
            assert!(csp.starts_with("sandbox;"), "{sandboxed}: {csp}");
        }
    }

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
