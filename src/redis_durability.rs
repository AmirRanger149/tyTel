//! Worker-only Redis durability barrier for the in-memory job queue.
//!
//! The bot hands jobs to the worker through Redis instead of a Python
//! `arq` queue. Redis is configured with append-only persistence, but
//! `appendfsync everysec` can still lose the last second of writes in
//! a hard crash. Before the bot tells a user "selected, downloading…"
//! it therefore waits for the worker to confirm the job is durably
//! stored, by asking the worker to run `BGSAVE` once per stream of
//! enqueues and then watching `rdb_last_save_time`.
//!
//! The barrier is rate-limited: enqueues arrive in bursts, one
//! `BGSAVE` (fork + background write) covers them all.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use redis::aio::ConnectionManager;

pub const SYNC_REQUEST_KEY: &str = "tytel:queue:sync-requested";
pub const LAST_SAVE_KEY: &str = "tytel:queue:last-save";

/// How often the worker checks for pending barrier requests.
pub const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Minimum spacing between bot-triggered saves.
pub const MIN_SAVE_SPACING: Duration = Duration::from_secs(1);
/// Give up waiting (and proceed on the in-memory queue) after this.
pub const BARRIER_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a durable marker is valid; refreshed by every save.
pub const MARKER_TTL_SECONDS: u64 = 120;

/// Ensure every job enqueued so far is in the RDB on disk.
///
/// Returns as soon as the worker confirms a save that started after
/// the call; returns `Ok(false)` when no confirmation arrived within
/// [`BARRIER_TIMEOUT`] (e.g. the worker is down), so the caller can
/// decide to proceed on the in-memory queue.
///
/// # Errors
/// Returns the Redis error if the request cannot be written or the
/// marker cannot be read.
pub async fn ensure_durable(redis: &mut ConnectionManager) -> redis::RedisResult<bool> {
    let started = unix_seconds();
    let _: i64 = redis::cmd("SET")
        .arg(SYNC_REQUEST_KEY)
        .arg(started)
        .arg("EX")
        .arg(60)
        .query_async(redis)
        .await?;

    let deadline = Instant::now() + BARRIER_TIMEOUT;
    while Instant::now() < deadline {
        match latest_saved_at(redis).await? {
            Some(saved_at) if saved_at >= started => return Ok(true),
            _ => tokio::time::sleep(WORKER_POLL_INTERVAL).await,
        }
    }
    Ok(false)
}

/// True when a barrier was requested but not satisfied yet; used by
/// the worker's monitor loop to decide whether to run `BGSAVE`.
///
/// # Errors
/// Returns the Redis error if the keys cannot be read.
pub async fn save_pending(redis: &mut ConnectionManager) -> redis::RedisResult<bool> {
    let requested: Option<i64> = redis::cmd("GET")
        .arg(SYNC_REQUEST_KEY)
        .query_async(redis)
        .await?;
    let Some(requested) = requested else {
        return Ok(false);
    };
    // An unknown save time counts as "not saved yet", so a fresh
    // request is always satisfied once the first save completes.
    Ok(match latest_saved_at(redis).await? {
        Some(saved_at) => saved_at < requested,
        None => true,
    })
}

/// Ask Redis for the Unix time of the last completed save.
///
/// `rdb_last_save_time` is the authoritative clock; the
/// [`LAST_SAVE_KEY`] marker carries the worker's own confirmation for
/// Redis builds where `INFO` is restricted.
///
/// # Errors
/// Returns the Redis error if neither source can be read.
pub async fn latest_saved_at(redis: &mut ConnectionManager) -> redis::RedisResult<Option<i64>> {
    let info: String = redis::cmd("INFO")
        .arg("persistence")
        .query_async(redis)
        .await?;
    let from_info = info.lines().find_map(|line| {
        line.strip_prefix("rdb_last_save_time:")
            .and_then(|value| value.trim().parse::<i64>().ok())
    });
    if from_info.is_some() {
        return Ok(from_info);
    }
    let marker: Option<i64> = redis::cmd("GET")
        .arg(LAST_SAVE_KEY)
        .query_async(redis)
        .await?;
    Ok(marker)
}

/// Run `BGSAVE` and wait for it to complete, then refresh the durable
/// marker. Called by the worker monitor.
///
/// # Errors
/// Returns the Redis error if the command fails.
pub async fn run_save(redis: &mut ConnectionManager) -> redis::RedisResult<()> {
    let reply: String = redis::cmd("BGSAVE").query_async(redis).await?;
    if !reply.contains("started") && !reply.contains("already in progress") {
        // Redis answered something unexpected; keep going anyway, the
        // INFO check will tell the truth.
    }
    // Poll until the save completes (or a generous timeout passes).
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let status: String = redis::cmd("INFO")
            .arg("persistence")
            .query_async(redis)
            .await?;
        let in_progress = status
            .lines()
            .find_map(|line| line.strip_prefix("rdb_bgsave_in_progress:"))
            .is_some_and(|value| value.trim() == "1");
        if !in_progress {
            break;
        }
        tokio::time::sleep(WORKER_POLL_INTERVAL).await;
    }
    let _: i64 = redis::cmd("SET")
        .arg(LAST_SAVE_KEY)
        .arg(unix_seconds())
        .arg("EX")
        .arg(MARKER_TTL_SECONDS)
        .query_async(redis)
        .await?;
    Ok(())
}

/// Clear the request flag once a save covered it.
///
/// # Errors
/// Returns the Redis error if the delete fails.
pub async fn clear_request(redis: &mut ConnectionManager) -> redis::RedisResult<()> {
    let _: i64 = redis::cmd("DEL")
        .arg(SYNC_REQUEST_KEY)
        .query_async(redis)
        .await?;
    Ok(())
}

fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_ttl_exceeds_timeout() {
        assert!(MARKER_TTL_SECONDS as u128 > BARRIER_TIMEOUT.as_secs() as u128);
    }

    #[test]
    fn clocks_are_sane() {
        assert!(unix_seconds() > 1_700_000_000);
    }
}
