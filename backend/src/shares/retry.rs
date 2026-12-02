use axum::http::HeaderMap;
use uuid::Uuid;

use crate::web::error::{ApiError, Result};

pub(crate) const WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
const FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;

pub(super) struct RetryKey {
    pub(super) raw: String,
    pub(super) time: i64,
}

impl RetryKey {
    pub(super) fn from_headers(headers: &HeaderMap) -> Result<Option<Self>> {
        headers
            .get("idempotency-key")
            .map(|value| Self::parse(value.to_str().map_err(|_| invalid_key())?.to_owned()))
            .transpose()
    }

    pub(super) fn parse(raw: String) -> Result<Self> {
        let (time, id) = raw.split_once('-').ok_or_else(invalid_key)?;
        if time.len() != 13
            || !time.bytes().all(|b| b.is_ascii_digit())
            || id.len() != 36
            || Uuid::try_parse(id).is_err()
        {
            return Err(invalid_key());
        }
        let time = time.parse().map_err(|_| invalid_key())?;
        Ok(Self { raw, time })
    }

    pub(super) fn is_current(&self, now: i64) -> bool {
        (now - WINDOW_MS..=now + FUTURE_SKEW_MS).contains(&self.time)
    }
}

pub(super) fn invalid_key() -> ApiError {
    ApiError::invalid("Use a timestamped UUID as the retry key.")
}
