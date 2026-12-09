//! Quality selection callbacks (`tyq:<token>:<selection>`).
//!
//! Order of checks matters and mirrors the previous bot:
//! 1. parse the callback data;
//! 2. peek the pending request — a stranger's tap must never burn the
//!    sender's one-shot selection;
//! 3. verify the group is still enabled;
//! 4. atomically claim (GETDEL), so a double tap yields one download;
//! 5. answer from cache when the quality is already known, otherwise
//!    enqueue.
//!
//! Handler failures update the prompt with Persian text and do not
//! retry through the dispatcher, because a Telegram redelivery could
//! enqueue the same download twice.

use teloxide::prelude::*;
use teloxide::types::{MaybeInaccessibleMessage, MessageId};

use crate::bot::context::BotContext;
use crate::bot::jobs::JobRequest;
use crate::bot::keyboard::{parse_quality_callback, QualitySelection};
use crate::messages;
use crate::pending::{claim_pending_download, peek_pending_download, PendingDownload};
use crate::telegram::send_cached_media;
use crate::url_utils::cache_quality;

/// Answer a callback; a failed alert is cosmetic and never retried.
async fn answer(bot: &Bot, callback: &CallbackQuery, text: &str) {
    let _ = bot
        .answer_callback_query(callback.id.clone())
        .text(text.to_owned())
        .show_alert(true)
        .await;
}

/// Clear the "loading" spinner without extra text.
async fn answer_plain(bot: &Bot, callback: &CallbackQuery) {
    let _ = bot.answer_callback_query(callback.id.clone()).await;
}

/// Update the prompt text after a successful selection (or clear it).
async fn edit_prompt(bot: &Bot, chat_id: ChatId, message_id: MessageId, text: &str) {
    if let Err(err) = bot.edit_message_text(chat_id, message_id, text).await {
        // The prompt may already have been edited or deleted; the
        // download itself is already queued/cached, so this is cosmetic.
        tracing::debug!(event = "quality_prompt_edit_failed", "edit failed: {err}");
    }
}

fn callback_message_parts(callback: &CallbackQuery) -> Option<(ChatId, MessageId)> {
    match callback.message.as_ref()? {
        MaybeInaccessibleMessage::Regular(message) => Some((message.chat.id, message.id)),
        MaybeInaccessibleMessage::Inaccessible(_) => None,
    }
}

/// Handle one quality-selection callback.
pub async fn handle_quality_selection(bot: &Bot, callback: &CallbackQuery, ctx: &BotContext) {
    let Some(selection) = callback.data.as_deref().and_then(parse_quality_callback) else {
        answer(bot, callback, messages::QUALITY_INVALID).await;
        return;
    };
    let Some((chat_id, prompt_id)) = callback_message_parts(callback) else {
        answer(bot, callback, messages::QUALITY_EXPIRED).await;
        return;
    };

    let mut redis = ctx.redis.lock().await;
    // Peek before claiming: ownership is checked against the stored
    // request first; the atomic claim only happens for the owner.
    let peeked = match peek_pending_download(&mut *redis, &selection.token).await {
        Ok(Some(pending)) => pending,
        Ok(None) | Err(_) => {
            answer(bot, callback, messages::QUALITY_EXPIRED).await;
            return;
        }
    };
    if peeked.user_id != callback.from.id.0 || peeked.chat_id != chat_id.0 {
        answer(bot, callback, messages::QUALITY_NOT_YOURS).await;
        return;
    }

    let enabled = ctx
        .db
        .get_group_settings(peeked.chat_id)
        .map(|settings| settings.enabled)
        .unwrap_or(false);
    if !enabled {
        answer(bot, callback, messages::QUALITY_EXPIRED).await;
        return;
    }

    // One-shot claim: a second tap finds nothing and is told the
    // selection expired instead of queueing a duplicate.
    let claimed = match claim_pending_download(&mut *redis, &selection.token).await {
        Ok(Some(pending)) => pending,
        Ok(None) | Err(_) => {
            answer(bot, callback, messages::QUALITY_EXPIRED).await;
            return;
        }
    };
    drop(redis);

    let QualitySelection { height, .. } = selection;
    let audio_only = height.is_none();
    let quality = match cache_quality(audio_only, height) {
        Ok(quality) => quality,
        Err(_) => {
            answer(bot, callback, messages::QUALITY_INVALID).await;
            return;
        }
    };

    let reply_target = PromptTarget {
        chat_id,
        prompt_id,
        height,
    };
    if serve_from_cache(bot, callback, &claimed, &quality, reply_target, ctx).await {
        return;
    }

    let job = JobRequest {
        chat_id: claimed.chat_id,
        message_id: claimed.message_id,
        user_id: claimed.user_id,
        url: claimed.url.clone(),
        audio_only,
        quality,
        max_duration: claimed.max_duration,
        source_file_id: None,
        source_as_document: false,
    };
    match ctx.jobs.enqueue(&job).await {
        Ok(_durable) => {
            answer_plain(bot, callback).await;
            let text = match height {
                Some(height) => messages::quality_selected(height),
                None => messages::AUDIO_SELECTED.to_owned(),
            };
            edit_prompt(bot, chat_id, prompt_id, &text).await;
        }
        Err(err) => {
            tracing::error!(
                event = "enqueue_failed",
                chat_id = claimed.chat_id,
                "could not enqueue media job: {err}"
            );
            answer(bot, callback, messages::QUALITY_EXPIRED).await;
        }
    }
}

/// Where the prompt to update lives, and what was chosen.
#[derive(Debug, Clone, Copy)]
struct PromptTarget {
    chat_id: ChatId,
    prompt_id: MessageId,
    /// `None` means audio-only.
    height: Option<u32>,
}

/// Answer straight from the cache when this quality was delivered
/// before. Returns `true` when the request is fully handled.
async fn serve_from_cache(
    bot: &Bot,
    callback: &CallbackQuery,
    pending: &PendingDownload,
    quality: &str,
    target: PromptTarget,
    ctx: &BotContext,
) -> bool {
    let PromptTarget {
        chat_id,
        prompt_id,
        height,
    } = target;
    let Ok(Some(cached)) = ctx.db.get_cached(&pending.url, quality) else {
        return false;
    };
    let sent = send_cached_media(
        bot,
        chat_id,
        MessageId(pending.message_id),
        &cached.file_id,
        &cached.media_type,
    )
    .await;
    match sent {
        Ok(_) => {
            answer_plain(bot, callback).await;
            let text = match height {
                Some(height) => messages::quality_selected(height),
                None => messages::AUDIO_SELECTED.to_owned(),
            };
            edit_prompt(bot, chat_id, prompt_id, &text).await;
            true
        }
        Err(err) => {
            // The stored file_id went stale; drop it so the next
            // request downloads fresh media.
            tracing::warn!(
                event = "cache_entry_invalid",
                chat_id = chat_id.0,
                "cached file_id rejected, evicting: {err}"
            );
            let _ = ctx.db.delete_cached(&pending.url, quality);
            false
        }
    }
}
