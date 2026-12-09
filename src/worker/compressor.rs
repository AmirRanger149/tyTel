//! Shrink oversized media with ffmpeg so it fits the upload limit.
//!
//! * Audio is re-encoded to 96 kbps MP3.
//! * Oversized video is first re-encoded *at the quality the user
//!   picked* (so a 1080p pick stays 1080p at a fitting bitrate) and
//!   only then stepped down through the lower qualities.
//! * Media that still does not fit is reported, never uploaded.

use std::path::{Path, PathBuf};

use tokio::process::Command;

use crate::errors::{classify_message, MediaError};
use crate::url_utils::VIDEO_HEIGHTS;

pub struct MediaCompressor {
    size_limit_bytes: u64,
}

impl MediaCompressor {
    #[must_use]
    pub fn new(size_limit_bytes: u64) -> Self {
        Self { size_limit_bytes }
    }

    /// Resolutions to try, highest first, never above the chosen
    /// quality.
    ///
    /// # Errors
    /// Returns an error for heights outside the supported list.
    pub fn compression_heights(max_height: u32) -> Result<Vec<u32>, String> {
        if !VIDEO_HEIGHTS.contains(&max_height) {
            return Err(format!("unsupported video height: {max_height}"));
        }
        Ok(VIDEO_HEIGHTS
            .iter()
            .copied()
            .filter(|height| *height <= max_height)
            .collect())
    }

    /// The configured Telegram upload limit in bytes.
    #[must_use]
    pub fn size_limit_bytes(&self) -> u64 {
        self.size_limit_bytes
    }

    /// Remux a video without re-encoding any streams, preserving exact
    /// video quality, resolution, and audio samples.
    ///
    /// `mp4` selects an MP4 output suitable for Telegram's video method;
    /// otherwise all streams are copied into Matroska for document delivery.
    ///
    /// # Errors
    /// Returns an error when ffmpeg cannot copy the streams into the
    /// requested container.
    pub async fn remux_video_losslessly(
        &self,
        source: &Path,
        output: &Path,
        mp4: bool,
    ) -> Result<PathBuf, MediaError> {
        let mut arguments = vec![
            "-y".to_owned(),
            "-i".to_owned(),
            source.display().to_string(),
        ];
        if mp4 {
            arguments.extend([
                "-map".to_owned(),
                "0:v:0".to_owned(),
                "-map".to_owned(),
                "0:a?".to_owned(),
                "-c".to_owned(),
                "copy".to_owned(),
                "-movflags".to_owned(),
                "+faststart".to_owned(),
            ]);
        } else {
            arguments.extend([
                "-map".to_owned(),
                "0".to_owned(),
                "-c".to_owned(),
                "copy".to_owned(),
            ]);
        }
        arguments.push(output.display().to_string());
        self.run_ffmpeg(&arguments).await?;
        let metadata = tokio::fs::metadata(output)
            .await
            .map_err(|err| MediaError::permanent(format!("cannot stat remuxed video: {err}")))?;
        if !metadata.is_file() {
            return Err(MediaError::permanent("ffmpeg did not create a video file"));
        }
        Ok(output.to_path_buf())
    }

    /// Return `source` when it already fits, otherwise a compressed
    /// copy in the same directory.
    ///
    /// # Errors
    /// * [`MediaError`] with kind `TooLarge` when nothing fits;
    /// * transient/permanent ffmpeg failures classified like yt-dlp
    ///   failures.
    pub async fn compress_if_needed(
        &self,
        source: &Path,
        media_type: &str,
        duration: Option<f64>,
        max_height: u32,
    ) -> Result<PathBuf, MediaError> {
        let size = tokio::fs::metadata(source)
            .await
            .map_err(|err| MediaError::permanent(format!("cannot stat media: {err}")))?
            .len();
        if size <= self.size_limit_bytes {
            return Ok(source.to_path_buf());
        }
        if media_type == "audio" {
            return self.compress_audio(source).await;
        }
        let duration = match duration.filter(|value| value.is_finite() && *value > 0.0) {
            Some(duration) => duration,
            None => self.probe_duration(source).await?,
        };
        self.compress_video(source, duration, max_height).await
    }

    async fn probe_duration(&self, source: &Path) -> Result<f64, MediaError> {
        let output = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration",
                "-of",
                "default=noprint_wrappers=1:nokey=1",
            ])
            .arg(source)
            .output()
            .await
            .map_err(|err| MediaError::permanent(format!("cannot run ffprobe: {err}")))?;
        if !output.status.success() {
            return Err(MediaError::too_large("cannot calculate a video bitrate"));
        }
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|duration| duration.is_finite() && *duration > 0.0)
            .ok_or_else(|| MediaError::too_large("cannot calculate a video bitrate"))
    }

    async fn run_ffmpeg(&self, arguments: &[String]) -> Result<(), MediaError> {
        let output = Command::new("ffmpeg")
            .args(arguments)
            .output()
            .await
            .map_err(|err| MediaError::permanent(format!("cannot run ffmpeg: {err}")))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr
            .chars()
            .rev()
            .take(2000)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let classified = classify_message(&tail);
        let message = format!(
            "ffmpeg exited with {:?}: {}",
            output.status.code(),
            classified.message
        );
        if classified.kind == crate::errors::MediaErrorKind::Transient {
            Err(MediaError::transient(message))
        } else {
            Err(MediaError::permanent(message))
        }
    }

    async fn compress_audio(&self, source: &Path) -> Result<PathBuf, MediaError> {
        let output = source.with_file_name(format!(
            "{}-compressed.mp3",
            source.file_stem().unwrap_or_default().to_string_lossy()
        ));
        let arguments = vec![
            "-y".to_owned(),
            "-i".to_owned(),
            source.display().to_string(),
            "-vn".to_owned(),
            "-c:a".to_owned(),
            "libmp3lame".to_owned(),
            "-b:a".to_owned(),
            "96k".to_owned(),
            output.display().to_string(),
        ];
        self.run_ffmpeg(&arguments).await?;
        self.check_size(&output).await?;
        Ok(output)
    }

    async fn compress_video(
        &self,
        source: &Path,
        duration: f64,
        max_height: u32,
    ) -> Result<PathBuf, MediaError> {
        let output = source.with_file_name(format!(
            "{}-compressed.mp4",
            source.file_stem().unwrap_or_default().to_string_lossy()
        ));
        let heights = Self::compression_heights(max_height).map_err(MediaError::permanent)?;
        let audio_bps: u64 = 96_000;
        let target_bps = (self.size_limit_bytes as f64 * 8.0 * 0.92 / duration) as u64;
        let video_bps = target_bps.saturating_sub(audio_bps).max(80_000);
        for (attempt, height) in heights.iter().enumerate() {
            let arguments = vec![
                "-y".to_owned(),
                "-i".to_owned(),
                source.display().to_string(),
                "-map".to_owned(),
                "0:v:0".to_owned(),
                "-map".to_owned(),
                "0:a:0?".to_owned(),
                "-vf".to_owned(),
                format!("scale=-2:'min({height},ih)'"),
                "-c:v".to_owned(),
                "libx264".to_owned(),
                "-preset".to_owned(),
                "veryfast".to_owned(),
                "-b:v".to_owned(),
                video_bps.to_string(),
                "-maxrate".to_owned(),
                video_bps.to_string(),
                "-bufsize".to_owned(),
                (video_bps * 2).to_string(),
                "-c:a".to_owned(),
                "aac".to_owned(),
                "-b:a".to_owned(),
                "96k".to_owned(),
                "-movflags".to_owned(),
                "+faststart".to_owned(),
                output.display().to_string(),
            ];
            self.run_ffmpeg(&arguments).await?;
            let size = tokio::fs::metadata(&output)
                .await
                .map_err(|err| MediaError::permanent(format!("cannot stat output: {err}")))?
                .len();
            if size <= self.size_limit_bytes {
                return Ok(output);
            }
            tracing::info!(
                event = "compression_retry",
                attempt = attempt + 1,
                "compressed video still too large at {height}p"
            );
        }
        Err(MediaError::too_large(
            "media remains above the upload limit",
        ))
    }

    async fn check_size(&self, output: &Path) -> Result<(), MediaError> {
        let metadata = tokio::fs::metadata(output)
            .await
            .map_err(|err| MediaError::permanent(format!("cannot stat output: {err}")))?;
        if !metadata.is_file() || metadata.len() > self.size_limit_bytes {
            return Err(MediaError::too_large(
                "media remains above the upload limit",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladder_starts_at_chosen_quality_and_steps_down() {
        assert_eq!(
            MediaCompressor::compression_heights(1080).unwrap(),
            vec![1080, 720, 480, 360]
        );
        assert_eq!(
            MediaCompressor::compression_heights(720).unwrap(),
            vec![720, 480, 360]
        );
        assert_eq!(
            MediaCompressor::compression_heights(480).unwrap(),
            vec![480, 360]
        );
        assert_eq!(
            MediaCompressor::compression_heights(360).unwrap(),
            vec![360]
        );
    }

    #[test]
    fn ladder_rejects_unknown_heights() {
        assert!(MediaCompressor::compression_heights(1440).is_err());
    }

    #[test]
    fn default_height_is_in_the_ladder() {
        let default = crate::url_utils::DEFAULT_VIDEO_HEIGHT;
        assert!(MediaCompressor::compression_heights(default).is_ok());
    }
}
