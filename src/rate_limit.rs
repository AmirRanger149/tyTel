//! Fixed-window link counters backed by Redis.
//!
//! The rate limit is charged when a link is accepted, before any
//! selection prompt is shown, so prompts cannot be used to flood a
//! group and a later selection never charges the user twice.
//!
//! Counters use `INCR` plus an `NX` expiry: only a newly created
//! counter gets the (61 s) TTL, so an active window is never extended.

use redis::{aio::ConnectionLike, AsyncCommands};

pub struct RateLimiter<'a, C: ConnectionLike> {
    redis: &'a mut C,
    user_limit: u32,
    group_limit: u32,
    window: i64,
}

impl<'a, C> RateLimiter<'a, C>
where
    C: ConnectionLike + AsyncCommands,
{
    /// `window` is the fixed-window number (usually `unix_time / 60`).
    #[must_use]
    pub fn new(redis: &'a mut C, user_limit: u32, group_limit: u32, window: i64) -> Self {
        Self {
            redis,
            user_limit,
            group_limit,
            window,
        }
    }

    /// Charge one token to the user and (when enabled) the group.
    ///
    /// # Errors
    /// Returns the Redis error if counting fails; callers treat that as
    /// "not allowed" and surface it, rather than silently letting a
    /// flood through.
    pub async fn allow(&mut self, user_id: u64, chat_id: i64) -> redis::RedisResult<bool> {
        let user_key = format!("tytel:rate:user:{user_id}:{}", self.window);
        if !count(self.redis, &user_key, self.user_limit).await? {
            return Ok(false);
        }
        if self.group_limit > 0 {
            let group_key = format!("tytel:rate:group:{chat_id}:{}", self.window);
            if !count(self.redis, &group_key, self.group_limit).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

async fn count<C>(redis: &mut C, key: &str, limit: u32) -> redis::RedisResult<bool>
where
    C: ConnectionLike + AsyncCommands,
{
    let current: i64 = redis.incr(key, 1i64).await?;
    if current == 1 {
        let _: bool = redis.expire(key, 61).await?;
    }
    Ok(current <= i64::from(limit))
}

/// The fixed-window number for a Unix timestamp.
#[must_use]
pub fn window_for(unix_seconds: i64) -> i64 {
    unix_seconds.div_euclid(60)
}

/// Current fixed-window number.
#[must_use]
pub fn current_window() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    window_for(now.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_advance_once_per_minute() {
        assert_eq!(window_for(120), 2);
        assert_eq!(window_for(179), 2);
        assert_eq!(window_for(180), 3);
        assert_eq!(window_for(0), 0);
    }

    #[test]
    fn current_window_is_plausible() {
        // Any date after 2020 has a window above 26 million.
        assert!(current_window() > 26_000_000);
    }
}
