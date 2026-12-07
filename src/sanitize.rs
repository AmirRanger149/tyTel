//! Redaction of credentials, cookies, cookie paths, and non-video URL
//! queries in anything that reaches a log.
//!
//! Media URLs are kept (they help debugging) but every query parameter
//! except YouTube's `v` is dropped, because share links often carry
//! tracking tokens.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use url::{form_urlencoded, Url};

static URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s<>"']+"#).unwrap());
static BOT_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d{5,}:[A-Za-z0-9_-]{20,}\b").unwrap());
static AUTHORIZATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bAuthorization\s*:\s*(?:Bearer\s+[^\s,;]+|[^\s,;]+)").unwrap()
});
static COOKIE_HEADER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bCookie\s*:\s*[^\s;]+=[^\s;]*(?:;\s*[^\s;]+=[^\s;]*)*").unwrap()
});
static SECRET_FIELD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(token|access[_-]?token|api[_-]?(?:key|hash|secret)|session(?:id|token)|password|cookiefile)(\s*[=:]\s*)([^\s,;&]+)",
    )
    .unwrap()
});
static COOKIE_VALUE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(SID|HSID|SSID|APISID|SAPISID|SIDCC|__Secure-[A-Z0-9]+)=([^\s;,&]+)")
        .unwrap()
});
static COOKIE_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:[\w./\\-]*\.yt-dlp-cookies\.txt|[\w./\\-]*cookies?\.txt)").unwrap()
});

/// Strip credentials and non-video query parameters from one URL,
/// preserving trailing punctuation that belonged to the sentence.
fn sanitize_url_text(raw: &str) -> String {
    let mut body = raw;
    let mut trailing = String::new();
    while let Some(last) = body.chars().last() {
        if ".,!?;:،؛)".contains(last) {
            trailing.insert(0, last);
            body = &body[..body.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    let Ok(mut parsed) = Url::parse(body) else {
        return format!("[redacted-url]{trailing}");
    };
    let keep_video_id = parsed
        .query_pairs()
        .find(|(name, _)| name == "v")
        .map(|(_, value)| value.into_owned());
    parsed.set_query(None);
    if let Some(video_id) = keep_video_id.filter(|value| !value.is_empty()) {
        parsed.set_query(Some(
            &form_urlencoded::Serializer::new(String::new())
                .append_pair("v", &video_id)
                .finish(),
        ));
    }
    parsed.set_fragment(None);
    format!("{parsed}{trailing}")
}

/// Redact credentials, cookies, sensitive paths, and non-video URL
/// queries. `sensitive_values` are literal strings (token, cookie path,
/// proxy URL) replaced wholesale.
#[must_use]
pub fn sanitize_message(message: &str, sensitive_values: &[String]) -> String {
    let mut text = message.to_owned();
    for value in sensitive_values {
        if !value.is_empty() {
            text = text.replace(value.as_str(), "[redacted]");
        }
    }
    text = URL_RE
        .replace_all(&text, |caps: &Captures<'_>| sanitize_url_text(&caps[0]))
        .into_owned();
    text = AUTHORIZATION_RE
        .replace_all(&text, "Authorization: [redacted]")
        .into_owned();
    text = COOKIE_HEADER_RE
        .replace_all(&text, "Cookie: [redacted]")
        .into_owned();
    text = COOKIE_VALUE_RE
        .replace_all(&text, "${1}=[redacted-cookie]")
        .into_owned();
    text = SECRET_FIELD_RE
        .replace_all(&text, "${1}${2}[redacted]")
        .into_owned();
    text = BOT_TOKEN_RE
        .replace_all(&text, "[redacted-token]")
        .into_owned();
    text = COOKIE_PATH_RE
        .replace_all(&text, "[redacted-cookie-path]")
        .into_owned();
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_credentials_cookies_paths_and_queries() {
        let source_path = "/private/secrets/cookies.txt";
        let raw = format!(
            "Authorization: Bearer super-secret \
             Cookie: SID=very-secret; HSID=also-secret \
             token=abc123 https://youtube.com/watch?v=video123&utm_source=x \
             {source_path} 123456:ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghi"
        );
        let clean = sanitize_message(&raw, &[source_path.to_owned(), "super-secret".to_owned()]);
        for secret in [
            "super-secret",
            "very-secret",
            "also-secret",
            "abc123",
            "utm_source",
            source_path,
            "123456:ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghi",
            "[redacted]",
        ] {
            if secret == "[redacted]" {
                assert!(clean.contains(secret), "{clean}");
                continue;
            }
            assert!(!clean.contains(secret), "{secret} leaked in {clean}");
        }
        assert!(clean.contains("v=video123"), "{clean}");
        assert!(!sanitize_message("SAPISID=standalone-secret", &[]).contains("standalone-secret"));
    }

    #[test]
    fn keeps_plain_video_urls_readable() {
        let clean = sanitize_message("downloading https://youtu.be/video123.", &[]);
        assert_eq!(clean, "downloading https://youtu.be/video123.");
    }

    #[test]
    fn empty_secret_list_is_harmless() {
        assert_eq!(sanitize_message("nothing secret", &[]), "nothing secret");
    }
}
