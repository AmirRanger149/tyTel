//! Structured JSON logging with secret redaction.
//!
//! Every log line is a single JSON object with `timestamp`, `level`,
//! `target`, and `message`, plus optional structured fields
//! (`event`, `chat_id`, `user_id`, `job_id`, `url`, `attempt`) so
//! container log collectors can index them.

use std::io;

use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::EnvFilter;

/// Extra structured fields the formatter copies into each JSON line.
const CONTEXT_FIELDS: &[&str] = &[
    "event",
    "chat_id",
    "user_id",
    "job_id",
    "url",
    "attempt",
    "message_id",
];

struct JsonVisitor {
    message: String,
    fields: Vec<(String, String)>,
}

impl Visit for JsonVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
            return;
        }
        if CONTEXT_FIELDS.contains(&field.name()) {
            self.fields
                .push((field.name().to_owned(), value.to_owned()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let rendered = format!("{value:?}");
        if field.name() == "message" {
            self.message.push_str(&rendered);
            return;
        }
        if CONTEXT_FIELDS.contains(&field.name()) {
            self.fields.push((
                field.name().to_owned(),
                rendered.trim_matches('"').to_owned(),
            ));
        }
    }
}

/// Formats each event as one JSON object.
pub struct JsonFormatter {
    secrets: Vec<String>,
}

impl JsonFormatter {
    #[must_use]
    pub fn new(secrets: Vec<String>) -> Self {
        Self {
            secrets: secrets.into_iter().filter(|s| !s.is_empty()).collect(),
        }
    }

    fn redact(&self, text: &str) -> String {
        crate::sanitize::sanitize_message(text, &self.secrets)
    }
}

impl<S, N> FormatEvent<S, N> for JsonFormatter
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> std::fmt::Result {
        let mut visitor = JsonVisitor {
            message: String::new(),
            fields: Vec::new(),
        };
        event.record(&mut visitor);

        let level = match *event.metadata().level() {
            tracing::Level::ERROR => "ERROR",
            tracing::Level::WARN => "WARN",
            tracing::Level::INFO => "INFO",
            tracing::Level::DEBUG => "DEBUG",
            tracing::Level::TRACE => "TRACE",
        };
        let mut payload = serde_json::Map::new();
        payload.insert(
            "timestamp".to_owned(),
            serde_json::Value::String(chrono_like_timestamp()),
        );
        payload.insert(
            "level".to_owned(),
            serde_json::Value::String(level.to_owned()),
        );
        payload.insert(
            "target".to_owned(),
            serde_json::Value::String(event.metadata().target().to_owned()),
        );
        payload.insert(
            "message".to_owned(),
            serde_json::Value::String(self.redact(&visitor.message)),
        );
        for (name, value) in visitor.fields {
            payload.insert(name, serde_json::Value::String(self.redact(&value)));
        }
        writeln!(writer, "{}", serde_json::Value::Object(payload))
    }
}

/// ISO-8601 UTC timestamp without pulling in `chrono`.
fn chrono_like_timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as i64;
    let millis = now.subsec_millis();
    let (year, month, day, hour, minute, second) = civil_from_unix(secs);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Convert a Unix timestamp to a UTC civil date/time (days-from-civil
/// inverse, valid from 1970 onwards).
fn civil_from_unix(timestamp: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = timestamp.div_euclid(86_400);
    let seconds_of_day = timestamp.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    if month <= 2 {
        year += 1;
    }
    (
        year,
        month,
        day,
        (seconds_of_day / 3_600) as u32,
        (seconds_of_day % 3_600 / 60) as u32,
        (seconds_of_day % 60) as u32,
    )
}

/// Install the global JSON subscriber. Safe to call once per process.
///
/// * `level` is a tracing filter directive such as `INFO` or
///   `info,redis=debug`; an invalid value falls back to `info`.
/// * `secrets` are redacted from every message and field.
pub fn init(level: &str, secrets: Vec<String>) {
    let filter = EnvFilter::try_new(level).unwrap_or_else(|_| EnvFilter::new("info"));
    let formatter = JsonFormatter::new(secrets);
    let subscriber = tracing_subscriber::fmt()
        .event_format(formatter)
        .with_env_filter(filter)
        .with_writer(io::stdout);
    let _ = subscriber.try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_has_iso_shape() {
        let stamp = chrono_like_timestamp();
        assert_eq!(stamp.len(), 24, "{stamp}");
        assert!(stamp.ends_with('Z'));
        assert_eq!(&stamp[4..5], "-");
    }

    #[test]
    fn civil_conversion_matches_known_dates() {
        assert_eq!(civil_from_unix(0), (1970, 1, 1, 0, 0, 0));
        // 2024-02-29T12:34:56Z
        let (y, m, d, hh, mm, ss) = civil_from_unix(1_709_210_096);
        assert_eq!((y, m, d, hh, mm, ss), (2024, 2, 29, 12, 34, 56));
    }
}
