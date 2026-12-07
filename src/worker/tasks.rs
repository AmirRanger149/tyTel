//! The download job: lock, cache, download, compress, upload, retry.
//!
//! Retry policy (unchanged from the previous worker):
//! * at most two retries after the initial attempt (`MAX_TRIES = 3`);
//! * exponential backoff (2, 4 seconds);
//! * only explicitly transient network/server/ffmpeg/Telegram failures
//!   retry; authentication, private/unavailable, restricted,
//!   unsupported, oversized, and permission failures stop at once;
//! * an authentication failure sends the group the generic
//!   "service unavailable" text and the admin at most one cookie
//!   warning per hour;
//! * the job's temporary directory is removed on every exit path.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use teloxide::prelude::*;
use teloxide::types::MessageId;

use crate::bot::jobs::{attempts_key, JobRequest, ATTEMPTS_KEY_PREFIX, DELAYED_KEY};
use crate::cache::Database;
use crate::config::Settings;
use crate::errors::{is_retryable, user_error, MediaError};
use crate::messages;
use crate::redis_client::{acquire_lock, lock_key, release_lock};
use crate::sanitize::sanitize_message;
use crate::telegram::{send_cached_media, send_local_media, sent_file_id};
use crate::url_utils::{parse_video_height, DEFAULT_VIDEO_HEIGHT};
use crate::worker::compressor::MediaCompressor;
use crate::worker::downloader::MediaDownloader;

pub const MAX_TRIES: u32 = 3;
pub const ADMIN_COOKIE_NOTICE_KEY: &str = "tytel:admin:cookie-expiry-notice";
/// The delayed-retry entry is only a scheduling hint; if it expires the
/// job is simply gone, exactly once, rather than duplicated.
const DELAYED_TTL_MILLIS: u64 = 60 * 60 * 1000;

/// What the task loop needs, built once per worker process.
pub struct WorkerContext {
    pub bot: Bot,
    pub settings: Arc<Settings>,
    pub db: Database,
    pub downloader: MediaDownloader,
    pub compressor: MediaCompressor,
}

/// Result of handling one job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobOutcome {
    /// Delivered or served from cache; nothing to schedule.
    Done,
    /// A transient failure before the last attempt; retry later.
    Retry { attempt: u32 },
}

impl WorkerContext {
    /// Execute one job.
    ///
    /// # Errors
    /// Returns an error only for failures the loop must crash on
    /// (none today); every media failure is handled and reported to the
    /// user inside.
    pub async fn run_job(
        self: &Arc<Self>,
        redis: &mut redis::aio::ConnectionManager,
        job: &JobRequest,
        attempt: u32,
    ) -> JobOutcome {
        match self.try_deliver(redis, job, attempt).await {
            Ok(()) => {
                clear_attempts(redis, job).await;
                JobOutcome::Done
            }
            Err(failure) => self.handle_failure(redis, job, attempt, failure).await,
        }
    }

    async fn try_deliver(
        &self,
        redis: &mut redis::aio::ConnectionManager,
        job: &JobRequest,
        attempt: u32,
    ) -> Result<(), Failure> {
        // Locking the normalized URL serializes duplicates across all
        // workers; a duplicate that cannot get the lock retries shortly.
        let key = lock_key(&job.url);
        let owner = uuid::Uuid::new_v4().to_string();
        let Some(owner) = acquire_lock(
            redis,
            &key,
            &owner,
            self.settings.dedup_lock_timeout_seconds,
        )
        .await
        .map_err(|err| Failure::Transient(format!("redis lock failed: {err}")))?
        else {
            return Err(Failure::Transient(
                "url is being downloaded elsewhere".to_owned(),
            ));
        };

        let result = self.deliver_locked(job, attempt).await;
        let _ = release_lock(redis, &key, &owner).await;
        result
    }

    async fn deliver_locked(&self, job: &JobRequest, attempt: u32) -> Result<(), Failure> {
        let chat_id = ChatId(job.chat_id);
        let reply_to = MessageId(job.message_id);

        if let Ok(Some(cached)) = self.db.get_cached(&job.url, &job.quality) {
            match send_cached_media(
                &self.bot,
                chat_id,
                reply_to,
                &cached.file_id,
                &cached.media_type,
            )
            .await
            {
                Ok(_) => return Ok(()),
                Err(err) => {
                    tracing::warn!(
                        event = "cache_entry_invalid",
                        chat_id = job.chat_id,
                        "cached file_id rejected, evicting: {err}"
                    );
                    let _ = self.db.delete_cached(&job.url, &job.quality);
                }
            }
        }

        let directory = self.job_directory().await.map_err(Failure::Permanent)?;
        let result = self.download_and_send(job, attempt, &directory).await;
        tokio::fs::remove_dir_all(&directory).await.ok();
        result
    }

    async fn job_directory(&self) -> Result<PathBuf, String> {
        let root = self.settings.temp_dir.clone();
        tokio::fs::create_dir_all(&root)
            .await
            .map_err(|err| format!("cannot create TEMP_DIR: {err}"))?;
        let directory = root.join(format!("job-{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|err| format!("cannot create job directory: {err}"))?;
        Ok(directory)
    }

    async fn download_and_send(
        &self,
        job: &JobRequest,
        attempt: u32,
        directory: &std::path::Path,
    ) -> Result<(), Failure> {
        // The quality string is both the cache key and the download
        // cap in one: "video-480p" downloads at most 480p.
        let max_height = parse_video_height(&job.quality).unwrap_or(DEFAULT_VIDEO_HEIGHT);
        let media = self
            .downloader
            .download(
                &job.url,
                directory,
                job.audio_only,
                job.max_duration,
                max_height,
            )
            .await
            .map_err(Failure::Media)?;
        let output = self
            .compressor
            .compress_if_needed(&media.path, &media.media_type, media.duration, max_height)
            .await
            .map_err(Failure::Media)?;
        let mut delivery_type = media.media_type.as_str();
        if delivery_type == "video"
            && output
                .extension()
                .is_some_and(|extension| !extension.eq_ignore_ascii_case("mp4"))
        {
            // Telegram sendVideo accepts MPEG-4; other containers are
            // delivered as documents instead of failing the upload.
            delivery_type = "document";
        }
        let sent = send_local_media(
            &self.bot,
            ChatId(job.chat_id),
            MessageId(job.message_id),
            &output,
            delivery_type,
        )
        .await
        .map_err(Failure::Telegram)?;
        let file_id =
            sent_file_id(&sent, delivery_type).map_err(|err| Failure::Permanent(err.to_owned()))?;
        self.db
            .store_cached(&job.url, &job.quality, &file_id, delivery_type)
            .map_err(|err| Failure::Permanent(format!("cannot store cache entry: {err}")))?;
        tracing::info!(
            event = "media_delivered",
            chat_id = job.chat_id,
            attempt = attempt,
            "media delivered as {delivery_type}"
        );
        Ok(())
    }

    async fn handle_failure(
        &self,
        redis: &mut redis::aio::ConnectionManager,
        job: &JobRequest,
        attempt: u32,
        failure: Failure,
    ) -> JobOutcome {
        let authentication_failed = match &failure {
            Failure::Media(error) => error.kind == crate::errors::MediaErrorKind::Authentication,
            Failure::Telegram(_) | Failure::Transient(_) | Failure::Permanent(_) => false,
        };
        let retryable = match &failure {
            Failure::Transient(_) => true,
            Failure::Telegram(error) => is_retryable(error),
            Failure::Media(error) => is_retryable(error),
            Failure::Permanent(_) => false,
        };
        let will_retry = retryable && attempt < MAX_TRIES;
        self.log_failure(job, attempt, &failure, will_retry);
        if will_retry {
            return JobOutcome::Retry { attempt };
        }
        if authentication_failed {
            self.reply_failure(job, messages::SERVICE_UNAVAILABLE).await;
            self.notify_cookie_expiry(redis).await;
        } else {
            let text = match &failure {
                Failure::Media(error) => user_error(error),
                Failure::Telegram(error) => user_error(error),
                Failure::Transient(_) => messages::ERROR,
                Failure::Permanent(message) => {
                    tracing::error!(
                        event = "job_failed",
                        chat_id = job.chat_id,
                        "permanent failure: {}",
                        sanitize_message(message, &self.settings.secrets())
                    );
                    messages::ERROR
                }
            };
            self.reply_failure(job, text).await;
        }
        JobOutcome::Done
    }

    fn log_failure(&self, job: &JobRequest, attempt: u32, failure: &Failure, will_retry: bool) {
        let (event, detail) = match failure {
            Failure::Media(error) => (
                if will_retry {
                    "job_retry"
                } else {
                    "job_failed"
                },
                sanitize_message(&error.message, &self.settings.secrets()),
            ),
            Failure::Telegram(error) => (
                if will_retry {
                    "job_retry"
                } else {
                    "job_failed"
                },
                sanitize_message(&error.to_string(), &self.settings.secrets()),
            ),
            Failure::Transient(message) | Failure::Permanent(message) => (
                if will_retry {
                    "job_retry"
                } else {
                    "job_failed"
                },
                sanitize_message(message, &self.settings.secrets()),
            ),
        };
        tracing::error!(
            event = event,
            chat_id = job.chat_id,
            attempt = attempt,
            "{}: {detail}",
            if will_retry { "retrying" } else { "giving up" }
        );
    }

    async fn reply_failure(&self, job: &JobRequest, text: &str) {
        if let Err(err) = self
            .bot
            .send_message(ChatId(job.chat_id), text.to_owned())
            .reply_parameters(
                teloxide::types::ReplyParameters::new(MessageId(job.message_id))
                    .allow_sending_without_reply(),
            )
            .await
        {
            tracing::error!(
                event = "error_reply_failed",
                chat_id = job.chat_id,
                "could not send failure reply: {err}"
            );
        }
    }

    /// Warn the admin at most once per hour; never include cookie
    /// details in the message.
    async fn notify_cookie_expiry(&self, redis: &mut redis::aio::ConnectionManager) {
        let Some(admin) = self.settings.admin_chat_id else {
            tracing::warn!(
                event = "cookie_expiry_admin_unconfigured",
                "authentication failed; admin notifications are disabled"
            );
            return;
        };
        let claimed: Option<String> = redis::cmd("SET")
            .arg(ADMIN_COOKIE_NOTICE_KEY)
            .arg("1")
            .arg("NX")
            .arg("EX")
            .arg(3600)
            .query_async(redis)
            .await
            .unwrap_or(None);
        if claimed.is_some() {
            if let Err(err) = self
                .bot
                .send_message(ChatId(admin), messages::ADMIN_COOKIE_WARNING)
                .await
            {
                tracing::error!(
                    event = "cookie_expiry_admin_notice_failed",
                    "could not notify admin: {err}"
                );
                return;
            }
            tracing::info!(
                event = "cookie_expiry_admin_notified",
                "admin cookie expiry notice sent"
            );
        }
    }
}

/// A per-job failure, narrowed enough to classify and reply.
enum Failure {
    /// Retryable without a classified media error (lock contention,
    /// Redis hiccups).
    Transient(String),
    /// Non-retryable host-side failure (filesystem, cache writes).
    Permanent(String),
    Media(MediaError),
    Telegram(teloxide::RequestError),
}

/// Schedule a retry at `now + backoff(attempt)` in the delayed set.
pub async fn schedule_retry(
    redis: &mut redis::aio::ConnectionManager,
    job: &JobRequest,
    attempt: u32,
) -> redis::RedisResult<()> {
    let backoff_seconds = 2u64.saturating_pow(attempt);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64);
    let score = now_ms + backoff_seconds * 1000;
    let key = attempts_key(job);
    let _: i64 = redis::cmd("SET")
        .arg(&key)
        .arg(attempt + 1)
        .arg("EX")
        .arg(86_400)
        .query_async(redis)
        .await?;
    let payload = format!("{score}|{}", job.to_json());
    let _: i64 = redis::cmd("ZADD")
        .arg(DELAYED_KEY)
        .arg(score as i64)
        .arg(&payload)
        .query_async(redis)
        .await?;
    // Entries far in the future are malformed; cap the set's lifetime.
    let _: i64 = redis::cmd("PEXPIRE")
        .arg(DELAYED_KEY)
        .arg(DELAYED_TTL_MILLIS as i64)
        .query_async(redis)
        .await?;
    tracing::info!(
        event = "job_retry_scheduled",
        chat_id = job.chat_id,
        attempt = attempt + 1,
        "retry scheduled in {backoff_seconds}s"
    );
    Ok(())
}

/// Attempt number recorded for a job that has retried before.
pub async fn previous_attempts(redis: &mut redis::aio::ConnectionManager, job: &JobRequest) -> u32 {
    let value: Option<i64> = redis::cmd("GET")
        .arg(attempts_key(job))
        .query_async(redis)
        .await
        .unwrap_or(None);
    value.unwrap_or(0).max(0) as u32
}

async fn clear_attempts(redis: &mut redis::aio::ConnectionManager, job: &JobRequest) {
    let _: i64 = redis::cmd("DEL")
        .arg(attempts_key(job))
        .query_async(redis)
        .await
        .unwrap_or(0);
}

/// Attempts key prefix is exported for operational tooling (`redis-cli
/// --scan --pattern 'tytel:queue:attempts:*'`).
pub const ATTEMPTS_PREFIX: &str = ATTEMPTS_KEY_PREFIX;

/// Retry backoff used by [`schedule_retry`], exposed for tests.
#[must_use]
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(2u64.saturating_pow(attempt))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> JobRequest {
        JobRequest {
            chat_id: -100123,
            message_id: 42,
            user_id: 7,
            url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned(),
            audio_only: false,
            quality: "video-720p".to_owned(),
            max_duration: 600,
        }
    }

    #[test]
    fn retry_backoff_doubles() {
        assert_eq!(backoff(1), Duration::from_secs(2));
        assert_eq!(backoff(2), Duration::from_secs(4));
        assert_eq!(backoff(3), Duration::from_secs(8));
    }

    #[test]
    fn three_attempts_maximum() {
        // attempt 1 -> retry, attempt 2 -> retry, attempt 3 -> stop.
        let attempts: Vec<bool> = (1..=3).map(|attempt| attempt < MAX_TRIES).collect();
        assert_eq!(attempts, vec![true, true, false]);
    }

    #[test]
    fn attempts_prefix_is_documented() {
        assert_eq!(ATTEMPTS_PREFIX, "tytel:queue:attempts");
        assert!(attempts_key(&job()).starts_with(ATTEMPTS_PREFIX));
    }
}
