//! One-shot quality selections backed by Redis.
//!
//! A link message is answered with a quality keyboard; the pending
//! request lives in Redis under a random 12-hex-char token until the
//! sender taps a button or the TTL expires. Claiming uses `GETDEL`, so
//! a double tap (or a tap racing the expiry) resolves to exactly one
//! download.

use rand::RngCore;
use redis::{aio::ConnectionLike, SetExpiry, SetOptions};
use serde::{Deserialize, Serialize};

pub const PENDING_KEY_PREFIX: &str = "tytel:pending-quality";
/// 6 random bytes rendered as 12 hex characters. Together with the
/// `tyq:<token>:<selection>` framing this stays well under Telegram's
/// 64-byte callback-data limit.
const TOKEN_BYTES: usize = 6;

/// A link waiting for its sender to pick a video quality.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDownload {
    pub chat_id: i64,
    /// Original link message; the download replies to it.
    pub message_id: i32,
    /// Only this user may pick the quality.
    pub user_id: u64,
    /// Already normalized by [`crate::url_utils`].
    pub url: String,
    pub max_duration: i64,
}

impl PendingDownload {
    fn to_json(&self) -> String {
        // Serialization of a plain struct cannot fail.
        serde_json::to_string(self).expect("pending download serializes")
    }

    fn from_json(raw: &[u8]) -> Option<Self> {
        serde_json::from_slice(raw).ok()
    }
}

fn key(token: &str) -> String {
    format!("{PENDING_KEY_PREFIX}:{token}")
}

fn hex_token() -> String {
    let mut bytes = [0u8; TOKEN_BYTES];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Store `pending` under a fresh random token and return the token.
///
/// The `NX` set means a (very unlikely) token collision never
/// overwrites someone else's pending request; a new token is minted.
///
/// # Errors
/// Returns the Redis error if the store fails.
pub async fn store_pending_download<C: ConnectionLike>(
    redis: &mut C,
    pending: &PendingDownload,
    ttl_seconds: u64,
) -> redis::RedisResult<String> {
    for _ in 0..3 {
        let token = hex_token();
        let options = SetOptions::default()
            .conditional_set(redis::ExistenceCheck::NX)
            .with_expiration(SetExpiry::EX(ttl_seconds as usize));
        let stored: Option<String> = redis::cmd("SET")
            .arg(key(&token))
            .arg(pending.to_json())
            .set_options(options)
            .query_async(redis)
            .await?;
        // `SET ... NX` answers OK on success and nil when the key
        // already exists; only the former owns the token.
        if stored.is_some() {
            return Ok(token);
        }
    }
    Err(redis::RedisError::from((
        redis::ErrorKind::UnexpectedReturnType,
        "could not allocate a pending-download token",
    )))
}

/// Atomically read and delete a pending request (one-shot selection).
///
/// Malformed tokens and corrupt values claim as `None`, so a callback
/// can never turn garbage into a job.
///
/// # Errors
/// Returns the Redis error if the operation fails.
pub async fn claim_pending_download<C: ConnectionLike>(
    redis: &mut C,
    token: &str,
) -> redis::RedisResult<Option<PendingDownload>> {
    if token.len() != TOKEN_BYTES * 2 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let raw: Option<Vec<u8>> = redis::cmd("GETDEL").arg(key(token)).query_async(redis).await?;
    Ok(raw.as_deref().and_then(PendingDownload::from_json))
}

/// Read a pending request without consuming it.
///
/// Used to check ownership before claiming: a stranger's tap must not
/// burn the sender's one-shot selection.
///
/// # Errors
/// Returns the Redis error if the operation fails.
pub async fn peek_pending_download<C: ConnectionLike>(
    redis: &mut C,
    token: &str,
) -> redis::RedisResult<Option<PendingDownload>> {
    let raw: Option<Vec<u8>> = redis::cmd("GET").arg(key(token)).query_async(redis).await?;
    Ok(raw.as_deref().and_then(PendingDownload::from_json))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending() -> PendingDownload {
        PendingDownload {
            chat_id: -100123,
            message_id: 42,
            user_id: 7,
            url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned(),
            max_duration: 600,
        }
    }

    #[test]
    fn json_round_trip() {
        let value = pending();
        assert_eq!(PendingDownload::from_json(value.to_json().as_bytes()), Some(value));
        assert_eq!(PendingDownload::from_json(b"{}"), None);
        assert_eq!(PendingDownload::from_json(b"[]"), None);
        assert_eq!(PendingDownload::from_json(b"{not json"), None);
    }

    #[test]
    fn tokens_are_twelve_hex_characters() {
        let token = hex_token();
        assert_eq!(token.len(), 12);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(hex_token(), token);
    }

    #[test]
    fn key_layout_is_stable() {
        assert_eq!(
            key("abcdef012345"),
            "tytel:pending-quality:abcdef012345"
        );
    }
}
