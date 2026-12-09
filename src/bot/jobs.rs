//! Hand-off between the bot and the worker over Redis.
//!
//! The bot enqueues a [`JobRequest`] as JSON in a Redis list and then
//! waits for the durability barrier ([`crate::redis_durability`]) before
//! telling the user the download started. The worker blocks on the same
//! list with `BLPOP`.
//!
//! Retries stay inside the worker task: a failed job is re-pushed to a
//! delayed sorted set, so the bot's enqueue path never needs to know
//! about attempts.

/// Redis list the worker pops job requests from.
pub const QUEUE_KEY: &str = "tytel:queue";
/// Sorted set of jobs waiting for their retry time (score = unix ms).
pub const DELAYED_KEY: &str = "tytel:queue:delayed";
/// Prefix of the per-job attempt counter.
pub const ATTEMPTS_KEY_PREFIX: &str = "tytel:queue:attempts";

/// One download request; the JSON field names are the stable contract
/// between the bot and the worker.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JobRequest {
    pub chat_id: i64,
    pub message_id: i32,
    pub user_id: u64,
    pub url: String,
    pub audio_only: bool,
    pub quality: String,
    pub max_duration: i64,
    /// Telegram file ID for an uploaded video to compress instead of a URL.
    /// `None` keeps compatibility with URL download jobs.
    #[serde(default)]
    pub source_file_id: Option<String>,
    /// Preserve document delivery for uploads that Telegram received as files.
    #[serde(default)]
    pub source_as_document: bool,
}

impl JobRequest {
    /// Encode for the queue. Serialization of a plain struct cannot
    /// fail, so this is infallible by construction.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("job request serializes")
    }

    /// Parse a queue payload; malformed payloads are rejected, never
    /// guessed at.
    #[must_use]
    pub fn from_json(raw: &[u8]) -> Option<Self> {
        serde_json::from_slice(raw).ok()
    }
}

/// The bot-side enqueue handle.
pub struct JobSender {
    redis: tokio::sync::Mutex<redis::aio::ConnectionManager>,
}

impl JobSender {
    #[must_use]
    pub fn new(redis: redis::aio::ConnectionManager) -> Self {
        Self {
            redis: tokio::sync::Mutex::new(redis),
        }
    }

    /// Push a job and make sure it is durable before returning.
    ///
    /// Returns `false` when the queue accepted the job but the
    /// durability barrier timed out (worker down). The job is still
    /// queued in memory and will run once the worker returns; the
    /// caller keeps the user-facing confirmation either way, like the
    /// previous implementation's `enqueue_job`.
    ///
    /// # Errors
    /// Returns the Redis error when the push itself fails, which the
    /// caller reports as a failed request.
    pub async fn enqueue(&self, job: &JobRequest) -> redis::RedisResult<bool> {
        let mut redis = self.redis.lock().await;
        let _: i64 = redis::cmd("RPUSH")
            .arg(QUEUE_KEY)
            .arg(job.to_json())
            .query_async(&mut *redis)
            .await?;
        Ok(crate::redis_durability::ensure_durable(&mut redis)
            .await
            .unwrap_or(false))
    }
}

/// Worker-side attempt bookkeeping key for one job identity.
///
/// Two jobs are "the same job" for retry purposes when they target the
/// same chat message and quality; that keeps a re-request of the same
/// link independent while making a retry of one job continue its count.
#[must_use]
pub fn attempts_key(job: &JobRequest) -> String {
    format!(
        "{ATTEMPTS_KEY_PREFIX}:{}:{}:{}:{}",
        job.chat_id, job.message_id, job.user_id, job.quality
    )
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
            quality: "video-480p".to_owned(),
            max_duration: 600,
            source_file_id: None,
            source_as_document: false,
        }
    }

    #[test]
    fn json_round_trip() {
        let value = job();
        assert_eq!(
            JobRequest::from_json(value.to_json().as_bytes()),
            Some(value)
        );
        assert_eq!(JobRequest::from_json(b"{}"), None);
        assert_eq!(JobRequest::from_json(b"{broken"), None);
    }

    #[test]
    fn old_queue_payloads_still_deserialize_with_no_telegram_source() {
        let raw = r#"{
            "chat_id": -100123,
            "message_id": 42,
            "user_id": 7,
            "url": "https://youtu.be/dQw4w9WgXcQ",
            "audio_only": false,
            "quality": "video-480p",
            "max_duration": 600
        }"#;
        let decoded: JobRequest = serde_json::from_str(raw).unwrap();
        assert_eq!(decoded.source_file_id, None);
        assert!(!decoded.source_as_document);
    }

    #[test]
    fn json_field_names_are_the_wire_contract() {
        let encoded = serde_json::to_value(job()).unwrap();
        for field in [
            "chat_id",
            "message_id",
            "user_id",
            "url",
            "audio_only",
            "quality",
            "max_duration",
            "source_file_id",
            "source_as_document",
        ] {
            assert!(encoded.get(field).is_some(), "missing {field}");
        }
    }

    #[test]
    fn attempts_keys_differ_per_message_and_quality() {
        let base = attempts_key(&job());
        assert_eq!(base, attempts_key(&job()));
        let mut other_quality = job();
        other_quality.quality = "audio".to_owned();
        assert_ne!(base, attempts_key(&other_quality));
        let mut other_message = job();
        other_message.message_id = 43;
        assert_ne!(base, attempts_key(&other_message));
    }
}
