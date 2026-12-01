use std::{io, time::Duration};

use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::StatusCode,
    routing::{MethodRouter, post},
};
use serde::Serialize;
use sqlx::{QueryBuilder, SqlitePool};
use tokio::{
    fs,
    io::{AsyncWriteExt, BufWriter},
    sync::OwnedRwLockWriteGuard,
    time::{Instant, timeout_at},
};
use tracing::Instrument;
use uuid::Uuid;

use crate::{
    auth::User,
    config::Config,
    db,
    storage::Reservation,
    web::{
        AppState,
        error::{ApiError, Result},
        multipart::{self, Multipart, Part},
    },
};

use super::{
    OwnedShare, Share,
    manifest::{self, ENVELOPE_PER_ENTRY, Validated},
};

const MAX_TIME: Duration = Duration::from_secs(30 * 60);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const STALE_AFTER_MS: i64 = MAX_TIME.as_millis() as i64 + 60_000;
pub(crate) const RETRY_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
const FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;

pub fn route(config: &Config) -> MethodRouter<AppState> {
    let overhead = config.max_entries * (ENVELOPE_PER_ENTRY + 1024) + 32 * 1024;
    let limit = usize::try_from(config.max_file_bytes)
        .unwrap_or(usize::MAX)
        .saturating_add(overhead);
    post(upload).layer(DefaultBodyLimit::max(limit))
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Missing,
    Receiving,
    Failed,
    Committed { share: Box<OwnedShare> },
    Revoked,
    Expired,
}

fn key_time(key: &str) -> Result<i64> {
    let (time, id) = key.split_once('-').ok_or_else(invalid_key)?;
    if time.len() != 13
        || !time.bytes().all(|b| b.is_ascii_digit())
        || id.len() != 36
        || Uuid::try_parse(id).is_err()
    {
        return Err(invalid_key());
    }
    time.parse().map_err(|_| invalid_key())
}

fn invalid_key() -> ApiError {
    ApiError::invalid("Use a timestamped UUID as the upload retry key.")
}

fn key_is_current(time: i64, now: i64) -> bool {
    (now - RETRY_WINDOW_MS..=now + FUTURE_SKEW_MS).contains(&time)
}

async fn status(state: &AppState, owner: &User, key: &str) -> Result<Status> {
    let time = key_time(key)?;
    let record: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT state, share_id FROM upload_requests WHERE owner_id = ? AND retry_key = ?",
    )
    .bind(&owner.id)
    .bind(key)
    .fetch_optional(&state.db)
    .await?;
    let current = key_is_current(time, db::now());
    match record {
        Some((state, _)) if state == "receiving" => Ok(Status::Receiving),
        Some((state, _)) if state == "failed" && current => Ok(Status::Failed),
        Some((phase, share)) if phase == "committed" => {
            let Some(id) = share else {
                return Ok(Status::Revoked);
            };
            let share: Option<Share> = sqlx::query_as(concat!(
                "SELECT ",
                share_columns!(),
                " FROM shares WHERE id = ? AND owner_id = ? AND ",
                live!()
            ))
            .bind(id)
            .bind(&owner.id)
            .bind(db::now())
            .fetch_optional(&state.db)
            .await?;
            Ok(share.map_or(Status::Revoked, |share| Status::Committed {
                share: Box::new(share.owned(&state.public_origin)),
            }))
        }
        _ if !current => Ok(Status::Expired),
        _ => Ok(Status::Missing),
    }
}

pub async fn get_status(
    State(state): State<AppState>,
    owner: User,
    Path(key): Path<String>,
) -> Result<Json<Status>> {
    Ok(Json(status(&state, &owner, &key).await?))
}

pub async fn discard(
    State(state): State<AppState>,
    owner: User,
    Path(key): Path<String>,
) -> Result<Json<Status>> {
    let time = key_time(&key)?;
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    let now = db::now();
    if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM users WHERE id = ?)")
        .bind(&owner.id)
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(ApiError::unauthorized());
    }

    sqlx::query(
        "INSERT OR IGNORE INTO cleanup_jobs(object_key)
         SELECT object_key FROM upload_requests
         WHERE owner_id = ? AND retry_key = ? AND state = 'receiving' AND object_key IS NOT NULL",
    )
    .bind(&owner.id)
    .bind(&key)
    .execute(&mut *tx)
    .await?;

    // Keep a tombstone even when the previous POST has yet to claim its key.
    // A published share is preserved and returned to the browser.
    let discarded = sqlx::query(
        "INSERT INTO upload_requests(owner_id, retry_key, key_time, started_at, state)
         SELECT id, ?, ?, ?, 'committed' FROM users
         WHERE id = ? AND (
             ? OR EXISTS(SELECT 1 FROM upload_requests WHERE owner_id = users.id AND retry_key = ?)
         )
         ON CONFLICT(owner_id, retry_key) DO UPDATE SET state = 'committed', object_key = NULL
         WHERE upload_requests.state != 'committed'",
    )
    .bind(&key)
    .bind(time)
    .bind(now)
    .bind(&owner.id)
    .bind(key_is_current(time, now))
    .bind(&key)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if discarded.rows_affected() != 0 {
        tracing::info!(event = "upload.discarded", user_id = %owner.id, "Discarded upload draft");
    }
    Ok(Json(status(&state, &owner, &key).await?))
}

fn status_response(status: Status) -> Result<(StatusCode, Json<OwnedShare>)> {
    match status {
        Status::Committed { share } => Ok((StatusCode::OK, Json(*share))),
        Status::Receiving => Err(ApiError::new(
            StatusCode::CONFLICT,
            "upload_in_progress",
            "This upload is still being processed.",
        )
        .retryable()),
        Status::Revoked => Err(ApiError::new(
            StatusCode::GONE,
            "upload_revoked",
            "This upload is no longer active.",
        )),
        Status::Expired => Err(ApiError::new(
            StatusCode::GONE,
            "upload_expired",
            "This upload key has expired. Start a new draft and check that your clock is correct.",
        )),
        Status::Missing | Status::Failed => Err(ApiError::new(
            StatusCode::CONFLICT,
            "upload_retry",
            "The upload could not be claimed. Try again.",
        )
        .retryable()),
    }
}

async fn upload(
    State(state): State<AppState>,
    owner: User,
    request: Request,
) -> Result<(StatusCode, Json<OwnedShare>)> {
    let key = request
        .headers()
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(invalid_key)?
        .to_owned();
    let time = key_time(&key)?;
    match status(&state, &owner, &key).await? {
        Status::Missing | Status::Failed => {}
        existing => return status_response(existing),
    }
    let mut multipart = multipart::open(request)?;
    let slot = state
        .storage
        .uploads
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            tracing::warn!(
                event = "upload.busy",
                user_id = %owner.id,
                "Upload rejected because concurrency limit reached"
            );
            ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "uploads_busy",
                "The server is handling other uploads. Try again shortly.",
            )
            .retryable()
        })?;

    let mut share = Share::new(String::new(), "files", &owner);
    let guard = state.storage.write_guard(&share.id).await;
    let mut attempt = Attempt {
        id: share.id.clone(),
        db: state.db.clone(),
        guard: Some(guard),
    };
    // Take the writer lock before checking expiry. Maintenance can delete a
    // revoked retry record as soon as its window closes.
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    let now = db::now();
    if !key_is_current(time, now) {
        attempt.guard.take();
        return status_response(Status::Expired);
    }
    let claimed = sqlx::query(
        "INSERT INTO upload_requests(owner_id, retry_key, key_time, started_at, state, object_key)
         SELECT id, ?, ?, ?, 'receiving', ? FROM users WHERE id = ?
         ON CONFLICT(owner_id, retry_key) DO UPDATE SET state = 'receiving', object_key = excluded.object_key, started_at = excluded.started_at
         WHERE upload_requests.state = 'failed'",
    ).bind(&key).bind(time).bind(now).bind(&share.id).bind(&owner.id).execute(&mut *tx).await?;
    tx.commit().await?;
    if claimed.rows_affected() == 0 {
        attempt.guard.take();
        if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM users WHERE id = ?)")
            .bind(&owner.id)
            .fetch_one(&state.db)
            .await?
        {
            return Err(ApiError::unauthorized());
        }
        return status_response(status(&state, &owner, &key).await?);
    }

    tracing::info!(
        event = "upload.started",
        share_id = %share.id,
        user_id = %owner.id,
        "File upload started"
    );
    let span = tracing::Span::current();
    tokio::spawn(
        async move {
            // The request may disconnect during the filesystem rename or SQLite commit.
            // Keep ownership of the attempt until that outcome is durable.
            let _slot = slot;
            let received = receive(&state, &mut multipart, &share).await;
            let result = match received {
                Ok(manifest) => publish(&state, &owner, &key, &mut share, manifest).await,
                Err(error) => Err(error),
            };
            match result {
                Ok(()) => {
                    attempt.guard.take();
                    tracing::info!(
                        event = "share.created",
                        kind = "files",
                        share_id = %share.id,
                        user_id = %owner.id,
                        file_count = share.file_count,
                        total_bytes = share.total_bytes,
                        has_folders = share.has_folders,
                        "Created file share"
                    );
                    Ok((StatusCode::CREATED, Json(share.owned(&state.public_origin))))
                }
                Err(error) => {
                    tracing::warn!(
                        event = "upload.failed",
                        share_id = %share.id,
                        user_id = %owner.id,
                        code = error.code(),
                        status = error.status.as_u16(),
                        "File upload failed"
                    );
                    fail_receive(&state.db, &share.id).await?;
                    attempt.guard.take();
                    Err(error)
                }
            }
        }
        .instrument(span),
    )
    .await
    .map_err(ApiError::storage)?
}

async fn receive(state: &AppState, multipart: &mut Multipart, share: &Share) -> Result<Validated> {
    let deadline = Instant::now() + MAX_TIME;
    let max_manifest = state.config.max_entries * ENVELOPE_PER_ENTRY + 4096;
    let bytes = read_manifest(multipart, max_manifest, deadline).await?;
    let mut manifest = manifest::validate(&state.config, &bytes)?;
    let mut reservation = state
        .storage
        .reserve(manifest.total)
        .await
        .map_err(storage_error)?;
    let staging = state
        .storage
        .stage(&share.id)
        .await
        .map_err(storage_error)?;
    write_parts(
        multipart,
        &staging,
        &mut manifest,
        &mut reservation,
        state.config.max_file_bytes,
        deadline,
    )
    .await?;
    if Instant::now() >= deadline {
        return Err(timed_out());
    }
    state
        .storage
        .publish(&share.id)
        .await
        .map_err(storage_error)?;
    Ok(manifest)
}

fn timed_out() -> ApiError {
    ApiError::new(
        StatusCode::REQUEST_TIMEOUT,
        "upload_timeout",
        "The upload timed out. Your files can be retried.",
    )
    .retryable()
}

fn storage_error(error: io::Error) -> ApiError {
    if error.kind() == io::ErrorKind::StorageFull {
        ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "disk_full",
            "The server has insufficient free space. Try again when space is available.",
        )
        .retryable()
    } else {
        ApiError::storage(error)
    }
}

fn idle_deadline(deadline: Instant) -> Instant {
    deadline.min(Instant::now() + IDLE_TIMEOUT)
}

async fn next_part(form: &mut Multipart, deadline: Instant) -> Result<Option<(String, Part<'_>)>> {
    let Some(mut part) = timeout_at(idle_deadline(deadline), form.next_part())
        .await
        .map_err(|_| timed_out())?
        .map_err(multipart::parse_error)?
    else {
        return Ok(None);
    };
    let name = timeout_at(idle_deadline(deadline), multipart::part_name(&mut part))
        .await
        .map_err(|_| timed_out())??;
    Ok(Some((name, part)))
}

async fn next_chunk(part: &mut Part<'_>, deadline: Instant) -> Result<Option<bytes::Bytes>> {
    timeout_at(idle_deadline(deadline), part.next_data())
        .await
        .map_err(|_| timed_out())?
        .map_err(multipart::parse_error)
}

async fn read_manifest(form: &mut Multipart, max: usize, deadline: Instant) -> Result<Vec<u8>> {
    let (_, mut field) = next_part(form, deadline)
        .await?
        .filter(|(name, _)| name == "manifest")
        .ok_or_else(|| ApiError::invalid("The manifest must be the first part."))?;
    let mut bytes = Vec::new();
    while let Some(chunk) = next_chunk(&mut field, deadline).await? {
        if bytes.len() + chunk.len() > max {
            return Err(ApiError::limit(
                "The manifest exceeds the configured size limit.",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn write_parts(
    form: &mut Multipart,
    staging: &std::path::Path,
    manifest: &mut Validated,
    reservation: &mut Reservation,
    limit: u64,
    deadline: Instant,
) -> Result<()> {
    let mut total = 0u64;
    while let Some((name, mut part)) = next_part(form, deadline).await? {
        let index = manifest
            .expected
            .remove(&name)
            .ok_or_else(|| ApiError::invalid("An unexpected or duplicate file part was sent."))?;
        let entry = &manifest.entries[index];
        let path = staging.join(entry.file_key.as_ref().expect("file part has a key"));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .await
            .map_err(storage_error)?;
        let mut file = BufWriter::with_capacity(64 * 1024, file);
        let mut written = 0u64;
        while let Some(chunk) = next_chunk(&mut part, deadline).await? {
            written += chunk.len() as u64;
            total += chunk.len() as u64;
            if total > limit {
                return Err(
                    ApiError::limit("The uploaded bytes exceed the configured limit.")
                        .with_path(&entry.path),
                );
            }
            if written > entry.size as u64 {
                return Err(
                    ApiError::invalid("The uploaded file is larger than declared.")
                        .with_path(&entry.path),
                );
            }
            file.write_all(&chunk).await.map_err(storage_error)?;
        }
        if written != entry.size as u64 {
            return Err(
                ApiError::invalid("The uploaded file is smaller than declared.")
                    .with_path(&entry.path),
            );
        }
        file.flush().await.map_err(storage_error)?;
        file.get_ref().sync_all().await.map_err(storage_error)?;
        reservation.written(written);
    }
    if let Some(index) = manifest.expected.values().min() {
        return Err(
            ApiError::invalid("The declared file was missing from the upload.")
                .with_path(&manifest.entries[*index].path),
        );
    }
    Ok(())
}

async fn publish(
    state: &AppState,
    owner: &User,
    key: &str,
    share: &mut Share,
    manifest: Validated,
) -> Result<()> {
    share.title = manifest.title;
    share.created_at = db::now();
    share.expires_at = manifest.expires_in.from(share.created_at);
    share.file_count = manifest
        .entries
        .iter()
        .filter(|entry| entry.file_key.is_some())
        .count() as i64;
    share.total_bytes = manifest.total as i64;
    share.has_folders = manifest.has_folders;
    let mut tx = state.db.begin().await?;
    share.insert(&mut tx, owner).await?;
    for entries in manifest.entries.chunks(500) {
        QueryBuilder::new("INSERT INTO share_entries (id, share_id, path, kind, size, file_key) ")
            .push_values(entries, |mut row, entry| {
                row.push_bind(&entry.id)
                    .push_bind(&share.id)
                    .push_bind(&entry.path)
                    .push_bind(&entry.kind)
                    .push_bind(entry.size)
                    .push_bind(entry.file_key.as_deref());
            })
            .build()
            .persistent(false)
            .execute(&mut *tx)
            .await?;
    }
    let claimed = sqlx::query(
        "UPDATE upload_requests SET state = 'committed', object_key = NULL, share_id = ?
         WHERE owner_id = ? AND retry_key = ? AND state = 'receiving' AND object_key = ?",
    )
    .bind(&share.id)
    .bind(&owner.id)
    .bind(key)
    .bind(&share.id)
    .execute(&mut *tx)
    .await?;
    if claimed.rows_affected() != 1 {
        return Err(ApiError::new(
            StatusCode::GONE,
            "upload_revoked",
            "This upload is no longer active.",
        ));
    }
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn fail_receive(pool: &SqlitePool, object: &str) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let updated = sqlx::query(
        "UPDATE upload_requests SET state = 'failed', object_key = NULL WHERE state = 'receiving' AND object_key = ?",
    ).bind(object).execute(&mut *tx).await?;
    let failed = updated.rows_affected() != 0;
    if failed {
        sqlx::query("INSERT OR IGNORE INTO cleanup_jobs(object_key) VALUES (?)")
            .bind(object)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(failed)
}

struct Attempt {
    id: String,
    db: SqlitePool,
    guard: Option<OwnedRwLockWriteGuard<()>>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let Some(guard) = self.guard.take() else {
            return;
        };
        let pool = self.db.clone();
        let key = self.id.clone();
        tokio::spawn(
            async move {
                let _guard = guard;
                if let Err(error) = fail_receive(&pool, &key).await {
                    tracing::warn!(
                        event = "upload.interrupted_recovery_failed",
                        share_id = %key,
                        %error,
                        "Interrupted upload will be recovered"
                    );
                }
            }
            .in_current_span(),
        );
    }
}
