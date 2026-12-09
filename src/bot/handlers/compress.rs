//! `/compress` for videos uploaded to the group.
//!
//! Users reply to a video with `/compress`, or send the command as the
//! video's caption. The worker remuxes the uploaded streams without
//! re-encoding, preserving exact video quality and resolution.

use teloxide::prelude::*;

use crate::bot::context::{command_token, GroupMessage};
use crate::bot::jobs::JobRequest;
use crate::bot::state::AppState;
use crate::messages;
use crate::telegram::reply_text;
use crate::url_utils::DEFAULT_VIDEO_HEIGHT;

/// Handle `/compress`; returns `true` when this message was the command.
pub async fn handle_compress(
    bot: &Bot,
    message: &Message,
    group: &GroupMessage,
    state: &AppState,
) -> bool {
    if command_token(&group.text).as_deref() != Some("/compress") {
        return false;
    }

    let media = video_file(message).or_else(|| message.reply_to_message().and_then(video_file));
    let Some((file_id, source_as_document)) = media else {
        let _ = reply_text(
            bot,
            group.chat_id,
            group.message_id,
            messages::COMPRESS_USAGE,
        )
        .await;
        return true;
    };

    let job = JobRequest {
        chat_id: group.chat_id.0,
        message_id: group.message_id.0,
        user_id: group.from_id,
        url: String::new(),
        audio_only: false,
        quality: format!("video-{DEFAULT_VIDEO_HEIGHT}p"),
        max_duration: state.settings.max_duration_seconds,
        source_file_id: Some(file_id),
        source_as_document,
    };
    match state.jobs.enqueue(&job).await {
        Ok(_) => {
            let _ = reply_text(
                bot,
                group.chat_id,
                group.message_id,
                messages::COMPRESS_QUEUED,
            )
            .await;
        }
        Err(err) => {
            tracing::error!(
                event = "compress_enqueue_failed",
                chat_id = group.chat_id.0,
                "could not enqueue Telegram video compression: {err}"
            );
            let _ = reply_text(bot, group.chat_id, group.message_id, messages::QUEUE_ERROR).await;
        }
    }
    true
}

/// Extract a Telegram video from either a video message or a video file
/// sent as a document. Other document types are deliberately rejected.
fn video_file(message: &Message) -> Option<(String, bool)> {
    if let Some(video) = message.video() {
        return Some((video.file.id.clone(), false));
    }
    message.document().and_then(|document| {
        let is_video = document
            .mime_type
            .as_ref()
            .is_some_and(|mime| mime.type_() == "video");
        is_video.then(|| (document.file.id.clone(), true))
    })
}
