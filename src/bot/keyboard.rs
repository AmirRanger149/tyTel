//! Quality-prompt keyboards and the callback-data codec.

use teloxide::types::{InlineKeyboardButton, InlineKeyboardMarkup};

#[cfg(test)]
use teloxide::types::InlineKeyboardButtonKind;

use crate::url_utils::VIDEO_HEIGHTS;

/// Callback-data prefix for selection buttons.
pub const QUALITY_CALLBACK_PREFIX: &str = "tyq";
/// Callback value for the audio-only button below the quality buttons.
pub const AUDIO_CALLBACK_VALUE: &str = "audio";
/// Telegram rejects callback data longer than 64 bytes.
pub const MAX_CALLBACK_BYTES: usize = 64;

/// Quality buttons in one row, with an audio-only button below them.
#[must_use]
pub fn quality_keyboard(token: &str) -> InlineKeyboardMarkup {
    let mut qualities: Vec<InlineKeyboardButton> = VIDEO_HEIGHTS
        .iter()
        .map(|height| {
            InlineKeyboardButton::callback(
                format!("{height}p"),
                format!("{QUALITY_CALLBACK_PREFIX}:{token}:{height}"),
            )
        })
        .collect();
    // Highest quality first in the row.
    qualities.sort_by_key(|button| {
        std::cmp::Reverse(
            button
                .text
                .trim_end_matches('p')
                .parse::<u32>()
                .unwrap_or_default(),
        )
    });
    let audio = vec![InlineKeyboardButton::callback(
        "🎵 فقط آهنگ",
        format!("{QUALITY_CALLBACK_PREFIX}:{token}:{AUDIO_CALLBACK_VALUE}"),
    )];
    InlineKeyboardMarkup::new([qualities, audio])
}

/// A parsed selection: the token and either a video height or audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualitySelection {
    pub token: String,
    /// `None` means audio-only.
    pub height: Option<u32>,
}

/// Parse `tyq:<token>:<selection>` callback data, or `None` if the
/// data is not a well-formed quality selection.
///
/// The selection is a video height (`1080`, `720`, ...) from
/// [`VIDEO_HEIGHTS`] or the literal `audio`.
#[must_use]
pub fn parse_quality_callback(data: &str) -> Option<QualitySelection> {
    let mut parts = data.split(':');
    if parts.next()? != QUALITY_CALLBACK_PREFIX {
        return None;
    }
    let token = parts.next()?;
    let selection = parts.next()?;
    if parts.next().is_some() || token.is_empty() {
        return None;
    }
    let height = if selection == AUDIO_CALLBACK_VALUE {
        None
    } else {
        let height: u32 = selection.parse().ok()?;
        if !VIDEO_HEIGHTS.contains(&height) {
            return None;
        }
        Some(height)
    };
    Some(QualitySelection {
        token: token.to_owned(),
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Callback data of one button (teloxide 0.13 nests it in the kind).
    fn callback_data(button: &InlineKeyboardButton) -> &str {
        match &button.kind {
            InlineKeyboardButtonKind::CallbackData(data) => data,
            other => panic!("not a callback button: {other:?}"),
        }
    }

    #[test]
    fn keyboard_offers_each_height_within_callback_limit() {
        let keyboard = quality_keyboard("abcdef012345");
        let row = &keyboard.inline_keyboard[0];
        let texts: Vec<&str> = row.iter().map(|button| button.text.as_str()).collect();
        assert_eq!(texts, vec!["1080p", "720p", "480p", "360p"]);
        for button in row {
            let data = callback_data(button);
            assert!(data.starts_with("tyq:abcdef012345:"), "{data}");
            assert!(data.len() <= MAX_CALLBACK_BYTES, "{data}");
        }
    }

    #[test]
    fn keyboard_has_audio_button_below_the_qualities() {
        let keyboard = quality_keyboard("abcdef012345");
        assert_eq!(keyboard.inline_keyboard.len(), 2);
        let audio_row = &keyboard.inline_keyboard[1];
        assert_eq!(audio_row.len(), 1);
        assert_eq!(callback_data(&audio_row[0]), "tyq:abcdef012345:audio");
        assert!(audio_row[0].text.contains("آهنگ"));
    }

    #[test]
    fn valid_and_invalid_callback_data() {
        assert_eq!(
            parse_quality_callback("tyq:abcdef012345:480"),
            Some(QualitySelection {
                token: "abcdef012345".to_owned(),
                height: Some(480)
            })
        );
        // Audio is a selection too, represented by `None`.
        assert_eq!(
            parse_quality_callback("tyq:abcdef012345:audio"),
            Some(QualitySelection {
                token: "abcdef012345".to_owned(),
                height: None
            })
        );
        for bad in [
            "",
            "tyq:",
            "tyq:abc",
            "tyq:abc:1440",
            "tyq:abc:xyz",
            "other:abc:480",
            "tyq:abc:480:extra",
            "tyq::480",
        ] {
            assert_eq!(parse_quality_callback(bad), None, "{bad}");
        }
    }
}
