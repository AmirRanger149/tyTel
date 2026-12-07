//! Media failure classification and the closed set of replies.
//!
//! One rule matters above all: only *explicitly transient* failures
//! are retried. Authentication, private/unavailable, restricted,
//! unsupported, oversized, and permission failures must stop at once,
//! because retrying them can never succeed and may get the account
//! rate-limited.

use std::sync::LazyLock;

use regex::Regex;

use crate::messages;

/// Expected media failure; not transient by default.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct MediaError {
    pub message: String,
    pub kind: MediaErrorKind,
}

/// What the failure means for retries and for the user-facing reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaErrorKind {
    /// Network/server/timeout: retry with backoff.
    Transient,
    /// Sign-in required: stop, tell the group the service is down,
    /// and warn the admin about cookies.
    Authentication,
    /// Duration above the limit.
    TooLong,
    /// Media too large even after compression.
    TooLarge,
    /// Playlists, live streams, and other shapes we refuse.
    Unsupported,
    /// An Instagram post with no video.
    PhotoPost,
    /// Everything else that will not succeed on retry.
    Permanent,
}

impl MediaError {
    #[must_use]
    pub fn new(kind: MediaErrorKind, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind,
        }
    }

    #[must_use]
    pub fn transient(message: impl Into<String>) -> Self {
        Self::new(MediaErrorKind::Transient, message)
    }

    #[must_use]
    pub fn authentication(message: impl Into<String>) -> Self {
        Self::new(MediaErrorKind::Authentication, message)
    }

    #[must_use]
    pub fn too_long(message: impl Into<String>) -> Self {
        Self::new(MediaErrorKind::TooLong, message)
    }

    #[must_use]
    pub fn too_large(message: impl Into<String>) -> Self {
        Self::new(MediaErrorKind::TooLarge, message)
    }

    #[must_use]
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(MediaErrorKind::Unsupported, message)
    }

    #[must_use]
    pub fn photo_post(message: impl Into<String>) -> Self {
        Self::new(MediaErrorKind::PhotoPost, message)
    }

    #[must_use]
    pub fn permanent(message: impl Into<String>) -> Self {
        Self::new(MediaErrorKind::Permanent, message)
    }
}

/// Phrasings that mean "the session/cookies are rejected".
const AUTH_PATTERNS: &[&str] = &[
    "sign in to confirm",
    "sign-in to confirm",
    "sign in required",
    "login required",
    "cookies are no longer valid",
    "cookies have expired",
    // Instagram login checkpoints surface with this API code.
    "checkpoint_required",
];

/// Phrasings that can never succeed on retry.
const PERMANENT_PATTERNS: &[&str] = &[
    "private video",
    "this video is private",
    "video unavailable",
    "this video is unavailable",
    "unsupported url",
    "unsupported media",
    "age-restricted",
    "age restricted",
    "confirm your age",
    "region restricted",
    "region-restricted",
    "not available in your country",
    "geo-restricted",
    "live stream",
    "live event",
    "no supported javascript runtime",
    "file is too large",
    "read-only file system",
    "permission denied",
    // yt-dlp's Instagram extractor on image-only posts.
    "there is no video in this post",
    "no video formats found",
];

/// Phrasings that are worth another attempt.
const TRANSIENT_PATTERNS: &[&str] = &[
    "timed out",
    "timeout",
    "temporary failure",
    "temporarily unavailable",
    "connection reset",
    "connection error",
    "network error",
    "remote end closed",
    "server disconnected",
    "try again later",
    "http error 429",
    "too many requests",
    // Meta's own rate-limit wording, and generic rate-limit phrasings.
    "please wait a few minutes before you try again",
    "rate limit",
];

static HTTP_5XX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:HTTP(?: Error)?[ :]*|status[ =])(5\d\d)\b").unwrap());

/// True for yt-dlp's Instagram "this post has no video" failures.
///
/// Both observed messages ("There is no video in this post" and "No
/// video formats found!") only mean "photo post" when they come from
/// the Instagram extractor, so its name must appear too.
#[must_use]
pub fn is_photo_post_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("instagram")
        && (lower.contains("there is no video in this post")
            || lower.contains("no video formats found"))
}

#[must_use]
pub fn is_authentication_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    AUTH_PATTERNS.iter().any(|pattern| lower.contains(pattern))
}

/// True only for explicitly transient network/server failures.
///
/// * A [`MediaError`] already classified as permanent never retries.
/// * An [`std::io::Error`] retries only for timeouts and connection
///   errors; permission/read-only failures stop immediately.
/// * A plain message is transient only if it carries a transient
///   phrasing or a 5xx status — unless it also matches a permanent or
///   authentication pattern, which always wins.
#[must_use]
pub fn is_retryable(exc: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(media) = exc.downcast_ref::<MediaError>() {
        return media.kind == MediaErrorKind::Transient;
    }
    if exc.downcast_ref::<teloxide::RequestError>().is_some() {
        return is_retryable_telegram(exc);
    }
    if let Some(io_error) = exc.downcast_ref::<std::io::Error>() {
        return matches!(
            io_error.kind(),
            std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::NotConnected
        );
    }
    is_retryable_message(&exc.to_string())
}

/// Classify a bare yt-dlp / ffmpeg / Redis message.
#[must_use]
pub fn is_retryable_message(message: &str) -> bool {
    let lower = message.to_lowercase();
    if AUTH_PATTERNS.iter().any(|pattern| lower.contains(pattern)) {
        return false;
    }
    if PERMANENT_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
    {
        return false;
    }
    HTTP_5XX_RE.is_match(&lower)
        || TRANSIENT_PATTERNS
            .iter()
            .any(|pattern| lower.contains(pattern))
}

/// Telegram failures: network errors and retry-after are transient;
/// an oversized entity is not (it must go through compression).
fn is_retryable_telegram(exc: &(dyn std::error::Error + 'static)) -> bool {
    let Some(request_error) = exc.downcast_ref::<teloxide::RequestError>() else {
        return false;
    };
    use teloxide::RequestError;
    match request_error {
        RequestError::Network(_) | RequestError::RetryAfter(_) => true,
        RequestError::Api(_) => {
            // Telegram's "Request Entity Too Large" would fail forever:
            // the upload limit is real, so compression owns this path.
            false
        }
        RequestError::MigrateToChatId(_)
        | RequestError::InvalidJson { .. }
        | RequestError::Io(_) => false,
    }
}

/// Turn a raw yt-dlp failure message into the right [`MediaError`].
#[must_use]
pub fn classify_message(message: &str) -> MediaError {
    if is_authentication_error(message) {
        return MediaError::authentication(message.to_owned());
    }
    if is_photo_post_error(message) {
        return MediaError::photo_post(message.to_owned());
    }
    // `is_retryable_message` is the single source of truth; keeping the
    // two in agreement means a message the worker would retry is never
    // classified as permanent (which would also skip the retry budget).
    if is_retryable_message(message) {
        return MediaError::transient(message.to_owned());
    }
    MediaError::permanent(message.to_owned())
}

/// The user-facing reply for a failure. Only authentication failures
/// get the generic "service unavailable" text (and an admin alert).
#[must_use]
pub fn user_error(exc: &(dyn std::error::Error + 'static)) -> &'static str {
    if let Some(media) = exc.downcast_ref::<MediaError>() {
        return match media.kind {
            MediaErrorKind::Authentication => messages::SERVICE_UNAVAILABLE,
            MediaErrorKind::TooLong => messages::TOO_LONG,
            MediaErrorKind::TooLarge => messages::TOO_LARGE,
            MediaErrorKind::Unsupported => messages::UNSUPPORTED,
            MediaErrorKind::PhotoPost => messages::PHOTO_UNSUPPORTED,
            MediaErrorKind::Transient | MediaErrorKind::Permanent => messages::ERROR,
        };
    }
    let text = exc.to_string();
    if is_authentication_error(&text) {
        messages::SERVICE_UNAVAILABLE
    } else {
        messages::ERROR
    }
}

/// True when the failure calls for the hourly admin cookie warning.
#[must_use]
pub fn is_authentication_failure(exc: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(media) = exc.downcast_ref::<MediaError>() {
        return media.kind == MediaErrorKind::Authentication;
    }
    is_authentication_error(&exc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authentication_and_permanent_errors_do_not_retry() {
        for message in [
            "Sign in to confirm you're not a bot",
            "ERROR: Private video",
            "Video unavailable",
            "This video is age-restricted",
            "Video not available in your country",
            "Unsupported URL",
            "This is a live stream",
            "Read-only file system",
            "Permission denied",
        ] {
            assert!(!is_retryable_message(message), "{message}");
            assert!(
                !matches!(classify_message(message).kind, MediaErrorKind::Transient),
                "{message}"
            );
        }
    }

    #[test]
    fn only_transient_errors_retry() {
        for message in [
            "The read operation timed out",
            "HTTP Error 429: Too Many Requests",
            "HTTP Error 503: Service Unavailable",
            "connection reset by peer",
        ] {
            assert!(
                matches!(classify_message(message).kind, MediaErrorKind::Transient),
                "{message}"
            );
        }
        // Errors constructed as transient stay transient regardless of
        // their wording (the Python original classified by exception
        // type first).
        assert!(is_retryable(&MediaError::transient(
            "temporary ffmpeg failure"
        )));
        assert!(matches!(
            MediaError::transient("temporary ffmpeg failure").kind,
            MediaErrorKind::Transient
        ));
        assert!(!is_retryable_message("unknown extractor failure"));
        assert!(matches!(
            classify_message("unknown extractor failure").kind,
            MediaErrorKind::Permanent
        ));
    }

    #[test]
    fn media_error_kinds_control_retries() {
        let transient = MediaError::transient("temporary ffmpeg failure");
        assert!(is_retryable(&transient));
        for error in [
            MediaError::too_long("too long"),
            MediaError::too_large("too large"),
            MediaError::unsupported("unsupported"),
            MediaError::authentication("sign in"),
            MediaError::permanent("unavailable"),
        ] {
            assert!(!is_retryable(&error), "{error}");
        }
    }

    #[test]
    fn io_errors_are_only_retried_when_transient() {
        let timeout = std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout");
        assert!(is_retryable(&timeout));
        let reset = std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset");
        assert!(is_retryable(&reset));
        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        assert!(!is_retryable(&denied));
    }

    #[test]
    fn instagram_photo_post_errors() {
        for message in [
            "ERROR: [Instagram] DOJWDMBCTTX: There is no video in this post",
            "ERROR: [Instagram] Dc_FW3tDi12: No video formats found!",
        ] {
            let classified = classify_message(message);
            assert_eq!(classified.kind, MediaErrorKind::PhotoPost, "{message}");
            assert!(is_photo_post_error(message));
            assert!(!is_retryable(&classified));
        }
        // The same phrasing without the Instagram extractor is not a
        // photo post.
        assert!(!is_photo_post_error("There is no video in this post"));
    }

    #[test]
    fn instagram_checkpoint_and_rate_limit() {
        assert!(is_authentication_error(
            "[Instagram] checkpoint_required: login required"
        ));
        assert!(is_retryable_message(
            "Instagram rate limit: please wait a few minutes before you try again"
        ));
    }

    #[test]
    fn authentication_is_detected_separately() {
        assert!(is_authentication_error(
            "Sign in to confirm you're not a bot"
        ));
        assert!(!is_authentication_error("Private video"));
        let authentication = classify_message("Sign in to confirm you're not a bot");
        assert_eq!(authentication.kind, MediaErrorKind::Authentication);
        assert!(is_authentication_failure(&authentication));
    }

    #[test]
    fn user_errors_match_the_failure_kind() {
        assert_eq!(user_error(&MediaError::too_long("x")), messages::TOO_LONG);
        assert_eq!(user_error(&MediaError::too_large("x")), messages::TOO_LARGE);
        assert_eq!(
            user_error(&MediaError::photo_post("x")),
            messages::PHOTO_UNSUPPORTED
        );
        assert_eq!(
            user_error(&MediaError::authentication("x")),
            messages::SERVICE_UNAVAILABLE
        );
        assert_eq!(user_error(&MediaError::permanent("x")), messages::ERROR);
    }
}
