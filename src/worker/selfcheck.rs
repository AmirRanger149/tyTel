//! Startup diagnostics: yt-dlp version, external tools, cookie file.
//!
//! Nothing here prevents startup: every problem is a warning with a
//! fix hint, because a missing Deno or an invalid cookie export should
//! leave the worker running (and visible in the logs) rather than
//! crash-looping.

use std::path::Path;

use crate::config::Settings;

const NETSCAPE_HEADERS: [&[u8]; 2] = [b"# Netscape HTTP Cookie File", b"# HTTP Cookie File"];
/// Cookie files are small; the cap only guards against a mis-mounted
/// large file being read whole at startup.
const MAX_COOKIE_BYTES: u64 = 2_000_001;
const TOOL_HINTS: [(&str, &str); 3] = [
    (
        "deno",
        "install Deno and ensure it is on PATH (the Docker image includes it)",
    ),
    ("ffmpeg", "install ffmpeg and ensure it is on PATH"),
    ("ffprobe", "install ffmpeg/ffprobe and ensure it is on PATH"),
];

/// Log version, tool availability, and cookie readiness.
pub fn run_startup_self_check(settings: &Settings) {
    match yt_dlp_version() {
        Some(version) => tracing::info!(
            event = "startup_ytdlp",
            "Startup check: yt-dlp version {version}"
        ),
        None => tracing::warn!(
            event = "startup_ytdlp_missing",
            "Startup check: yt-dlp is not on PATH; fix: install yt-dlp (the Docker image includes it)"
        ),
    }
    for (tool, hint) in TOOL_HINTS {
        if which(tool).is_some() {
            tracing::info!(event = "startup_tool", "Startup check: {tool} found");
        } else {
            tracing::warn!(
                event = "startup_tool_missing",
                "Startup check: {tool} not found; fix: {hint}"
            );
        }
    }
    check_cookies(settings);
}

/// Resolve an executable on `PATH` (replaces `shutil.which`).
#[must_use]
pub fn which(tool: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(tool))
        .find(|candidate| candidate.is_file())
}

fn yt_dlp_version() -> Option<String> {
    let executable = which("yt-dlp")?;
    let output = std::process::Command::new(executable)
        .arg("--version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!version.is_empty()).then_some(version)
}

/// True when a Netscape cookie dump carries an Instagram `sessionid`.
///
/// Only the cookie's presence is reported — never its value. Netscape
/// lines are tab-separated: domain, flag, path, secure, expiry, name,
/// value. Some exporters prefix cookie lines with `#HttpOnly_`; those
/// lines are cookies, not comments.
#[must_use]
pub fn has_instagram_session(content: &[u8]) -> bool {
    let text = String::from_utf8_lossy(content);
    for line in text.lines() {
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        if line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 7 {
            continue;
        }
        let domain = fields[0].to_lowercase();
        let (name, value) = (fields[5], fields[6]);
        if domain.ends_with("instagram.com") && name == "sessionid" && !value.is_empty() {
            return true;
        }
    }
    false
}

fn check_cookies(settings: &Settings) {
    let Some(path) = settings.cookies_path.as_deref() else {
        tracing::warn!(
            event = "startup_cookies_missing",
            "Startup check: cookies file not present; fix: mount a Netscape-format cookies file read-only and set COOKIES_PATH"
        );
        return;
    };
    if !path.is_file() {
        tracing::warn!(
            event = "startup_cookies_missing",
            "Startup check: cookies file not present; fix: mount a Netscape-format cookies file read-only and set COOKIES_PATH"
        );
        return;
    }
    let content = match read_capped(path) {
        Ok(content) => content,
        Err(kind) => {
            // Never include the error text: it can contain the cookie path.
            tracing::warn!(
                event = "startup_cookies_unreadable",
                "Startup check: cookies file could not be read ({kind:?}); fix: make it readable by the non-root worker"
            );
            return;
        }
    };
    let head = &content[..content.len().min(512)];
    let has_header = NETSCAPE_HEADERS
        .iter()
        .any(|header| head.starts_with(header));
    if !has_header {
        tracing::warn!(
            event = "startup_cookies_invalid",
            "Startup check: cookies file has no supported Netscape header; fix: export cookies in Netscape format"
        );
        return;
    }
    tracing::info!(
        event = "startup_cookies_valid",
        "Startup check: cookies file present with a supported Netscape header"
    );
    if has_instagram_session(&content) {
        tracing::info!(
            event = "startup_instagram_session",
            "Startup check: Instagram session cookie found"
        );
    } else {
        tracing::warn!(
            event = "startup_instagram_session_missing",
            "Startup check: no Instagram session cookie in the cookies file; Instagram may reject downloads; \
             fix: export cookies from a browser signed in to Instagram with a separate account and merge them into the same file"
        );
    }
}

fn read_capped(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buffer = Vec::new();
    file.by_ref()
        .take(MAX_COOKIE_BYTES)
        .read_to_end(&mut buffer)?;
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netscape_header_detection() {
        assert!(!NETSCAPE_HEADERS[0].is_empty());
        let content = b"# Netscape HTTP Cookie File\nsecret=value\n";
        assert!(!has_instagram_session(content));
    }

    #[test]
    fn instagram_session_is_detected_by_name_and_domain() {
        let content = b"# Netscape HTTP Cookie File\n\
            .google.com\tTRUE\t/\tTRUE\t1893456000\tSID\tgoogle-secret\n\
            .instagram.com\tTRUE\t/\tTRUE\t1893456000\tsessionid\tig-secret-value\n";
        assert!(has_instagram_session(content));
    }

    #[test]
    fn non_session_instagram_cookies_do_not_count() {
        let content = b"# Netscape HTTP Cookie File\n\
            .instagram.com\tTRUE\t/\tTRUE\t1893456000\tcsrftoken\ttoken-value\n";
        assert!(!has_instagram_session(content));
        // Empty values are not a usable session.
        let empty = b".instagram.com\tTRUE\t/\tTRUE\t1893456000\tsessionid\t\n";
        assert!(!has_instagram_session(empty));
    }

    #[test]
    fn http_only_prefixed_lines_are_cookies() {
        let content = b"# Netscape HTTP Cookie File\n\
            #HttpOnly_.instagram.com\tTRUE\t/\tTRUE\t1893456000\tsessionid\tsecret\n";
        assert!(has_instagram_session(content));
    }

    #[test]
    fn which_finds_a_known_binary() {
        // `sh` exists on every platform we build for.
        assert!(which("sh").is_some());
        assert!(which("definitely-not-a-real-tool-xyz").is_none());
    }
}
