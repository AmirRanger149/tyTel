//! Group settings commands: `/enable`, `/disable`, `/ctl`, `/status`.
//!
//! The rules are unchanged from the previous bot:
//! * only administrators may change state;
//! * a bare `/ctl` or `/status` reports state to anyone;
//! * malformed commands answer «کامند یافت نشد!» and nothing else;
//! * `/status duration N` accepts 30 up to the global limit.

use teloxide::requests::Requester;
use teloxide::types::UserId;
use teloxide::Bot;
use teloxide::types::Message;

use crate::bot::context::{command_token, is_admin, GroupMessage};
use crate::bot::state::AppState;
use crate::cache::GroupSettings;
use crate::messages;

/// Handle a settings command. Returns `true` when the message was one
/// of the settings commands (handled or deliberately answered), so the
/// dispatcher can fall through to link handling otherwise.
pub async fn handle_settings_command(
    bot: &Bot,
    message: &Message,
    group: &GroupMessage,
    settings: &GroupSettings,
    state: &AppState,
) -> bool {
    let Some(token) = command_token(&group.text) else {
        return false;
    };
    match token.as_str() {
        "/enable" => {
            set_enabled(bot, message, group, state, true).await;
            true
        }
        "/disable" => {
            set_enabled(bot, message, group, state, false).await;
            true
        }
        "/ctl" => {
            control_group(bot, message, group, settings, state).await;
            true
        }
        "/status" => {
            group_status(bot, message, group, settings, state).await;
            true
        }
        _ => false,
    }
}

async fn reply(message: &Message, bot: &Bot, text: impl Into<String>) {
    let _ = message.reply(bot, text.into()).await;
}

async fn require_admin(bot: &Bot, message: &Message, group: &GroupMessage) -> bool {
    let admin = is_admin(bot, group.chat_id, UserId(group.from_id))
        .await
        .unwrap_or(false);
    if !admin {
        reply(message, bot, messages::ADMIN_ONLY).await;
    }
    admin
}

async fn set_enabled(
    bot: &Bot,
    message: &Message,
    group: &GroupMessage,
    state: &AppState,
    enabled: bool,
) {
    if !require_admin(bot, message, group).await {
        return;
    }
    match state.db.set_group_enabled(group.chat_id.0, enabled) {
        Ok(()) => {
            reply(
                message,
                bot,
                if enabled {
                    messages::ENABLED_REPLY
                } else {
                    messages::DISABLED_REPLY
                },
            )
            .await;
        }
        Err(err) => {
            tracing::error!(
                event = "group_setting_failed",
                chat_id = group.chat_id.0,
                "could not store group state: {err}"
            );
            reply(message, bot, messages::ERROR).await;
        }
    }
}

/// `/ctl on` and `/ctl off`; bare `/ctl` reports the current state.
async fn control_group(
    bot: &Bot,
    message: &Message,
    group: &GroupMessage,
    settings: &GroupSettings,
    state: &AppState,
) {
    let parts: Vec<&str> = group.text.split_whitespace().collect();
    match parts.len() {
        1 => {
            let enabled = if settings.enabled {
                messages::ENABLED_STATE
            } else {
                messages::DISABLED_STATE
            };
            reply(message, bot, messages::bot_state(enabled)).await;
        }
        2 => match parts[1].to_lowercase().as_str() {
            "on" | "enable" => set_enabled(bot, message, group, state, true).await,
            "off" | "disable" => set_enabled(bot, message, group, state, false).await,
            _ => reply(message, bot, messages::COMMAND_NOT_FOUND).await,
        },
        _ => reply(message, bot, messages::COMMAND_NOT_FOUND).await,
    }
}

/// `/status` and `/status duration N`.
async fn group_status(
    bot: &Bot,
    message: &Message,
    group: &GroupMessage,
    settings: &GroupSettings,
    state: &AppState,
) {
    let parts: Vec<&str> = group.text.split_whitespace().collect();
    if parts.len() == 1 {
        let enabled = if settings.enabled {
            messages::ENABLED_STATE
        } else {
            messages::DISABLED_STATE
        };
        let duration = settings.effective_max_duration(state.settings.max_duration_seconds);
        reply(message, bot, messages::group_status(enabled, duration)).await;
        return;
    }

    if !require_admin(bot, message, group).await {
        return;
    }
    if parts.len() != 3 {
        reply(message, bot, messages::COMMAND_NOT_FOUND).await;
        return;
    }
    let setting = parts[1].to_lowercase();
    let value = parts[2].to_lowercase();
    if setting != "duration" {
        reply(message, bot, messages::COMMAND_NOT_FOUND).await;
        return;
    }
    let Ok(seconds) = value.parse::<i64>() else {
        reply(message, bot, messages::COMMAND_NOT_FOUND).await;
        return;
    };
    let global_max = state.settings.max_duration_seconds;
    if !(30..=global_max).contains(&seconds) {
        reply(message, bot, messages::duration_range(global_max)).await;
        return;
    }
    match state.db.set_group_duration(group.chat_id.0, seconds) {
        Ok(()) => reply(message, bot, messages::duration_set(seconds)).await,
        Err(err) => {
            tracing::error!(
                event = "group_setting_failed",
                chat_id = group.chat_id.0,
                "could not store group duration: {err}"
            );
            reply(message, bot, messages::ERROR).await;
        }
    }
}
