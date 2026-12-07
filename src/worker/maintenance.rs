//! Daily yt-dlp upgrade check.
//!
//! The image ships yt-dlp in a virtualenv on `PATH`; upgrading with
//! `yt-dlp -U` keeps the extractors current without touching the
//! container's system Python. Failures are logged and never stop the
//! worker.

use std::time::Duration;

const UPDATE_TIMEOUT: Duration = Duration::from_secs(300);

/// Try to upgrade yt-dlp; log the outcome.
pub async fn maybe_update_ytdlp() {
    let Some(executable) = crate::worker::selfcheck::which("yt-dlp") else {
        tracing::warn!(
            event = "ytdlp_update_skipped",
            "yt-dlp not on PATH; fix: rebuild the image"
        );
        return;
    };
    let child = tokio::process::Command::new(executable)
        .arg("--update")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) => {
            tracing::warn!(event = "ytdlp_update_failed", "cannot run update: {err}");
            return;
        }
    };
    match tokio::time::timeout(UPDATE_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) if status.success() => {
            tracing::info!(event = "ytdlp_updated", "yt-dlp update completed");
        }
        Ok(Ok(status)) => {
            tracing::warn!(
                event = "ytdlp_update_failed",
                "yt-dlp --update exited with {:?}",
                status.code()
            );
        }
        Ok(Err(err)) => {
            tracing::warn!(event = "ytdlp_update_failed", "update wait failed: {err}");
        }
        Err(_) => {
            let _ = child.kill().await;
            tracing::warn!(event = "ytdlp_update_timeout", "yt-dlp update timed out");
        }
    }
}
