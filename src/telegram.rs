//! Media sending shared by the bot (cache hits) and the worker
//! (fresh downloads).

use std::path::Path;

use teloxide::payloads::{SendAudioSetters, SendDocumentSetters, SendVideoSetters};
use teloxide::prelude::*;
use teloxide::types::{InputFile, Message, MessageId, ReplyParameters};

/// Reply to the original link message, tolerating its deletion.
fn reply_to(message_id: MessageId) -> ReplyParameters {
    ReplyParameters::new(message_id).allow_sending_without_reply()
}

/// Reply in a chat, tolerating deletion of the message being replied to.
///
/// teloxide 0.13 has no `Message::reply` convenience method, so the
/// reply parameters are built explicitly here and reused everywhere.
///
/// # Errors
/// Returns [`teloxide::RequestError`] for send failures.
pub async fn reply_text(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    text: impl Into<String>,
) -> Result<Message, teloxide::RequestError> {
    bot.send_message(chat_id, text)
        .reply_parameters(reply_to(message_id))
        .await
}

/// Send media already stored on Telegram's side (`file_id` reuse).
///
/// # Errors
/// Returns [`teloxide::RequestError`]; callers that treat a bad
/// `file_id` as a cache miss should match on it and evict the entry.
pub async fn send_cached_media(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    file_id: &str,
    media_type: &str,
) -> Result<Message, teloxide::RequestError> {
    let file = InputFile::file_id(file_id.to_owned());
    match media_type {
        "audio" => {
            bot.send_audio(chat_id, file)
                .reply_parameters(reply_to(message_id))
                .await
        }
        "video" => {
            bot.send_video(chat_id, file)
                .reply_parameters(reply_to(message_id))
                .await
        }
        _ => {
            bot.send_document(chat_id, file)
                .reply_parameters(reply_to(message_id))
                .await
        }
    }
}

/// Upload a local file, streaming it to Telegram.
///
/// # Errors
/// Returns [`teloxide::RequestError`] for upload failures.
pub async fn send_local_media(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    path: &Path,
    media_type: &str,
) -> Result<Message, teloxide::RequestError> {
    let file = InputFile::file(path);
    match media_type {
        "audio" => {
            bot.send_audio(chat_id, file)
                .reply_parameters(reply_to(message_id))
                .await
        }
        "video" => {
            bot.send_video(chat_id, file)
                .supports_streaming(true)
                .reply_parameters(reply_to(message_id))
                .await
        }
        _ => {
            bot.send_document(chat_id, file)
                .reply_parameters(reply_to(message_id))
                .await
        }
    }
}

/// The `file_id` of the media that came back from a successful send.
///
/// # Errors
/// Returns an error when Telegram's response carried no matching media,
/// which would mean caching a value that can never be reused.
pub fn sent_file_id(message: &Message, media_type: &str) -> Result<String, &'static str> {
    let file = match media_type {
        "audio" => message.audio().map(|audio| &audio.file),
        "video" => message.video().map(|video| &video.file),
        _ => message.document().map(|document| &document.file),
    };
    file.map(|meta| meta.id.clone())
        .ok_or("Telegram response did not contain a file_id")
}

/// True when Telegram rejected a request because the bot cannot reach
/// the chat any more (bot removed, kicked, chat not found). Those are
/// permanent for this job.
#[must_use]
pub fn is_permanent_chat_error(error: &teloxide::RequestError) -> bool {
    // Matching on the message text keeps this independent of which
    // variants the teloxide version happens to name.
    let text = error.to_string().to_lowercase();
    text.contains("bot was blocked")
        || text.contains("chat not found")
        || text.contains("bot is not a member")
        || text.contains("group chat was upgraded")
        || text.contains("user is deactivated")
}

/// True when Telegram rejected the media itself (bad `file_id`,
/// oversized, invalid content). The cache entry should be dropped.
#[must_use]
pub fn is_bad_media_error(error: &teloxide::RequestError) -> bool {
    match error {
        teloxide::RequestError::Api(_) => !is_permanent_chat_error(error),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_parameters_allow_missing_target() {
        let parameters = reply_to(MessageId(5));
        assert_eq!(parameters.message_id, MessageId(5));
        assert_eq!(parameters.allow_sending_without_reply, Some(true));
    }

    #[test]
    fn chat_errors_are_separated_from_media_errors() {
        let blocked = teloxide::RequestError::Api(teloxide::ApiError::BotBlocked);
        assert!(is_permanent_chat_error(&blocked));
        assert!(!is_bad_media_error(&blocked));

        let invalid = teloxide::RequestError::Api(teloxide::ApiError::Unknown(
            "wrong file identifier".to_owned(),
        ));
        assert!(!is_permanent_chat_error(&invalid));
        assert!(is_bad_media_error(&invalid));
    }

    #[test]
    fn sent_file_id_requires_matching_media() {
        // Field order follows teloxide's own video fixture: the
        // untagged `MessageKind` tries variants in order, and
        // `thumbnail` sits ahead of `file_id` in the upstream test.
        let message: Message = serde_json::from_str(
            r#"{
                "message_id": 9,
                "date": 1700000000,
                "chat": {"id": -1001, "type": "supergroup", "title": "g"},
                "video": {
                    "duration": 4,
                    "width": 640,
                    "height": 360,
                    "mime_type": "video/mp4",
                    "thumbnail": {
                        "file_id": "thumb",
                        "file_unique_id": "tu",
                        "file_size": 100,
                        "width": 320,
                        "height": 180
                    },
                    "file_id": "video-file",
                    "file_unique_id": "u",
                    "file_size": 1000
                }
            }"#,
        )
        .expect("message json");
        assert_eq!(sent_file_id(&message, "video"), Ok("video-file".to_owned()));
        assert!(sent_file_id(&message, "audio").is_err());
    }
}
