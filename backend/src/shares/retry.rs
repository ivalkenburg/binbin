use axum::http::HeaderMap;
use uuid::Uuid;

use crate::web::error::{ApiError, Result};

pub(crate) const WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
const FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;

pub(super) fn header_key(headers: &HeaderMap) -> Result<Option<&str>> {
    headers
        .get("idempotency-key")
        .map(|value| value.to_str().map_err(|_| invalid_key()))
        .transpose()
}

pub(super) fn key_time(key: &str) -> Result<i64> {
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

pub(super) fn invalid_key() -> ApiError {
    ApiError::invalid("Use a timestamped UUID as the retry key.")
}

pub(super) fn key_is_current(time: i64, now: i64) -> bool {
    (now - WINDOW_MS..=now + FUTURE_SKEW_MS).contains(&time)
}
