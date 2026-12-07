//! Startup, queue consumption, maintenance, and shutdown for the worker.
//!
//! The loop is deliberately simple: block on the queue with `BLPOP`,
//! drain due retries from the delayed set on every wake-up and on a
//! one-second tick, and run the daily yt-dlp upgrade check. All state
//! that must survive a restart lives in Redis and SQLite.

use std::sync::Arc;
use std::time::Duration;

use crate::bot::jobs::{JobRequest, DELAYED_KEY, QUEUE_KEY};
use crate::cache::Database;
use crate::config::Settings;
use crate::log;
use crate::worker::compressor::MediaCompressor;
use crate::worker::downloader::MediaDownloader;
use crate::worker::maintenance;
use crate::worker::selfcheck;
use crate::worker::tasks::{previous_attempts, schedule_retry, JobOutcome, WorkerContext};

/// How often the worker looks for due retries even while the queue is
/// quiet.
const MAINTENANCE_TICK: Duration = Duration::from_secs(1);

/// File touched by the job loop; the container healthcheck reads its
/// mtime, so a hung or dead loop is visible to orchestration.
#[must_use]
pub fn heartbeat_path(settings: &Settings) -> std::path::PathBuf {
    settings
        .database_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("worker-heartbeat")
}

/// Run the worker until Ctrl-C / SIGTERM.
///
/// # Errors
/// Returns an error when configuration, Redis, or the bot client
/// cannot be set up.
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let settings = Settings::from_env()?;
    log::init(&settings.log_level, settings.secrets());
    selfcheck::run_startup_self_check(&settings);

    let db = Database::new(settings.database_path.clone());
    db.initialize()?;
    let mut redis = crate::redis_client::connect(&settings.redis_url).await?;
    let bot = crate::bot::main::create_bot(&settings)?;
    let context = Arc::new(WorkerContext {
        bot,
        db,
        downloader: MediaDownloader::new(&settings),
        compressor: MediaCompressor::new(settings.upload_limit_bytes()),
        settings: Arc::new(settings),
    });
    tracing::info!(
        event = "worker_started",
        concurrency = context.settings.worker_concurrency,
        "worker started"
    );

    let mut last_update_check = std::time::Instant::now();
    // One bounded "critical" loop plus a durable barrier monitor.
    let barrier = tokio::spawn(run_barrier_monitor());
    let outcome = run_jobs(&context, &mut redis, &mut last_update_check).await;
    barrier.abort();
    tracing::info!(event = "worker_stopped", "worker stopped");
    outcome
}

async fn run_jobs(
    context: &Arc<WorkerContext>,
    redis: &mut redis::aio::ConnectionManager,
    last_update_check: &mut std::time::Instant,
) -> Result<(), Box<dyn std::error::Error>> {
    let semaphore = Arc::new(tokio::sync::Semaphore::new(
        context.settings.worker_concurrency,
    ));
    let mut running: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let heartbeat = heartbeat_path(&context.settings);
    loop {
        draining(&mut running);
        let _ = tokio::fs::write(&heartbeat, b"alive").await;
        if let Err(err) = drain_delayed(context, redis).await {
            tracing::warn!(event = "delayed_drain_failed", "delayed set: {err}");
        }
        if last_update_check.elapsed() >= Duration::from_secs(60 * 60) {
            *last_update_check = std::time::Instant::now();
            maintenance::maybe_update_ytdlp().await;
        }

        // Claim one concurrency slot, then wait briefly for a job.
        let permit = Arc::clone(&semaphore).acquire_owned().await;
        let Ok(permit) = permit else {
            return Ok(());
        };
        let job = match pop_job(redis).await {
            Some(job) => job,
            None => {
                // No work: release the slot and come back after one
                // maintenance tick (which also drains due retries).
                drop(permit);
                tokio::time::sleep(MAINTENANCE_TICK).await;
                continue;
            }
        };
        let context = Arc::clone(context);
        let redis_url = context.settings.redis_url.clone();
        let job_timeout = Duration::from_secs(context.settings.job_timeout_seconds);
        running.push(tokio::spawn(async move {
            let mut job_redis = match crate::redis_client::connect(&redis_url).await {
                Ok(connection) => connection,
                Err(err) => {
                    tracing::error!(event = "worker_redis_failed", "job skipped: {err}");
                    return;
                }
            };
            let attempt = previous_attempts(&mut job_redis, &job).await + 1;
            let outcome = tokio::time::timeout(
                job_timeout,
                context.run_job(&mut job_redis, &job, attempt),
            )
            .await;
            match outcome {
                Ok(JobOutcome::Done) => {}
                Ok(JobOutcome::Retry { attempt }) => {
                    if let Err(err) = schedule_retry(&mut job_redis, &job, attempt).await {
                        tracing::error!(
                            event = "retry_schedule_failed",
                            chat_id = job.chat_id,
                            "could not schedule retry: {err}"
                        );
                    }
                }
                Err(_elapsed) => {
                    // A job that outlives JOB_TIMEOUT_SECONDS is treated
                    // like a transient failure so it is retried rather
                    // than silently lost.
                    tracing::error!(
                        event = "job_timeout",
                        chat_id = job.chat_id,
                        "job exceeded JOB_TIMEOUT_SECONDS"
                    );
                    if let Err(err) = schedule_retry(&mut job_redis, &job, attempt).await {
                        tracing::error!(
                            event = "retry_schedule_failed",
                            chat_id = job.chat_id,
                            "could not schedule retry after timeout: {err}"
                        );
                    }
                }
            }
            drop(permit);
        }));
    }
}

fn draining(running: &mut Vec<tokio::task::JoinHandle<()>>) {
    running.retain(|handle| !handle.is_finished());
}

/// Pop one queue entry, preferring the backlog (`LPUSH`ed retries) so
/// a retried job is not starved by a busy queue.
async fn pop_job(redis: &mut redis::aio::ConnectionManager) -> Option<JobRequest> {
    let popped: Option<Vec<Vec<u8>>> = redis::cmd("BLPOP")
        .arg(QUEUE_KEY)
        .arg(1.0f64)
        .query_async(redis)
        .await
        .ok()?;
    let payload = popped?.get(1)?.clone();
    match JobRequest::from_json(&payload) {
        Some(job) => Some(job),
        None => {
            tracing::error!(
                event = "job_payload_invalid",
                "dropping malformed queue entry ({} bytes)",
                payload.len()
            );
            None
        }
    }
}

/// Move due retries back onto the main queue.
async fn drain_delayed(
    context: &Arc<WorkerContext>,
    redis: &mut redis::aio::ConnectionManager,
) -> redis::RedisResult<()> {
    let _ = context;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    let due: Vec<String> = redis::cmd("ZRANGEBYSCORE")
        .arg(DELAYED_KEY)
        .arg("-inf")
        .arg(now_ms)
        .arg("LIMIT")
        .arg(0)
        .arg(50)
        .query_async(redis)
        .await?;
    for entry in due {
        let _: i64 = redis::cmd("ZREM")
            .arg(DELAYED_KEY)
            .arg(&entry)
            .query_async(redis)
            .await?;
        let Some((_, payload)) = entry.split_once('|') else {
            continue;
        };
        if JobRequest::from_json(payload.as_bytes()).is_some() {
            let _: i64 = redis::cmd("LPUSH")
                .arg(QUEUE_KEY)
                .arg(payload)
                .query_async(redis)
                .await?;
        }
    }
    Ok(())
}

/// Keep the queue durable: whenever the bot asks, run `BGSAVE` once so
/// every job enqueued before the request is on disk.
async fn run_barrier_monitor() {
    let Ok(mut redis) = wait_for_redis().await else {
        tracing::error!(event = "barrier_monitor_failed", "redis unavailable");
        return;
    };
    loop {
        tokio::time::sleep(crate::redis_durability::WORKER_POLL_INTERVAL).await;
        match crate::redis_durability::save_pending(&mut redis).await {
            Ok(true) => {
                if let Err(err) = crate::redis_durability::run_save(&mut redis).await {
                    tracing::warn!(event = "barrier_save_failed", "BGSAVE failed: {err}");
                } else {
                    let _ = crate::redis_durability::clear_request(&mut redis).await;
                }
            }
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(event = "barrier_poll_failed", "{err}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn wait_for_redis() -> redis::RedisResult<redis::aio::ConnectionManager> {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_owned());
    crate::redis_client::connect(&url).await
}
