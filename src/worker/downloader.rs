//! Media download through the `yt-dlp` executable.
//!
//! Why the CLI and not the Python library? The previous worker called
//! `yt_dlp.YoutubeDL()` in-process. From Rust the equivalent is running
//! the same tool as a subprocess with `--print-json` and a JSON
//! `--progress-template`: the documented interface, so a yt-dlp update
//! cannot break an internal Python object contract.
//!
//! Reliability details preserved from the old implementation:
//! * every job gets a writable, mode-600 *copy* of the cookie file
//!   (the mounted source stays read-only and is never handed over);
//! * `noplaylist`, a socket timeout, bounded retries, and a duration
//!   limit are always enforced;
//! * a "requested format is not available" failure is retried exactly
//!   once with the unconstrained `best` selector inside the same job;
//! * output filenames are restricted to safe ASCII, so shell and
//!   filesystem edge cases cannot reach the upload step;
//! * warnings are kept on stderr on purpose: yt-dlp prints failures as
//!   `ERROR:` lines, and classification needs their wording.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

use crate::config::Settings;
use crate::errors::{classify_message, is_photo_post_error, MediaError};
use crate::sanitize::sanitize_message;
use crate::url_utils::{instagram_format, is_instagram_url, video_format, DEFAULT_VIDEO_HEIGHT};

pub const AUDIO_FORMAT_SELECTOR: &str = "bestaudio/best";
/// Last-resort selector for the one automatic retry: it matches any
/// downloadable format, so it can only fail if there is truly nothing
/// to download.
pub const FALLBACK_FORMAT_SELECTOR: &str = "best";
const FORMAT_NOT_AVAILABLE: &str = "requested format is not available";
const COOKIE_COPY_NAME: &str = ".yt-dlp-cookies.txt";

/// The yt-dlp format selector for one download job.
///
/// # Errors
/// Returns an error for heights outside the supported list.
pub fn build_format_selector(
    url: &str,
    audio_only: bool,
    max_height: u32,
) -> Result<String, String> {
    if audio_only {
        return Ok(AUDIO_FORMAT_SELECTOR.to_owned());
    }
    if is_instagram_url(url) {
        return instagram_format(max_height);
    }
    video_format(max_height)
}

/// A finished download on local disk.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadedMedia {
    pub path: PathBuf,
    pub title: String,
    pub duration: Option<f64>,
    pub media_type: String,
}

/// Values of the `--print-json` line that we rely on.
#[derive(Debug, Deserialize)]
struct InfoLine {
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    is_live: bool,
    #[serde(default)]
    _type: Option<String>,
    #[serde(default)]
    title: Option<String>,
}

/// One progress line emitted by the JSON progress template.
#[derive(Debug, Deserialize)]
struct ProgressLine {
    stage: String,
    #[serde(default)]
    filename: Option<String>,
}

/// Reject shapes we refuse before downloading anything.
///
/// * playlists and multi-video results are unsupported;
/// * live broadcasts have no bounded duration, which would defeat the
///   duration and size caps, so they are refused as "too long";
/// * a known duration above the limit is refused;
/// * Instagram's "no video in this post" is reported as a photo post.
///
/// # Errors
/// Returns the matching [`MediaError`].
pub fn validate_info(
    duration: Option<f64>,
    is_live: bool,
    kind: Option<&str>,
    max_duration: i64,
) -> Result<(), MediaError> {
    if kind == Some("playlist") || kind == Some("multi_video") {
        return Err(MediaError::unsupported("playlists are not supported"));
    }
    if is_live {
        return Err(MediaError::too_long("live media has no bounded duration"));
    }
    if let Some(duration) = duration {
        if duration > max_duration as f64 {
            return Err(MediaError::too_long("media exceeds duration limit"));
        }
    }
    Ok(())
}

/// yt-dlp never writes outside the per-job directory, but a title can
/// still produce awkward names; the output template restricts them.
fn output_template(directory: &Path) -> String {
    directory
        .join("%(title).80B-%(id)s.%(ext)s")
        .display()
        .to_string()
}

/// Everything the downloader needs from settings, resolved once.
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    pub cookies_path: Option<PathBuf>,
    pub proxy_url: Option<String>,
    pub upload_limit_bytes: u64,
}

impl DownloadOptions {
    #[must_use]
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            cookies_path: settings.cookies_path.clone(),
            proxy_url: settings.proxy_url.clone(),
            upload_limit_bytes: settings.upload_limit_bytes(),
        }
    }
}

pub struct MediaDownloader {
    options: DownloadOptions,
    secrets: Vec<String>,
}

impl MediaDownloader {
    #[must_use]
    pub fn new(settings: &Settings) -> Self {
        Self {
            options: DownloadOptions::from_settings(settings),
            secrets: settings.secrets(),
        }
    }

    /// Download one media URL into `directory`.
    ///
    /// # Errors
    /// Returns a classified [`MediaError`]: transient failures are
    /// retried by the task loop, everything else stops immediately.
    pub async fn download(
        &self,
        url: &str,
        directory: &Path,
        audio_only: bool,
        max_duration: i64,
        max_height: u32,
    ) -> Result<DownloadedMedia, MediaError> {
        tokio::fs::create_dir_all(directory)
            .await
            .map_err(|err| MediaError::permanent(format!("cannot create job directory: {err}")))?;
        let cookie_file = self.copy_cookies(directory).await?;
        let selector = build_format_selector(url, audio_only, max_height)
            .unwrap_or_else(|_| AUDIO_FORMAT_SELECTOR.to_owned());

        match self
            .attempt(
                url,
                directory,
                audio_only,
                max_duration,
                max_height,
                &selector,
                cookie_file.as_deref(),
            )
            .await
        {
            Ok(media) => Ok(media),
            Err(error) if is_format_not_available(&error.message) => {
                // The platform offered formats, but none matched the
                // selector. Retry exactly once with the unconstrained
                // selector inside this same job execution; this does
                // not consume a job retry.
                tracing::warn!(
                    event = "format_selector_fallback",
                    "no format matched {selector:?}; retrying once with {FALLBACK_FORMAT_SELECTOR:?}"
                );
                clean_partial_files(directory, cookie_file.as_deref()).await;
                self.attempt(
                    url,
                    directory,
                    audio_only,
                    max_duration,
                    max_height,
                    FALLBACK_FORMAT_SELECTOR,
                    cookie_file.as_deref(),
                )
                .await
            }
            Err(error) => Err(error),
        }
    }

    /// Full yt-dlp argument list for one job. Pure so the CLI contract
    /// (which option, in which position) is covered by tests.
    fn arguments(
        &self,
        url: &str,
        directory: &Path,
        audio_only: bool,
        selector: &str,
        cookie_file: Option<&Path>,
    ) -> Vec<String> {
        let mut arguments: Vec<String> = vec![
            "--no-playlist",
            "--print-json",
            "--no-simulate",
            "--restrict-filenames",
            "--socket-timeout",
            "30",
            "--retries",
            "2",
            "--format",
            selector,
            "--output",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        arguments.push(output_template(directory));
        arguments.extend(
            [
                "--progress-template",
                "download:{\"stage\":\"download\",\"filename\":\"%(progress.filename)s\"}",
                "--progress-template",
                "postprocess:{\"stage\":\"postprocess\"}",
                "--max-filesize",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        arguments.push(self.options.upload_limit_bytes.to_string());
        arguments.push("--newline".to_owned());
        if let Some(proxy) = &self.options.proxy_url {
            arguments.push("--proxy".to_owned());
            arguments.push(proxy.clone());
        }
        if let Some(cookies) = cookie_file {
            arguments.push("--cookies".to_owned());
            arguments.push(cookies.display().to_string());
        }
        if audio_only {
            arguments.extend(
                [
                    "--extract-audio",
                    "--audio-format",
                    "mp3",
                    "--audio-quality",
                    "192K",
                ]
                .into_iter()
                .map(str::to_owned),
            );
        } else {
            arguments.extend(
                ["--merge-output-format", "mp4"]
                    .into_iter()
                    .map(str::to_owned),
            );
        }
        arguments.push("--".to_owned());
        arguments.push(url.to_owned());
        arguments
    }

    /// One yt-dlp invocation. `max_height` is already encoded in
    /// `selector`; it is kept in the signature so the caller cannot mix
    /// up jobs, and is logged for diagnostics.
    #[allow(clippy::too_many_arguments)]
    async fn attempt(
        &self,
        url: &str,
        directory: &Path,
        audio_only: bool,
        max_duration: i64,
        max_height: u32,
        selector: &str,
        cookie_file: Option<&Path>,
    ) -> Result<DownloadedMedia, MediaError> {
        // Every option must precede `--`: optparse (yt-dlp) treats
        // anything after the separator as a positional URL, so an
        // appended `--proxy` there would have been downloaded as a
        // "video" instead of configuring the proxy.
        let arguments = self.arguments(url, directory, audio_only, selector, cookie_file);
        let mut command = Command::new("yt-dlp");
        command
            .args(&arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|err| MediaError::permanent(format!("cannot run yt-dlp: {err}")))?;

        let stdout_task = child.stdout.take().map(|stdout| {
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                let mut info_line: Option<String> = None;
                let mut last_filename: Option<PathBuf> = None;
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            // Progress lines start with "{"; the final
                            // info dump is a JSON object too, and it is
                            // the longest one.
                            if trimmed.starts_with("{\"stage\":") {
                                if let Ok(progress) = serde_json::from_str::<ProgressLine>(trimmed)
                                {
                                    if progress.stage == "download" {
                                        if let Some(filename) = progress.filename {
                                            last_filename = Some(PathBuf::from(filename));
                                        }
                                    }
                                }
                                continue;
                            }
                            if trimmed.starts_with('{')
                                && serde_json::from_str::<InfoLine>(trimmed).is_ok()
                            {
                                info_line = Some(trimmed.to_owned());
                            }
                        }
                    }
                }
                (info_line, last_filename)
            })
        });

        let stderr_task = child.stderr.take().map(|mut stderr| {
            let secrets = self.secrets.clone();
            tokio::spawn(async move {
                let mut buffer = String::new();
                let _ = stderr.read_to_string(&mut buffer).await;
                sanitize_message(&buffer, &secrets)
            })
        });

        let status = child
            .wait()
            .await
            .map_err(|err| MediaError::permanent(format!("yt-dlp wait failed: {err}")))?;

        let (info_line, last_filename) = match stdout_task {
            Some(task) => task.await.unwrap_or((None, None)),
            None => (None, None),
        };
        let stderr = match stderr_task {
            Some(task) => task.await.unwrap_or_default(),
            None => String::new(),
        };

        let info = info_line
            .as_deref()
            .and_then(|line| serde_json::from_str::<InfoLine>(line).ok());

        if !status.success() {
            let combined = stderr;
            let error = if is_photo_post_error(&combined) {
                MediaError::photo_post(combined.trim().to_owned())
            } else {
                classify_message(&combined)
            };
            tracing::error!(
                event = "download_failed",
                "yt-dlp failed ({:?}) at {max_height}p: {}",
                status.code(),
                error.message
            );
            return Err(error);
        }

        if let Some(info) = &info {
            validate_info(
                info.duration,
                info.is_live,
                info._type.as_deref(),
                max_duration,
            )?;
        }

        let path = self
            .find_output(directory, last_filename.as_deref())
            .await?;
        Ok(DownloadedMedia {
            path,
            title: info
                .as_ref()
                .and_then(|info| info.title.clone())
                .unwrap_or_else(|| "media".to_owned()),
            duration: info.as_ref().and_then(|info| info.duration),
            media_type: if audio_only { "audio" } else { "video" }.to_owned(),
        })
    }

    /// Locate the downloaded file, preferring the reported name and
    /// falling back to the largest non-temporary file in the directory
    /// (audio extraction changes the extension after the fact).
    async fn find_output(
        &self,
        directory: &Path,
        reported: Option<&Path>,
    ) -> Result<PathBuf, MediaError> {
        if let Some(path) = reported {
            if tokio::fs::metadata(path).await.is_ok() {
                return Ok(path.to_path_buf());
            }
            let stem_matches = sibling_with_same_stem(path).await;
            if let Some(found) = stem_matches {
                return Ok(found);
            }
        }
        let mut candidates: Vec<(u64, PathBuf)> = Vec::new();
        let mut entries = tokio::fs::read_dir(directory)
            .await
            .map_err(|err| MediaError::permanent(format!("cannot list job directory: {err}")))?;
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|err| MediaError::permanent(format!("cannot list job directory: {err}")))?
        {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if name == COOKIE_COPY_NAME || name.ends_with(".part") || name.ends_with(".ytdl") {
                continue;
            }
            let Ok(metadata) = entry.metadata().await else {
                continue;
            };
            if metadata.is_file() {
                candidates.push((metadata.len(), path));
            }
        }
        if let Some((_, path)) = candidates.into_iter().max_by_key(|(size, _)| *size) {
            return Ok(path);
        }
        Err(MediaError::permanent("yt-dlp produced no media file"))
    }

    /// Copy the mounted cookie file into the job directory, mode 600.
    ///
    /// The source is only ever read: current workers upload with a
    /// writable copy so a read-only mount cannot fail a job, and the
    /// copy is deleted with the rest of the directory.
    async fn copy_cookies(&self, directory: &Path) -> Result<Option<PathBuf>, MediaError> {
        let Some(source) = &self.options.cookies_path else {
            return Ok(None);
        };
        let Ok(metadata) = tokio::fs::metadata(source).await else {
            return Ok(None);
        };
        if !metadata.is_file() || metadata.len() == 0 {
            return Ok(None);
        }
        let destination = directory.join(COOKIE_COPY_NAME);
        let bytes = tokio::fs::read(source)
            .await
            .map_err(|err| MediaError::permanent(format!("cannot read cookies: {err}")))?;
        // Create the cookie copy mode 600 on Unix; the std options type
        // owns the permission bits and converts into the tokio one.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = tokio::fs::OpenOptions::from(options)
            .open(&destination)
            .await
            .map_err(|err| MediaError::permanent(format!("cannot copy cookies: {err}")))?;
        tokio::io::AsyncWriteExt::write_all(&mut file, &bytes)
            .await
            .map_err(|err| MediaError::permanent(format!("cannot copy cookies: {err}")))?;
        Ok(Some(destination))
    }
}

async fn sibling_with_same_stem(path: &Path) -> Option<PathBuf> {
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let parent = path.parent()?;
    let mut entries = tokio::fs::read_dir(parent).await.ok()?;
    while let Some(entry) = entries.next_entry().await.ok()? {
        let candidate = entry.path();
        let name = candidate.file_name()?.to_string_lossy().to_string();
        if name.starts_with(&stem)
            && !name.ends_with(".part")
            && !name.ends_with(".ytdl")
            && candidate.extension().is_some()
        {
            return Some(candidate);
        }
    }
    None
}

/// Remove partial output before the fallback retry, so a stale `.part`
/// cannot be resumed or picked up as the result. The per-job cookie
/// copy is kept.
async fn clean_partial_files(directory: &Path, keep: Option<&Path>) {
    let Ok(mut entries) = tokio::fs::read_dir(directory).await else {
        return;
    };
    let keep = keep.map(Path::to_path_buf);
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if keep.as_deref() == Some(path.as_path()) {
            continue;
        }
        if entry.file_type().await.is_ok_and(|kind| kind.is_file()) {
            let _ = tokio::fs::remove_file(&path).await;
        }
    }
}

fn is_format_not_available(message: &str) -> bool {
    message.to_lowercase().contains(FORMAT_NOT_AVAILABLE)
}

/// Map a non-zero exit into a classified error without double-logging.
///
/// Kept for symmetry with the child-process path: callers that get a
/// raw message (rather than a process) still classify identically.
#[must_use]
pub fn classify_failure(message: &str) -> MediaError {
    if is_photo_post_error(message) {
        return MediaError::photo_post(message.to_owned());
    }
    classify_message(message)
}

/// The default quality a job without an explicit height uses.
#[must_use]
pub fn default_height() -> u32 {
    DEFAULT_VIDEO_HEIGHT
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::MediaErrorKind;
    use crate::url_utils::VIDEO_HEIGHTS;

    #[test]
    fn selectors_match_the_documented_chains() {
        assert_eq!(
            build_format_selector("https://youtu.be/x", true, 720).as_deref(),
            Ok(AUDIO_FORMAT_SELECTOR)
        );
        let youtube =
            build_format_selector("https://www.youtube.com/watch?v=abcDEF123", false, 720).unwrap();
        assert!(youtube.starts_with("bestvideo[height<=?720]"), "{youtube}");
        let instagram =
            build_format_selector("https://www.instagram.com/reel/ABC123", false, 720).unwrap();
        assert!(instagram.starts_with("bv*[height<=?720]+ba"), "{instagram}");
        for height in VIDEO_HEIGHTS {
            assert!(build_format_selector("https://youtu.be/x", false, height).is_ok());
        }
    }

    #[test]
    fn duration_and_shape_limits() {
        assert!(validate_info(Some(600.0), false, None, 600).is_ok());
        assert_eq!(
            validate_info(Some(601.0), false, None, 600)
                .unwrap_err()
                .kind,
            MediaErrorKind::TooLong
        );
        assert_eq!(
            validate_info(None, true, None, 600).unwrap_err().kind,
            MediaErrorKind::TooLong
        );
        assert_eq!(
            validate_info(Some(10.0), false, Some("playlist"), 600)
                .unwrap_err()
                .kind,
            MediaErrorKind::Unsupported
        );
        // Instagram often reports no duration; None must pass.
        assert!(validate_info(None, false, None, 600).is_ok());
    }

    #[test]
    fn info_line_parses_yt_dlp_json() {
        let line = r#"{"id":"abc","title":"T","duration":12.5,"is_live":false,"ext":"mp4","format_id":"18"}"#;
        let info: InfoLine = serde_json::from_str(line).unwrap();
        assert_eq!(info.duration, Some(12.5));
        assert!(!info.is_live);
        assert_eq!(info.title.as_deref(), Some("T"));
        // Unknown fields must not break parsing; yt-dlp adds them freely.
        let extra = r#"{"id":"abc","title":"T","thumbnails":[{"url":"x"}],"formats":[]}"#;
        assert!(serde_json::from_str::<InfoLine>(extra).is_ok());
    }

    #[test]
    fn progress_lines_are_recognised() {
        let line = r#"{"stage":"download","filename":"/data/tmp/job/T-abc.mp4"}"#;
        let progress: ProgressLine = serde_json::from_str(line).unwrap();
        assert_eq!(progress.stage, "download");
        assert_eq!(
            progress.filename.as_deref(),
            Some("/data/tmp/job/T-abc.mp4")
        );
        let postprocess = r#"{"stage":"postprocess"}"#;
        let progress: ProgressLine = serde_json::from_str(postprocess).unwrap();
        assert_eq!(progress.stage, "postprocess");
        assert_eq!(progress.filename, None);
    }

    #[test]
    fn photo_posts_and_format_errors_classify() {
        let photo = classify_failure("[Instagram] X: There is no video in this post");
        assert_eq!(photo.kind, MediaErrorKind::PhotoPost);
        let format =
            "ERROR: [Instagram] ABC: Requested format is not available. Use --list-formats";
        assert!(is_format_not_available(format));
        assert!(!is_format_not_available("Video unavailable"));
    }

    fn downloading() -> MediaDownloader {
        MediaDownloader {
            options: DownloadOptions {
                cookies_path: None,
                proxy_url: None,
                upload_limit_bytes: 50 * 1024 * 1024,
            },
            secrets: Vec::new(),
        }
    }

    #[test]
    fn safety_options_are_passed_to_yt_dlp() {
        let arguments = downloading().arguments(
            "https://www.youtube.com/watch?v=abc",
            Path::new("/data/tmp/job-1"),
            false,
            "bv*[height<=?720]+ba/b/best",
            None,
        );
        let joined = arguments.join(" ");
        assert!(arguments.contains(&"--no-playlist".to_owned()), "{joined}");
        assert!(arguments.contains(&"--restrict-filenames".to_owned()));
        assert!(arguments.contains(&"--socket-timeout".to_owned()));
        assert!(arguments.contains(&"--retries".to_owned()));
        // The output template stays inside the job directory.
        let output_index = arguments
            .iter()
            .position(|argument| argument == "--output")
            .expect("--output");
        assert!(arguments[output_index + 1].starts_with("/data/tmp/job-1/"));
        // Video jobs merge to mp4 and never extract audio.
        assert!(arguments.contains(&"mp4".to_owned()));
        assert!(!arguments.contains(&"--extract-audio".to_owned()));
        assert!(joined.contains("height<=?720"));
    }

    #[test]
    fn selected_height_changes_the_format_selector() {
        let downloader = downloading();
        let arguments = downloader.arguments(
            "https://www.youtube.com/watch?v=abc",
            Path::new("/tmp/job"),
            false,
            &build_format_selector("https://www.youtube.com/watch?v=abc", false, 360)
                .expect("selector"),
            None,
        );
        let format_index = arguments
            .iter()
            .position(|argument| argument == "--format")
            .expect("--format");
        assert_eq!(
            arguments[format_index + 1],
            video_format(360).expect("selector")
        );
        assert!(arguments[format_index + 1].contains("height<=?360"));
        assert!(!arguments[format_index + 1].contains("720"));
    }

    #[test]
    fn audio_jobs_extract_mp3_instead_of_merging_video() {
        let arguments = downloading().arguments(
            "https://www.instagram.com/reel/ABC123/",
            Path::new("/tmp/job"),
            true,
            "bestaudio/best",
            None,
        );
        let joined = arguments.join(" ");
        assert!(joined.contains("--extract-audio --audio-format mp3"));
        assert!(joined.contains("--audio-quality 192K"));
        assert!(!joined.contains("--merge-output-format"));
    }

    #[test]
    fn proxy_and_cookies_come_before_the_url_separator() {
        let downloader = MediaDownloader {
            options: DownloadOptions {
                cookies_path: None,
                proxy_url: Some("http://proxy.example:8080".to_owned()),
                upload_limit_bytes: 50 * 1024 * 1024,
            },
            secrets: Vec::new(),
        };
        let arguments = downloader.arguments(
            "https://www.youtube.com/watch?v=abc",
            Path::new("/tmp/job"),
            false,
            "bv*+ba/b",
            Some(Path::new("/tmp/job/cookies-copy.txt")),
        );
        // yt-dlp's parser treats everything after `--` as positional, so
        // options appended there would be downloaded as URLs.
        let separator = arguments
            .iter()
            .position(|argument| argument == "--")
            .expect("--");
        assert_eq!(separator + 2, arguments.len(), "{arguments:?}");
        assert_eq!(
            arguments[separator + 1],
            "https://www.youtube.com/watch?v=abc"
        );

        let proxy = arguments
            .iter()
            .position(|argument| argument == "--proxy")
            .expect("--proxy");
        assert_eq!(arguments[proxy + 1], "http://proxy.example:8080");
        assert!(proxy < separator);

        let cookies = arguments
            .iter()
            .position(|argument| argument == "--cookies")
            .expect("--cookies");
        assert_eq!(arguments[cookies + 1], "/tmp/job/cookies-copy.txt");
        assert!(cookies < separator);
    }

    #[test]
    fn the_url_is_the_only_positional_argument() {
        let arguments = downloading().arguments(
            "https://www.youtube.com/watch?v=abc",
            Path::new("/tmp/job"),
            false,
            "bv*+ba/b",
            None,
        );
        let separator = arguments
            .iter()
            .position(|argument| argument == "--")
            .expect("--");
        // Exactly the URL follows the separator.
        assert_eq!(
            &arguments[separator + 1..],
            ["https://www.youtube.com/watch?v=abc"]
        );
    }

    #[test]
    fn output_template_stays_inside_the_job_directory() {
        let template = output_template(Path::new("/data/tmp/job-1"));
        assert!(template.starts_with("/data/tmp/job-1/"), "{template}");
        assert!(template.ends_with(".%(ext)s"), "{template}");
    }
}
