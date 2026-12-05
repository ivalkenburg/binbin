// Every query that loads a `Share` selects these columns.
macro_rules! share_columns {
    () => {
        "id, owner_id, token, title, kind, created_at, file_count, total_bytes, line_count, has_folders, expires_at, open_count, last_opened_at"
    };
}

// Expired shares stay invisible even before maintenance deletes them.
macro_rules! live {
    () => {
        "(expires_at IS NULL OR expires_at > ?)"
    };
}

pub mod download;
mod manifest;
pub mod preview;
pub(crate) mod retry;
pub mod upload;

use std::time::Duration;

use axum::{
    Json,
    extract::{
        DefaultBodyLimit, Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{MethodRouter, get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sqlx::{QueryBuilder, Sqlite, Transaction};
use uuid::Uuid;

use crate::{
    auth::{self, User},
    config::Config,
    db,
    web::{
        AppState,
        error::{ApiError, Result},
        json,
    },
};

const OPEN_RECORD_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Share {
    pub id: String,
    #[serde(skip)]
    owner_id: String,
    #[serde(skip)]
    token: String,
    pub title: String,
    pub kind: String,
    pub created_at: i64,
    pub file_count: i64,
    pub total_bytes: i64,
    pub line_count: i64,
    pub has_folders: bool,
    pub expires_at: Option<i64>,
    // Only owners see open statistics.
    #[serde(skip)]
    open_count: i64,
    #[serde(skip)]
    last_opened_at: Option<i64>,
}

/// A preset lifetime chosen when creating or editing a share.
#[derive(Clone, Copy, Default, Deserialize)]
pub enum Expiry {
    #[serde(rename = "1h")]
    Hour,
    #[serde(rename = "1d")]
    Day,
    #[serde(rename = "7d")]
    Week,
    #[serde(rename = "30d")]
    Month,
    #[default]
    #[serde(rename = "never")]
    Never,
}

impl Expiry {
    pub fn from(self, now: i64) -> Option<i64> {
        const HOUR: i64 = 60 * 60 * 1000;
        match self {
            Self::Hour => Some(now + HOUR),
            Self::Day => Some(now + 24 * HOUR),
            Self::Week => Some(now + 7 * 24 * HOUR),
            Self::Month => Some(now + 30 * 24 * HOUR),
            Self::Never => None,
        }
    }
}

impl Share {
    fn new(title: String, kind: &str, owner: &User) -> Self {
        Self {
            id: Uuid::new_v4().simple().to_string(),
            owner_id: owner.id.clone(),
            token: auth::token(),
            title,
            kind: kind.to_owned(),
            created_at: db::now(),
            file_count: 0,
            total_bytes: 0,
            line_count: 0,
            has_folders: false,
            expires_at: None,
            open_count: 0,
            last_opened_at: None,
        }
    }

    async fn insert(&self, tx: &mut Transaction<'_, Sqlite>) -> Result<()> {
        sqlx::query(
            "INSERT INTO shares (id, owner_id, token, title, search_title, kind, created_at, file_count, total_bytes, line_count, has_folders, expires_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        ).bind(&self.id).bind(&self.owner_id).bind(&self.token).bind(&self.title)
            .bind(self.title.to_lowercase()).bind(&self.kind).bind(self.created_at)
            .bind(self.file_count).bind(self.total_bytes).bind(self.line_count).bind(self.has_folders)
            .bind(self.expires_at)
            .execute(&mut **tx).await.map_err(|error| {
                if error.as_database_error().is_some_and(|db| db.is_foreign_key_violation()) {
                    ApiError::unauthorized()
                } else {
                    error.into()
                }
            })?;
        Ok(())
    }

    fn owned(self, public_origin: &str, now: i64) -> OwnedShare {
        OwnedShare {
            url: format!("{public_origin}/s/{}", self.token),
            expires_in_ms: self.expires_at.map(|deadline| remaining_ms(deadline, now)),
            open_count: self.open_count,
            last_opened_at: self.last_opened_at,
            share: self,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedShare {
    #[serde(flatten)]
    pub share: Share,
    pub url: String,
    pub expires_in_ms: Option<i64>,
    pub open_count: i64,
    pub last_opened_at: Option<i64>,
}

#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    q: String,
    kind: Option<String>,
    #[serde(default)]
    sort: ShareSort,
    before: Option<String>,
    #[serde(default = "page_size")]
    limit: u32,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ShareSort {
    #[default]
    Newest,
    Oldest,
    NameAsc,
    NameDesc,
    ExpiringSoon,
    LastOpened,
    MostOpened,
}

impl ShareSort {
    fn column(self) -> &'static str {
        match self {
            Self::Newest | Self::Oldest => "created_at",
            Self::NameAsc | Self::NameDesc => "search_title",
            Self::ExpiringSoon => "coalesce(expires_at, 9223372036854775807)",
            Self::LastOpened => "coalesce(last_opened_at, 0)",
            Self::MostOpened => "open_count",
        }
    }

    fn ascending(self) -> bool {
        matches!(self, Self::Oldest | Self::NameAsc | Self::ExpiringSoon)
    }

    fn position(self, share: &Share) -> String {
        match self {
            Self::Newest | Self::Oldest => share.created_at.to_string(),
            Self::NameAsc | Self::NameDesc => URL_SAFE_NO_PAD.encode(share.title.to_lowercase()),
            Self::ExpiringSoon => share.expires_at.unwrap_or(i64::MAX).to_string(),
            Self::LastOpened => share.last_opened_at.unwrap_or_default().to_string(),
            Self::MostOpened => share.open_count.to_string(),
        }
    }

    fn apply<'a>(
        self,
        query: &mut QueryBuilder<'a, Sqlite>,
        before: Option<&'a str>,
    ) -> Result<()> {
        let column = self.column();
        let (direction, comparison) = if self.ascending() {
            (" ASC", ") > (")
        } else {
            (" DESC", ") < (")
        };
        if let Some(before) = before {
            let invalid = || ApiError::invalid("Invalid page cursor.");
            let (position, id) = before.rsplit_once(':').ok_or_else(invalid)?;
            let id = Uuid::try_parse(id)
                .map_err(|_| invalid())?
                .simple()
                .to_string();
            query
                .push(" AND (")
                .push(column)
                .push(", id")
                .push(comparison);
            if matches!(self, Self::NameAsc | Self::NameDesc) {
                let position = URL_SAFE_NO_PAD.decode(position).map_err(|_| invalid())?;
                query.push_bind(String::from_utf8(position).map_err(|_| invalid())?);
            } else {
                query.push_bind(position.parse::<i64>().map_err(|_| invalid())?);
            }
            query.push(", ").push_bind(id).push(")");
        }
        // Use the share ID to break ties in every order, including case-insensitive names.
        query
            .push(" ORDER BY ")
            .push(column)
            .push(direction)
            .push(", id")
            .push(direction);
        Ok(())
    }
}

fn page_size() -> u32 {
    40
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    items: Vec<OwnedShare>,
    next: Option<String>,
    total: i64,
    next_expiry_in_ms: Option<i64>,
    server_time: i64,
}

fn remaining_ms(deadline: i64, now: i64) -> i64 {
    (deadline - now).max(0)
}

fn filtered_shares<'a>(
    columns: &'static str,
    owner: &'a str,
    kind: Option<&'a str>,
    search: &'a str,
    now: i64,
) -> QueryBuilder<'a, Sqlite> {
    let mut query = QueryBuilder::new("SELECT ");
    query
        .push(columns)
        .push(" FROM shares WHERE owner_id = ")
        .push_bind(owner);
    if let Some(kind) = kind {
        query.push(" AND kind = ").push_bind(kind);
    }
    if !search.is_empty() {
        query
            .push(" AND instr(search_title, ")
            .push_bind(search)
            .push(") > 0");
    }
    query
        .push(" AND (expires_at IS NULL OR expires_at > ")
        .push_bind(now)
        .push(")");
    query
}

pub async fn list(
    State(state): State<AppState>,
    owner: User,
    query: std::result::Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Page>> {
    let Query(query) = query.map_err(|_| ApiError::invalid("Invalid search options."))?;
    if query.q.chars().count() > 120
        || !matches!(query.kind.as_deref(), None | Some("files" | "paste"))
        || !(1..=100).contains(&query.limit)
    {
        return Err(ApiError::invalid("Invalid search options."));
    }
    let kind = query.kind.as_deref();
    let search = query.q.trim().to_lowercase();
    let now = db::now();
    let mut list = filtered_shares(share_columns!(), &owner.id, kind, &search, now);
    query.sort.apply(&mut list, query.before.as_deref())?;
    let mut tx = state.db.begin().await?;
    let (total, next_expiry): (i64, Option<i64>) =
        filtered_shares("count(*), min(expires_at)", &owner.id, kind, &search, now)
            .build_query_as()
            .fetch_one(&mut *tx)
            .await?;
    let mut shares: Vec<Share> = if total == 0 {
        Vec::new()
    } else {
        list.push(" LIMIT ")
            .push_bind(query.limit + 1)
            .build_query_as()
            .fetch_all(&mut *tx)
            .await?
    };
    tx.commit().await?;
    let more = shares.len() > query.limit as usize;
    shares.truncate(query.limit as usize);
    let next = shares
        .last()
        .filter(|_| more)
        .map(|share| format!("{}:{}", query.sort.position(share), share.id));
    let server_time = db::now();
    Ok(Json(Page {
        items: shares
            .into_iter()
            .map(|share| share.owned(&state.public_origin, server_time))
            .collect(),
        next,
        total,
        next_expiry_in_ms: next_expiry.map(|deadline| remaining_ms(deadline, server_time)),
        server_time,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PasteDraft {
    #[serde(default)]
    title: String,
    text: String,
    language: String,
    #[serde(default)]
    expires_in: Expiry,
}

fn checked_title(input: &str) -> Result<&str> {
    let input = input.trim();
    if input.chars().count() > 120 || input.chars().any(char::is_control) {
        return Err(ApiError::invalid(
            "Use a share name of up to 120 characters without control characters.",
        ));
    }
    Ok(input)
}

pub(crate) fn title(input: &str, fallback: &str) -> Result<String> {
    let input = checked_title(input)?;
    if !input.is_empty() {
        return Ok(input.to_owned());
    }
    let fallback: String = fallback
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect();
    let fallback = fallback.trim();
    Ok(if fallback.is_empty() {
        "Untitled share".to_owned()
    } else {
        fallback.to_owned()
    })
}

fn count_lines(text: &str) -> i64 {
    let lines = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    let mut count = 1i64;
    let mut prev = 0u8;
    for byte in lines.bytes() {
        if byte == b'\r' || (byte == b'\n' && prev != b'\r') {
            count += 1;
        }
        prev = byte;
    }
    count
}

pub fn paste_route(config: &Config) -> MethodRouter<AppState> {
    // JSON can encode one byte as six ASCII bytes (e.g. "\u0000").
    post(create_paste).layer(DefaultBodyLimit::max(config.max_paste_bytes * 6 + 4096))
}

async fn create_paste(
    State(state): State<AppState>,
    owner: User,
    headers: HeaderMap,
    request: std::result::Result<Json<PasteDraft>, JsonRejection>,
) -> Result<(StatusCode, Json<OwnedShare>)> {
    let retry_key = retry::RetryKey::from_headers(&headers)?;
    let PasteDraft {
        title: input,
        text,
        language,
        expires_in,
    } = json(request)?;
    if text.len() > state.config.max_paste_bytes {
        return Err(ApiError::limit(
            "The paste exceeds the configured byte limit.",
        ));
    }
    if text.trim().is_empty() {
        return Err(ApiError::invalid(
            "Enter some text or code to create a share.",
        ));
    }
    if !matches!(
        language.as_str(),
        "text"
            | "bash"
            | "css"
            | "html"
            | "javascript"
            | "json"
            | "markdown"
            | "python"
            | "sql"
            | "typescript"
            | "yaml"
    ) {
        return Err(ApiError::invalid("Unknown paste language."));
    }
    // The text has a non-blank first line after trimming.
    let fallback: String = text
        .trim()
        .split(['\r', '\n'])
        .next()
        .unwrap_or_default()
        .chars()
        .take(60)
        .collect();
    let mut share = Share::new(title(&input, &fallback)?, "paste", &owner);
    share.expires_at = expires_in.from(share.created_at);
    share.line_count = count_lines(&text);
    let text_bytes = text.len();
    let mut tx = if retry_key.is_some() {
        // Serialize the key lookup and insert with other attempts for the same draft.
        state.db.begin_with("BEGIN IMMEDIATE").await?
    } else {
        state.db.begin().await?
    };
    if let Some(key) = &retry_key {
        let previous: Option<Option<String>> = sqlx::query_scalar(
            "SELECT share_id FROM paste_requests WHERE owner_id = ? AND retry_key = ?",
        )
        .bind(&owner.id)
        .bind(&key.raw)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(id) = previous {
            tx.commit().await?;
            if let Some(id) = id
                && let Some(share) = find_owned(&state, &owner, &id).await?
            {
                return Ok((
                    StatusCode::OK,
                    Json(share.owned(&state.public_origin, db::now())),
                ));
            }
            return Err(ApiError::new(
                StatusCode::GONE,
                "paste_retry_revoked",
                "The original paste is no longer active. Try again to create a new link.",
            ));
        }
        if !key.is_current(db::now()) {
            return Err(ApiError::new(
                StatusCode::GONE,
                "paste_retry_expired",
                "This retry has expired. Check Active shares before creating another link.",
            ));
        }
    }
    share.insert(&mut tx).await?;
    sqlx::query("INSERT INTO pastes(share_id, body, language) VALUES (?, ?, ?)")
        .bind(&share.id)
        .bind(text)
        .bind(&language)
        .execute(&mut *tx)
        .await?;
    if let Some(key) = retry_key {
        sqlx::query("INSERT INTO paste_requests (owner_id, retry_key, key_time, share_id) VALUES (?, ?, ?, ?)")
            .bind(&owner.id)
            .bind(key.raw)
            .bind(key.time)
            .bind(&share.id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    tracing::info!(
        event = "share.created",
        kind = "paste",
        share_id = %share.id,
        user_id = %owner.id,
        language = %language,
        line_count = share.line_count,
        bytes = text_bytes,
        "Created paste share"
    );
    Ok((
        StatusCode::CREATED,
        Json(share.owned(&state.public_origin, db::now())),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShareEdit {
    title: Option<String>,
    expires_in: Option<Expiry>,
}

pub fn item_route() -> MethodRouter<AppState> {
    get(get_owned)
        .patch(update)
        .delete(delete)
        .layer(DefaultBodyLimit::max(4096))
}

async fn find_owned(state: &AppState, owner: &User, id: &str) -> Result<Option<Share>> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        share_columns!(),
        " FROM shares WHERE id = ? AND owner_id = ? AND ",
        live!()
    ))
    .bind(id)
    .bind(&owner.id)
    .bind(db::now())
    .fetch_optional(&state.db)
    .await?)
}

async fn get_owned(
    State(state): State<AppState>,
    owner: User,
    Path(id): Path<String>,
) -> Result<Json<OwnedShare>> {
    let share = find_owned(&state, &owner, &id)
        .await?
        .ok_or_else(ApiError::missing)?;
    Ok(Json(share.owned(&state.public_origin, db::now())))
}

async fn update(
    State(state): State<AppState>,
    owner: User,
    Path(id): Path<String>,
    request: std::result::Result<Json<ShareEdit>, JsonRejection>,
) -> Result<Json<OwnedShare>> {
    let ShareEdit {
        title: input,
        expires_in,
    } = json(request)?;
    let next_title = input.as_deref().map(checked_title).transpose()?;
    if next_title.is_some_and(str::is_empty) {
        return Err(ApiError::invalid("Enter a share name."));
    }
    if next_title.is_none() && expires_in.is_none() {
        return Err(ApiError::invalid("Choose a change to save."));
    }
    // Sample the expiry clock after SQLite grants the write transaction.
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    let now = db::now();
    let share: Share = sqlx::query_as(concat!(
        "UPDATE shares SET title = coalesce(?, title), search_title = coalesce(?, search_title),
         expires_at = CASE WHEN ? THEN ? ELSE expires_at END
         WHERE id = ? AND owner_id = ? AND ",
        live!(),
        " RETURNING ",
        share_columns!()
    ))
    .bind(next_title)
    .bind(next_title.map(str::to_lowercase))
    .bind(expires_in.is_some())
    .bind(expires_in.and_then(|expiry| expiry.from(now)))
    .bind(&id)
    .bind(&owner.id)
    .bind(now)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(ApiError::missing)?;
    tx.commit().await?;
    tracing::info!(
        event = "share.updated",
        share_id = %share.id,
        user_id = %owner.id,
        renamed = next_title.is_some(),
        expires_at = share.expires_at,
        "Updated share"
    );
    Ok(Json(share.owned(&state.public_origin, db::now())))
}

async fn delete(
    State(state): State<AppState>,
    owner: User,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    let result = sqlx::query("DELETE FROM shares WHERE id = ? AND owner_id = ?")
        .bind(&id)
        .bind(&owner.id)
        .execute(&state.db)
        .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::missing());
    }
    tracing::info!(
        event = "share.deleted",
        share_id = %id,
        user_id = %owner.id,
        "Deleted share"
    );
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub size: i64,
    #[serde(skip)]
    pub file_key: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicShare {
    #[serde(flatten)]
    share: Share,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entries: Option<Vec<Entry>>,
}

async fn record_open(state: &AppState, headers: &HeaderMap, share_id: &str, owner_id: &str) {
    let record = async {
        if auth::viewer_id(state, headers)
            .await?
            .is_some_and(|viewer| viewer == owner_id)
        {
            return Ok(());
        }
        sqlx::query(
            "UPDATE shares SET open_count = open_count + 1,
             last_opened_at = max(coalesce(last_opened_at, ?1), ?1) WHERE id = ?2",
        )
        .bind(db::now())
        .bind(share_id)
        .execute(&state.open_stats_db)
        .await?;
        Ok::<_, sqlx::Error>(())
    };
    // A busy writer must not delay content that was already read successfully.
    match tokio::time::timeout(OPEN_RECORD_TIMEOUT, record).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::warn!(
                event = "share.open_not_confirmed",
                %share_id,
                %error,
                "Could not confirm share open count"
            );
        }
        Err(_) => {
            tracing::warn!(
                event = "share.open_not_confirmed",
                %share_id,
                "Could not confirm share open count before timeout"
            );
        }
    }
}

pub async fn public(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    method: Method,
) -> Result<Json<PublicShare>> {
    let mut tx = state.db.begin().await?;
    let share: Share = sqlx::query_as(concat!(
        "SELECT ",
        share_columns!(),
        " FROM shares WHERE token = ? AND ",
        live!()
    ))
    .bind(token)
    .bind(db::now())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(ApiError::missing)?;
    let (text, language, entries) = if share.kind == "paste" {
        let (body, language) =
            sqlx::query_as("SELECT body, language FROM pastes WHERE share_id = ?")
                .bind(&share.id)
                .fetch_one(&mut *tx)
                .await?;
        (Some(body), Some(language), None)
    } else {
        let entries = sqlx::query_as(
            "SELECT id, path, kind, size, file_key FROM share_entries WHERE share_id = ? ORDER BY path",
        )
        .bind(&share.id)
        .fetch_all(&mut *tx)
        .await?;
        (None, None, Some(entries))
    };
    tx.commit().await?;
    if method == Method::GET {
        record_open(&state, &headers, &share.id, &share.owner_id).await;
        tracing::info!(
            event = "share.viewed",
            share_id = %share.id,
            kind = %share.kind,
            "Viewed public share"
        );
    }
    Ok(Json(PublicShare {
        share,
        text,
        language,
        entries,
    }))
}

/// Serves a paste's text as plain text, for terminals and direct links.
pub async fn raw(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    method: Method,
) -> Result<Response> {
    let (id, owner_id, body): (String, String, String) = sqlx::query_as(concat!(
        "SELECT shares.id, shares.owner_id, pastes.body
         FROM shares JOIN pastes ON pastes.share_id = shares.id
         WHERE token = ? AND kind = 'paste' AND ",
        live!()
    ))
    .bind(token)
    .bind(db::now())
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(ApiError::missing)?;
    if method == Method::GET {
        record_open(&state, &headers, &id, &owner_id).await;
        tracing::info!(
            event = "share.viewed",
            share_id = %id,
            kind = "paste",
            raw = true,
            "Viewed raw paste"
        );
    }
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("sandbox; default-src 'none'"),
            ),
        ],
        body,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::count_lines;

    #[test]
    fn counts_lines_across_newline_styles() {
        for (sample, expected) in [
            ("hello", 1),
            ("hello\n", 1),
            ("hello\r\n", 1),
            ("hello\r", 2),
            ("a\nb\n", 2),
            ("a\r\nb\rc\n", 3),
            ("first\n\r", 3),
            ("a\r\r\nb", 3),
            ("a\n\nb", 3),
        ] {
            assert_eq!(count_lines(sample), expected, "{sample:?}");
        }
    }
}
