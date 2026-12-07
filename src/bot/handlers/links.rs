//! Link messages: validate, rate limit, and show the quality prompt.
//!
//! Nothing is queued until the sender taps a button; the prompt
//! carries a one-shot Redis token (`crate::pending`).

use teloxide::requests::Requester;
use teloxide::Bot;

use crate::bot::context::{command_token, GroupMessage};
use crate::bot::keyboard::quality_keyboard;
use crate::bot::state::AppState;
use crate::cache::GroupSettings;
use crate::messages;
use crate::pending::{store_pending_download, PendingDownload};
use crate::rate_limit::{current_window, RateLimiter};
use crate::telegram::reply_text;
use crate::url_utils::{contains_url, extract_urls};
use teloxide::payloads::SendMessageSetters;

/// True when the message is a command rather than link content, so the
/// link handler leaves it alone (the command fallback owns those).
#[must_use]
pub fn is_command(text: &str) -> bool {
    command_token(text).is_some()
}

/// Handle a non-command group message.
pub async fn handle_links(
    bot: &Bot,
    group: &GroupMessage,
    settings: &GroupSettings,
    state: &AppState,
) {
    if is_command(&group.text) {
        return;
    }
    if !group.has_sender() {
        return;
    }
    let urls = extract_urls(&group.text);
    if urls.is_empty() {
        if contains_url(&group.text) {
            let _ = reply_text(bot, group.chat_id, group.message_id, messages::UNSUPPORTED).await;
        }
        return;
    }

    let max_duration = settings.effective_max_duration(state.settings.max_duration_seconds);
    let mut redis = state.redis.lock().await;
    let mut queue_failed = false;
    let mut rate_notice_sent = false;
    for url in urls {
        // The rate limit is charged when the link is accepted, before
        // any selection prompt is shown.
        let allowed = {
            let mut limiter = RateLimiter::new(
                &mut *redis,
                state.settings.user_rate_limit,
                state.settings.group_rate_limit,
                current_window(),
            );
            limiter.allow(group.from_id, group.chat_id.0).await
        };
        match allowed {
            Ok(true) => {}
            Ok(false) => {
                if !rate_notice_sent {
                    let _ =
                        reply_text(bot, group.chat_id, group.message_id, messages::RATE_LIMITED)
                            .await;
                    rate_notice_sent = true;
                }
                continue;
            }
            Err(err) => {
                tracing::error!(
                    event = "rate_limit_failed",
                    chat_id = group.chat_id.0,
                    user_id = group.from_id,
                    "rate limit store failed: {err}"
                );
                if !rate_notice_sent {
                    let _ = reply_text(bot, group.chat_id, group.message_id, messages::QUEUE_ERROR)
                        .await;
                    rate_notice_sent = true;
                }
                continue;
            }
        }

        let pending = PendingDownload {
            chat_id: group.chat_id.0,
            message_id: group.message_id.0,
            user_id: group.from_id,
            url: url.clone(),
            max_duration,
        };
        let ttl = state.settings.quality_prompt_ttl_seconds;
        match store_pending_download(&mut *redis, &pending, ttl).await {
            Ok(token) => {
                let prompt = bot
                    .send_message(group.chat_id, messages::QUALITY_PROMPT)
                    .reply_parameters(
                        teloxide::types::ReplyParameters::new(group.message_id)
                            .allow_sending_without_reply(),
                    )
                    .reply_markup(quality_keyboard(&token))
                    .await;
                if let Err(err) = prompt {
                    queue_failed = true;
                    tracing::error!(
                        event = "quality_prompt_failed",
                        chat_id = group.chat_id.0,
                        "could not send quality prompt: {err}"
                    );
                }
            }
            Err(err) => {
                queue_failed = true;
                tracing::error!(
                    event = "quality_prompt_failed",
                    chat_id = group.chat_id.0,
                    "could not store pending download: {err}"
                );
            }
        }
    }
    if queue_failed {
        let _ = reply_text(bot, group.chat_id, group.message_id, messages::QUEUE_ERROR).await;
    }
}
