use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{
        SaltString,
        rand_core::{OsRng, RngCore},
    },
};
use axum::{
    Json,
    extract::{FromRequestParts, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio::sync::Semaphore;

use crate::{
    db,
    web::{
        AppState,
        error::{ApiError, Result},
        json,
    },
};

const SESSION_SECONDS: i64 = 7 * 24 * 60 * 60;
const COOKIE: &str = "binbin_session";
pub(crate) const PASSWORD_BYTES: usize = 1024;
const RATE_WINDOW: Duration = Duration::from_secs(60);

pub fn token() -> String {
    let mut random = [0; 32];
    OsRng.fill_bytes(&mut random);
    URL_SAFE_NO_PAD.encode(random)
}

fn digest(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub fn username(value: &str) -> Option<String> {
    let value = value.trim();
    ((1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)))
    .then(|| value.to_ascii_lowercase())
}

pub async fn hash_password(password: String) -> anyhow::Result<String> {
    anyhow::ensure!(
        (1..=PASSWORD_BYTES).contains(&password.len()),
        "Password must be 1 to {PASSWORD_BYTES} bytes"
    );
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
            .map(|hash| hash.to_string())
            .map_err(|error| anyhow::anyhow!("Could not hash password: {error}"))
    })
    .await?
}

pub async fn revoke_user(db: &SqlitePool, user_id: &str) -> anyhow::Result<bool> {
    // Cascades and cleanup triggers execute in the same SQLite write transaction.
    let result = sqlx::query("DELETE FROM users WHERE id = ?")
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(result.rows_affected() != 0)
}

pub async fn set_password(db: &SqlitePool, name: &str, hash: String) -> anyhow::Result<bool> {
    let mut tx = db.begin().await?;
    let user: Option<String> =
        sqlx::query_scalar("UPDATE users SET password_hash = ? WHERE username = ? RETURNING id")
            .bind(hash)
            .bind(name)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(id) = &user {
        sqlx::query("DELETE FROM sessions WHERE user_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(user.is_some())
}

pub struct Auth {
    pub passwords: Arc<Semaphore>,
    attempts: Mutex<Attempts>,
    dummy_hash: String,
}

struct Attempts {
    total: VecDeque<Instant>,
    by_name: HashMap<String, VecDeque<Instant>>,
}

impl Auth {
    pub async fn new() -> anyhow::Result<Self> {
        Ok(Self {
            passwords: Arc::new(Semaphore::new(4)),
            attempts: Mutex::new(Attempts {
                total: VecDeque::new(),
                by_name: HashMap::new(),
            }),
            dummy_hash: hash_password(token()).await?,
        })
    }

    fn permit_attempt(&self, name: &str) -> Result<()> {
        let mut attempts = self.attempts.lock().expect("sign-in rate lock");
        let now = Instant::now();
        let cutoff = now.checked_sub(RATE_WINDOW);
        if let Some(cutoff) = cutoff {
            while attempts.total.front().is_some_and(|&t| t <= cutoff) {
                attempts.total.pop_front();
            }
            attempts.by_name.retain(|_, times| {
                while times.front().is_some_and(|&t| t <= cutoff) {
                    times.pop_front();
                }
                !times.is_empty()
            });
        }
        if attempts.total.len() >= 120 || attempts.by_name.get(name).map_or(0, VecDeque::len) >= 8 {
            return Err(rate_limit());
        }
        attempts.total.push_back(now);
        attempts
            .by_name
            .entry(name.to_owned())
            .or_default()
            .push_back(now);
        Ok(())
    }

    fn clear_name_attempt(&self, name: &str) {
        let mut attempts = self.attempts.lock().expect("sign-in rate lock");
        if let Some(times) = attempts.by_name.get_mut(name) {
            times.pop_back();
            if times.is_empty() {
                attempts.by_name.remove(name);
            }
        }
    }
}

fn rate_limit() -> ApiError {
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "sign_in_rate_limited",
        "Too many sign-in attempts. Try again in a minute.",
    )
    .retryable()
}

#[derive(Deserialize)]
pub struct Login {
    username: String,
    password: String,
}

#[derive(Clone, sqlx::FromRow)]
pub struct User {
    pub id: String,
    pub username: String,
}

const EXPECTED_OWNER: &str = "x-binbin-owner";

impl FromRequestParts<AppState> for User {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        let token = cookie_token(&parts.headers).ok_or_else(ApiError::unauthorized)?;
        let user = session_user(state, token)
            .await?
            .ok_or_else(ApiError::unauthorized)?;
        check_owner(&parts.headers, &user)?;
        Ok(user)
    }
}

/// The signed-in user id behind a request's session cookie, if any.
pub async fn viewer_id(state: &AppState, headers: &HeaderMap) -> sqlx::Result<Option<String>> {
    let Some(token) = cookie_token(headers) else {
        return Ok(None);
    };
    sqlx::query_scalar("SELECT user_id FROM sessions WHERE digest = ? AND expires_at > ?")
        .bind(digest(token))
        .bind(db::now())
        .fetch_optional(&state.db)
        .await
}

async fn session_user(state: &AppState, token: &str) -> Result<Option<User>> {
    Ok(sqlx::query_as(
        "SELECT users.id, users.username FROM sessions JOIN users ON sessions.user_id = users.id
         WHERE sessions.digest = ? AND sessions.expires_at > ?",
    )
    .bind(digest(token))
    .bind(db::now())
    .fetch_optional(&state.db)
    .await?)
}

fn check_owner(headers: &HeaderMap, user: &User) -> Result<()> {
    // Browser tabs share the cookie, while each workspace has its own draft.
    if headers
        .get(EXPECTED_OWNER)
        .is_some_and(|expected| expected.as_bytes() != user.id.as_bytes())
    {
        tracing::warn!(
            event = "auth.session_changed",
            user_id = %user.id,
            "Request rejected due to session owner mismatch"
        );
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "session_changed",
            "The signed-in account changed. The workspace is refreshing.",
        ));
    }
    Ok(())
}

fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(name, value)| (name == COOKIE && value.len() == 43).then_some(value))
}

fn session_cookie(state: &AppState, value: &str) -> HeaderValue {
    let secure = if state.config.public_url.scheme() == "https" {
        "; Secure"
    } else {
        ""
    };
    HeaderValue::from_str(&format!(
        "{COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={SESSION_SECONDS}{secure}"
    ))
    .expect("generated cookie is ASCII")
}

#[derive(sqlx::FromRow)]
struct Credentials {
    id: String,
    username: String,
    password_hash: String,
}

pub async fn login(
    State(state): State<AppState>,
    request: std::result::Result<Json<Login>, JsonRejection>,
) -> Result<Response> {
    let Login {
        username: name,
        password,
    } = json(request)?;
    let name = username(&name).unwrap_or_default();
    let permit = state
        .auth
        .passwords
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            tracing::warn!(
                event = "auth.login_rate_limited",
                username = %name,
                "Sign-in throttled by password verification concurrency limit"
            );
            rate_limit()
        })?;
    if let Err(error) = state.auth.permit_attempt(&name) {
        tracing::warn!(
            event = "auth.login_rate_limited",
            username = %name,
            "Sign-in rate limited"
        );
        return Err(error);
    }
    let account: Option<Credentials> =
        sqlx::query_as("SELECT id, username, password_hash FROM users WHERE username = ?")
            .bind(&name)
            .fetch_optional(&state.db)
            .await?;
    let hash = account.as_ref().map_or_else(
        || state.auth.dummy_hash.clone(),
        |user| user.password_hash.clone(),
    );
    let verified = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        password.len() <= PASSWORD_BYTES
            && PasswordHash::new(&hash).is_ok_and(|hash| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &hash)
                    .is_ok()
            })
    })
    .await
    .map_err(ApiError::storage)?;

    let invalid = || {
        tracing::warn!(
            event = "auth.login_failed",
            username = %name,
            "Sign-in failed"
        );
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Check your username and password.",
        )
    };
    let account = account.filter(|_| verified).ok_or_else(invalid)?;
    let value = token();
    // If a concurrent password change or account deletion won, the old hash cannot create a session.
    let result = sqlx::query(
        "INSERT INTO sessions(digest, user_id, expires_at)
         SELECT ?, id, ? FROM users WHERE id = ? AND password_hash = ?",
    )
    .bind(digest(&value))
    .bind(db::now() + SESSION_SECONDS * 1000)
    .bind(&account.id)
    .bind(account.password_hash)
    .execute(&state.db)
    .await?;
    if result.rows_affected() == 0 {
        return Err(invalid());
    }
    state.auth.clear_name_attempt(&name);
    tracing::info!(
        event = "auth.login",
        user_id = %account.id,
        username = %account.username,
        "User signed in"
    );
    Ok((
        [(header::SET_COOKIE, session_cookie(&state, &value))],
        session_info(&state, &account.id, &account.username),
    )
        .into_response())
}

pub async fn session(State(state): State<AppState>, user: User) -> Json<serde_json::Value> {
    session_info(&state, &user.id, &user.username)
}

fn session_info(state: &AppState, id: &str, username: &str) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "userId": id,
        "username": username,
        "limits": state.config.limits(),
        "serverTime": db::now(),
    }))
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<StatusCode> {
    if let Some(value) = cookie_token(&headers) {
        if headers.contains_key(EXPECTED_OWNER)
            && let Some(user) = session_user(&state, value).await?
        {
            check_owner(&headers, &user)?;
        }
        let user_id: Option<String> =
            sqlx::query_scalar("DELETE FROM sessions WHERE digest = ? RETURNING user_id")
                .bind(digest(value))
                .fetch_optional(&state.db)
                .await?;
        if let Some(user_id) = user_id {
            tracing::info!(event = "auth.logout", %user_id, "Revoked session");
        }
    }
    // Revocation is authoritative. A delayed cookie-clearing response could
    // erase a newer login cookie set by another tab.
    Ok(StatusCode::NO_CONTENT)
}
