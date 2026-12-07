//! Redis connection and key helpers shared by the bot and worker.

use std::sync::LazyLock;

use redis::aio::ConnectionManager;
use sha2::{Digest, Sha256};

/// Open a reconnecting async connection manager for `REDIS_URL`.
///
/// # Errors
/// Returns the Redis error when the URL is malformed or unreachable.
pub async fn connect(url: &str) -> redis::RedisResult<ConnectionManager> {
    let client = redis::Client::open(url)?;
    ConnectionManager::new(client).await
}

/// Key of the download lock for one normalized URL.
#[must_use]
pub fn lock_key(normalized_url: &str) -> String {
    let digest = Sha256::digest(normalized_url.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("tytel:download-lock:{hex}")
}

static UNLOCK_SCRIPT: LazyLock<redis::Script> = LazyLock::new(|| {
    // Only the owner may release the lock; a lock that expired and was
    // re-acquired by another worker must not be deleted underneath it.
    redis::Script::new(
        "if redis.call('get', KEYS[1]) == ARGV[1] then \
             return redis.call('del', KEYS[1]) \
         else \
             return 0 \
         end",
    )
});

/// Acquire the per-URL lock, returning the owner token or `None` when
/// another worker holds it. `timeout_seconds` bounds how long a
/// crashed holder can block the URL.
///
/// # Errors
/// Returns the Redis error if the command fails.
pub async fn acquire_lock<C: redis::aio::ConnectionLike>(
    connection: &mut C,
    key: &str,
    owner: &str,
    timeout_seconds: u64,
) -> redis::RedisResult<Option<String>> {
    let options = redis::SetOptions::default()
        .conditional_set(redis::ExistenceCheck::NX)
        .with_expiration(redis::SetExpiry::EX(timeout_seconds as usize));
    let response: Option<String> = redis::cmd("SET")
        .arg(key)
        .arg(owner)
        .set_options(options)
        .query_async(connection)
        .await?;
    Ok(response.filter(|value| !value.is_empty()))
}

/// Release a lock acquired with [`acquire_lock`] (no-op for a stale
/// token that no longer owns the key).
///
/// # Errors
/// Returns the Redis error if the script fails.
pub async fn release_lock<C: redis::aio::ConnectionLike>(
    connection: &mut C,
    key: &str,
    owner: &str,
) -> redis::RedisResult<()> {
    let _: i64 = UNLOCK_SCRIPT
        .key(key)
        .arg(owner)
        .invoke_async(connection)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_keys_are_stable_and_distinct() {
        let first = lock_key("https://www.youtube.com/watch?v=abcDEF123");
        assert_eq!(first, lock_key("https://www.youtube.com/watch?v=abcDEF123"));
        assert_ne!(first, lock_key("https://www.youtube.com/watch?v=zzz"));
        assert!(first.starts_with("tytel:download-lock:"));
        assert_eq!(first.len(), "tytel:download-lock:".len() + 64);
    }
}
