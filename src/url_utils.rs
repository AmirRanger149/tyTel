//! URL extraction, validation, normalization, and quality naming.
//!
//! The domain allowlist is deliberately strict: only YouTube and
//! Instagram media URLs leave this module. Everything else returns
//! `None` so callers can tell "no link" from "unsupported link".

use std::sync::LazyLock;

use regex::Regex;
use url::{form_urlencoded, Url};

/// Video heights offered by the quality prompt, highest first. The
/// yt-dlp selector, the cache key, and the compression ladder all
/// derive from this list, so it is the only place to extend.
pub const VIDEO_HEIGHTS: [u32; 4] = [1080, 720, 480, 360];

/// Fallback for legacy/unparseable quality strings and for jobs queued
/// before quality selection existed. Deliberately not `VIDEO_HEIGHTS[0]`.
pub const DEFAULT_VIDEO_HEIGHT: u32 = 720;

static URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s<>()\[\]{}"']+"#).unwrap());
/// Either a full URL, or a bare YouTube/Instagram link such as
/// `youtu.be/xyz` / `instagram.com/p/abc`. The bare form needs a
/// boundary in front; because the `regex` crate has no look-behind it
/// is expressed as "start of text or a non-host character" and the
/// leading character is skipped when the match is normalized.
static MEDIA_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"https?://[^\s<>()\[\]{}"']+|(?:^|[^\w.-])(?:www\.)?(?:youtube\.com|youtu\.be|instagram\.com)/[^\s<>()\[\]{}"']+"#,
    )
    .unwrap()
});
static YOUTUBE_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{6,20}$").unwrap());
static INSTAGRAM_PATH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/(?:p|reel|reels|tv|stories)/[^/]+(?:/[^/]+)?/?$").unwrap());
static YOUTUBE_PATH_KIND_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/(?:shorts|embed|live)/([^/]+)$").unwrap());
static MULTI_SLASH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/{2,}").unwrap());
static VIDEO_QUALITY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^video-(\d+)p$").unwrap());

const TRAILING_PUNCTUATION: &str = ".,!?;:،؛";

/// True when `text` contains something that looks like a URL, even an
/// unsupported one. Used to answer unsupported links distinctly.
#[must_use]
pub fn contains_url(text: &str) -> bool {
    URL_RE.is_match(text)
}

fn domain_matches(hostname: &str, domain: &str) -> bool {
    hostname == domain || hostname.ends_with(&format!(".{domain}"))
}

/// Return a canonical media URL, or `None` for unsupported/unsafe
/// URLs. Credentials in the URL, non-HTTP schemes, and lookalike
/// domains are all rejected.
#[must_use]
pub fn normalize_url(raw_url: &str) -> Option<String> {
    let candidate = raw_url.trim();
    let candidate = candidate
        .trim_end_matches(|ch: char| TRAILING_PUNCTUATION.contains(ch))
        .trim_end();
    let candidate = if candidate.to_ascii_lowercase().starts_with("http://")
        || candidate.to_ascii_lowercase().starts_with("https://")
    {
        candidate.to_owned()
    } else {
        format!("https://{candidate}")
    };
    let parsed = Url::parse(&candidate).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let hostname = parsed.host_str()?.to_ascii_lowercase();
    let hostname = hostname.trim_end_matches('.').to_owned();

    if domain_matches(&hostname, "youtu.be") {
        let video_id = parsed.path().trim_start_matches('/').split('/').next()?;
        if !YOUTUBE_ID_RE.is_match(video_id) {
            return None;
        }
        return Some(format!("https://www.youtube.com/watch?v={video_id}"));
    }

    if domain_matches(&hostname, "youtube.com") {
        let path = parsed.path().trim_end_matches('/');
        let video_id = if path == "/watch" {
            parsed
                .query_pairs()
                .find(|(name, _)| name == "v")
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default()
        } else {
            YOUTUBE_PATH_KIND_RE
                .captures(path)
                .map(|captures| captures[1].to_owned())?
        };
        if !YOUTUBE_ID_RE.is_match(&video_id) {
            return None;
        }
        return Some(format!("https://www.youtube.com/watch?v={video_id}"));
    }

    if domain_matches(&hostname, "instagram.com") {
        let collapsed = MULTI_SLASH_RE.replace_all(parsed.path(), "/");
        let path = collapsed.trim_end_matches('/');
        if !INSTAGRAM_PATH_RE.is_match(&format!("{path}/")) {
            return None;
        }
        return Some(format!("https://www.instagram.com{path}"));
    }
    None
}

/// Extract, validate, normalize, and de-duplicate URLs in message
/// text. Unsupported links are dropped, not returned.
///
/// Bare-domain matches may carry one leading boundary character (the
/// space or punctuation that preceded the link); it is removed here so
/// `youtu.be/xyz` and `; instagram.com/p/abc` both normalize cleanly.
#[must_use]
pub fn extract_urls(text: &str) -> Vec<String> {
    let mut normalized: Vec<String> = Vec::new();
    for found in MEDIA_URL_RE.find_iter(text) {
        let raw = found.as_str();
        let candidate = if raw.to_ascii_lowercase().starts_with("http") {
            raw
        } else {
            let rest = &raw[raw.chars().next().map_or(0, char::len_utf8)..];
            let lower = rest.to_ascii_lowercase();
            if lower.starts_with("www.")
                || lower.starts_with("youtube.com")
                || lower.starts_with("youtu.be")
                || lower.starts_with("instagram.com")
            {
                rest
            } else {
                raw
            }
        };
        if let Some(url) = normalize_url(candidate) {
            if !normalized.contains(&url) {
                normalized.push(url);
            }
        }
    }
    normalized
}

/// Cache key for one quality: each height is cached separately.
///
/// # Errors
/// Returns an error for heights outside [`VIDEO_HEIGHTS`], so a typo
/// can never silently become a different cache entry.
pub fn cache_quality(audio_only: bool, max_height: Option<u32>) -> Result<String, String> {
    if audio_only {
        return Ok("audio".to_owned());
    }
    let height = max_height.unwrap_or(DEFAULT_VIDEO_HEIGHT);
    if !VIDEO_HEIGHTS.contains(&height) {
        return Err(format!("unsupported video height: {height}"));
    }
    Ok(format!("video-{height}p"))
}

/// The height encoded in a `video-<height>p` quality, or `None` for
/// audio, legacy, and malformed quality strings.
#[must_use]
pub fn parse_video_height(quality: &str) -> Option<u32> {
    let captures = VIDEO_QUALITY_RE.captures(quality)?;
    let height: u32 = captures[1].parse().ok()?;
    VIDEO_HEIGHTS.contains(&height).then_some(height)
}

/// yt-dlp format selector capping video quality at `max_height`.
///
/// "720p" names the *short* side of the frame, so the cap has to work
/// in both orientations: a landscape video is capped by height, but a
/// portrait video (Instagram reels, YouTube Shorts) is capped by
/// width, because a 720x1280 reel has height 1280 and a plain
/// `[height<=720]` filter matches nothing. Every filter uses the `?`
/// form so formats without height/width metadata still pass; the size
/// limit plus compression bound the result instead.
///
/// # Errors
/// Returns an error for heights outside [`VIDEO_HEIGHTS`].
pub fn video_format(max_height: u32) -> Result<String, String> {
    if !VIDEO_HEIGHTS.contains(&max_height) {
        return Err(format!("unsupported video height: {max_height}"));
    }
    Ok(format!(
        concat!(
            "bestvideo[height<=?{h}][width>=?{h}]+bestaudio",
            "/best[width<=?{h}][height>=?{h}]",
            "/bestvideo[width<=?{h}]+bestaudio",
            "/best[height<=?{h}]",
            "/bestvideo+bestaudio",
            "/bv*",
            "/b",
            "/best",
        ),
        h = max_height
    ))
}

/// Format selector for Instagram, tolerant of missing metadata.
///
/// Instagram's extractor often returns formats without reliable
/// height/width fields, and its combined formats are the norm, so this
/// leads with `bv*` (any format carrying video) instead of the split
/// stream `bestvideo`. The chain ends with `/b/best` so selection
/// degrades to the best available format rather than failing.
///
/// # Errors
/// Returns an error for heights outside [`VIDEO_HEIGHTS`].
pub fn instagram_format(max_height: u32) -> Result<String, String> {
    if !VIDEO_HEIGHTS.contains(&max_height) {
        return Err(format!("unsupported video height: {max_height}"));
    }
    Ok(format!(
        concat!(
            "bv*[height<=?{h}]+ba",
            "/bv*[width<=?{h}]+ba",
            "/b[width<=?{h}][height>=?{h}]",
            "/b[height<=?{h}]",
            "/bv*",
            "/b",
            "/best",
        ),
        h = max_height
    ))
}

/// True for Instagram media URLs (needs [`instagram_format`]).
#[must_use]
pub fn is_instagram_url(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(|host| host.to_ascii_lowercase()))
        .is_some_and(|host| domain_matches(&host, "instagram.com"))
}

/// Query-string encoding of a single `v` parameter (kept for parity
/// with the redirect-safe URL builder).
#[must_use]
pub fn watch_url(video_id: &str) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("v", video_id)
        .finish();
    format!("https://www.youtube.com/watch?{query}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_normalizes_youtube_variants() {
        let text = "first https://youtu.be/dQw4w9WgXcQ?t=10, then \
                    https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=abc and \
                    https://youtube.com/shorts/dQw4w9WgXcQ";
        assert_eq!(
            extract_urls(text),
            vec!["https://www.youtube.com/watch?v=dQw4w9WgXcQ"]
        );
    }

    #[test]
    fn bare_media_links_and_persian_punctuation() {
        assert_eq!(
            extract_urls("youtu.be/dQw4w9WgXcQ، instagram.com/p/ABC123؛"),
            vec![
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "https://www.instagram.com/p/ABC123",
            ]
        );
    }

    #[test]
    fn embed_and_live_are_supported() {
        for path in ["embed", "live"] {
            assert_eq!(
                normalize_url(&format!("https://www.youtube.com/{path}/abcDEF_1234?x=1")),
                Some("https://www.youtube.com/watch?v=abcDEF_1234".to_owned())
            );
        }
    }

    #[test]
    fn rejects_youtube_playlist_channel_and_lookalikes() {
        for url in [
            "https://youtube.com/playlist?list=abc",
            "https://youtube.com/@channel",
            "https://youtube.com.evil.example/watch?v=dQw4w9WgXcQ",
            "https://evil-youtube.com/watch?v=dQw4w9WgXcQ",
            "https://user:secret@youtube.com/watch?v=dQw4w9WgXcQ",
            "ftp://youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be/",
        ] {
            assert_eq!(normalize_url(url), None, "{url}");
        }
    }

    #[test]
    fn instagram_posts_reels_tv_and_stories() {
        let cases = [
            (
                "https://instagram.com/p/ABC_123/?utm_source=share",
                "https://www.instagram.com/p/ABC_123",
            ),
            (
                "https://www.instagram.com/reel/ABC-123/",
                "https://www.instagram.com/reel/ABC-123",
            ),
            (
                "https://instagram.com/reels/ABC123?igsh=secret",
                "https://www.instagram.com/reels/ABC123",
            ),
            (
                "https://instagram.com/tv/ABC123",
                "https://www.instagram.com/tv/ABC123",
            ),
            (
                "https://instagram.com/stories/some.user/123456/",
                "https://www.instagram.com/stories/some.user/123456",
            ),
        ];
        for (raw, expected) in cases {
            assert_eq!(normalize_url(raw).as_deref(), Some(expected), "{raw}");
        }
    }

    #[test]
    fn rejects_instagram_profiles_and_lookalikes() {
        for url in [
            "https://instagram.com/some.profile/",
            "https://instagram.com/explore/",
            "https://instagram.com.evil.example/p/ABC123",
        ] {
            assert_eq!(normalize_url(url), None, "{url}");
        }
    }

    #[test]
    fn ignores_non_urls_and_unsupported_domains() {
        assert!(extract_urls("hello https://example.com/video").is_empty());
        assert!(contains_url("hello https://example.com/video"));
        assert!(!contains_url("hello there"));
    }

    #[test]
    fn cache_quality_per_height() {
        assert_eq!(cache_quality(true, None).as_deref(), Ok("audio"));
        assert_eq!(cache_quality(false, None).as_deref(), Ok("video-720p"));
        assert_eq!(
            cache_quality(false, Some(1080)).as_deref(),
            Ok("video-1080p")
        );
        assert_eq!(cache_quality(false, Some(480)).as_deref(), Ok("video-480p"));
        assert_eq!(cache_quality(false, Some(360)).as_deref(), Ok("video-360p"));
        assert!(cache_quality(false, Some(1440)).is_err());
    }

    #[test]
    fn parse_video_height_round_trips() {
        assert_eq!(parse_video_height("video-1080p"), Some(1080));
        assert_eq!(parse_video_height("video-720p"), Some(720));
        assert_eq!(parse_video_height("video-480p"), Some(480));
        assert_eq!(parse_video_height("video-1440p"), None);
        assert_eq!(parse_video_height("audio"), None);
        assert_eq!(parse_video_height(""), None);
        assert_eq!(parse_video_height("video-abc"), None);
    }

    #[test]
    fn video_format_caps_height() {
        assert_eq!(
            video_format(480).unwrap(),
            concat!(
                "bestvideo[height<=?480][width>=?480]+bestaudio",
                "/best[width<=?480][height>=?480]",
                "/bestvideo[width<=?480]+bestaudio",
                "/best[height<=?480]",
                "/bestvideo+bestaudio",
                "/bv*",
                "/b",
                "/best",
            )
        );
        assert!(video_format(720).unwrap().contains("height<=?720"));
        assert!(video_format(720).unwrap().contains("width<=?720"));
        assert!(video_format(1080).unwrap().ends_with("/best"));
        assert!(video_format(200).is_err());
    }

    #[test]
    fn instagram_format_is_tolerant_of_missing_metadata() {
        let selector = instagram_format(720).unwrap();
        assert!(selector.starts_with("bv*[height<=?720]+ba"), "{selector}");
        assert!(selector.ends_with("/best"), "{selector}");
        assert!(instagram_format(1440).is_err());
    }

    #[test]
    fn instagram_url_detection() {
        assert!(is_instagram_url("https://www.instagram.com/reel/ABC123"));
        assert!(!is_instagram_url(
            "https://www.youtube.com/watch?v=abcDEF123"
        ));
        assert!(!is_instagram_url("not a url"));
    }
}
