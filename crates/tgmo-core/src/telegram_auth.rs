//! Validation of Telegram Mini App `initData`.
//!
//! Telegram signs the URL-encoded init payload with an HMAC derived from the
//! bot token. Every Mini App API request is authenticated from this signed
//! payload; the server does not trust a user ID supplied separately.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::Sha256;
use thiserror::Error;
use url::form_urlencoded;

type HmacSha256 = Hmac<Sha256>;

const FUTURE_AUTH_SKEW_SECONDS: i64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramIdentity {
    pub user_id: i64,
    pub first_name: String,
    pub last_name: Option<String>,
    pub username: Option<String>,
    pub language_code: Option<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum InitDataError {
    #[error("initData is empty")]
    MissingInitData,
    #[error("hash is missing")]
    MissingHash,
    #[error("hash is not a 32-byte hex digest")]
    InvalidHashFormat,
    #[error("initData signature is invalid")]
    InvalidSignature,
    #[error("auth_date is missing or invalid")]
    InvalidAuthDate,
    #[error("initData has expired")]
    Expired,
    #[error("auth_date is in the future")]
    FutureAuthDate,
    #[error("duplicate initData field: {0}")]
    DuplicateField(String),
    #[error("user payload is missing or invalid")]
    InvalidUser,
    #[error("bot token is empty")]
    MissingBotToken,
}

#[derive(Debug, Deserialize)]
struct InitUser {
    id: i64,
    first_name: String,
    last_name: Option<String>,
    username: Option<String>,
    language_code: Option<String>,
}

/// Verify Telegram's HMAC signature before trusting any field.
///
/// The data-check-string contains every received field except `hash`, sorted
/// by key; a `signature` field, when present, remains part of the signed data.
/// The HMAC secret is `HMAC_SHA256(key = "WebAppData", message = bot_token)`.
pub fn validate_init_data(
    init_data: &str,
    bot_token: &str,
    now: DateTime<Utc>,
    max_age_seconds: u64,
) -> Result<TelegramIdentity, InitDataError> {
    if init_data.trim().is_empty() {
        return Err(InitDataError::MissingInitData);
    }
    if bot_token.trim().is_empty() {
        return Err(InitDataError::MissingBotToken);
    }

    let mut fields = BTreeMap::new();
    for (key, value) in form_urlencoded::parse(init_data.as_bytes()) {
        let key = key.into_owned();
        let value = value.into_owned();
        if fields.insert(key.clone(), value).is_some() {
            return Err(InitDataError::DuplicateField(key));
        }
    }

    let hash_hex = fields
        .get("hash")
        .filter(|hash| !hash.is_empty())
        .ok_or(InitDataError::MissingHash)?;
    let received_hash = hex::decode(hash_hex).map_err(|_| InitDataError::InvalidHashFormat)?;
    if received_hash.len() != 32 {
        return Err(InitDataError::InvalidHashFormat);
    }

    let data_check_string = fields
        .iter()
        .filter(|(key, _)| key.as_str() != "hash")
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("\n");

    // HMAC keys may be any length for HMAC-SHA256.
    let mut secret_mac =
        HmacSha256::new_from_slice(b"WebAppData").map_err(|_| InitDataError::MissingBotToken)?;
    secret_mac.update(bot_token.as_bytes());
    let secret_key = secret_mac.finalize().into_bytes();

    let mut payload_mac =
        HmacSha256::new_from_slice(&secret_key).map_err(|_| InitDataError::MissingBotToken)?;
    payload_mac.update(data_check_string.as_bytes());
    // verify_slice compares in constant time.
    payload_mac
        .verify_slice(&received_hash)
        .map_err(|_| InitDataError::InvalidSignature)?;

    let auth_date = fields
        .get("auth_date")
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or(InitDataError::InvalidAuthDate)?;
    let now_seconds = now.timestamp();
    if auth_date > now_seconds + FUTURE_AUTH_SKEW_SECONDS {
        return Err(InitDataError::FutureAuthDate);
    }
    if max_age_seconds > 0 && now_seconds.saturating_sub(auth_date) > max_age_seconds as i64 {
        return Err(InitDataError::Expired);
    }

    let user = fields
        .get("user")
        .ok_or(InitDataError::InvalidUser)
        .and_then(|raw| {
            serde_json::from_str::<InitUser>(raw).map_err(|_| InitDataError::InvalidUser)
        })?;
    if user.id <= 0 {
        return Err(InitDataError::InvalidUser);
    }

    Ok(TelegramIdentity {
        user_id: user.id,
        first_name: user.first_name,
        last_name: user.last_name,
        username: user.username,
        language_code: user.language_code,
    })
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    const TEST_TOKEN: &str = "123456:TEST_ONLY_TOKEN_abcdefghijklmnop";
    const AUTH_DATE: i64 = 1_800_000_000;
    // Generated independently with Python's hmac/hashlib for synthetic fields
    // that include a `signature` field. This guards the data-check-string and
    // secret-key ordering, including the fact that `signature` stays signed.
    const VALID_INIT_DATA: &str = "auth_date=1800000000&query_id=AAHdF6IQAAAAAN0XohDhrOrc&signature=synthetic-signature-value&user=%7B%22id%22%3A279058397%2C%22first_name%22%3A%22Vladislav%22%2C%22last_name%22%3A%22Kibenko%22%2C%22username%22%3A%22vdkfrost%22%2C%22language_code%22%3A%22ru%22%2C%22is_premium%22%3Atrue%7D&hash=c390c5a1f1616cd38c6c749da27c0f3484e6f9afa4cbbd898b0cdbbc16fae5a7";

    fn at(seconds: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(seconds, 0).single().unwrap()
    }

    #[test]
    fn validates_signed_payload_including_signature_field() {
        let identity =
            validate_init_data(VALID_INIT_DATA, TEST_TOKEN, at(AUTH_DATE + 10), 3_600).unwrap();
        assert_eq!(identity.user_id, 279_058_397);
        assert_eq!(identity.first_name, "Vladislav");
        assert_eq!(identity.last_name.as_deref(), Some("Kibenko"));
        assert_eq!(identity.username.as_deref(), Some("vdkfrost"));
        assert_eq!(identity.language_code.as_deref(), Some("ru"));
    }

    #[test]
    fn tampering_any_signed_field_is_rejected() {
        let tampered = VALID_INIT_DATA.replace("Vladislav", "Mallory");
        assert_eq!(
            validate_init_data(&tampered, TEST_TOKEN, at(AUTH_DATE + 10), 3_600),
            Err(InitDataError::InvalidSignature)
        );
        assert_eq!(
            validate_init_data(VALID_INIT_DATA, "wrong:token", at(AUTH_DATE + 10), 3_600),
            Err(InitDataError::InvalidSignature)
        );
    }

    #[test]
    fn expiration_and_future_timestamps_are_rejected() {
        assert_eq!(
            validate_init_data(VALID_INIT_DATA, TEST_TOKEN, at(AUTH_DATE + 3_601), 3_600),
            Err(InitDataError::Expired)
        );
        assert_eq!(
            validate_init_data(VALID_INIT_DATA, TEST_TOKEN, at(AUTH_DATE - 61), 3_600),
            Err(InitDataError::FutureAuthDate)
        );
    }

    #[test]
    fn missing_hash_and_duplicate_fields_are_rejected() {
        let without_hash = VALID_INIT_DATA
            .split("&hash=")
            .next()
            .expect("vector has hash");
        assert_eq!(
            validate_init_data(without_hash, TEST_TOKEN, at(AUTH_DATE + 10), 3_600),
            Err(InitDataError::MissingHash)
        );
        let duplicate = format!("{VALID_INIT_DATA}&auth_date={AUTH_DATE}");
        assert_eq!(
            validate_init_data(&duplicate, TEST_TOKEN, at(AUTH_DATE + 10), 3_600),
            Err(InitDataError::DuplicateField("auth_date".to_owned()))
        );
        assert_eq!(
            validate_init_data("", TEST_TOKEN, at(AUTH_DATE + 10), 3_600),
            Err(InitDataError::MissingInitData)
        );
    }
}
