//! Message and callback routing for the bot.
//!
//! Rules that must survive any refactor:
//! * only group/supergroup messages are considered at all;
//! * a disabled group only sees `/ctl`, `/enable`, and `/status`;
//! * known settings commands win over link handling;
//! * messages addressed to another bot (`/cmd@other_bot`) are ignored;
//! * the unknown-command fallback runs last and answers exactly
//!   «کامند یافت نشد!».

pub mod compress;
pub mod links;
pub mod quality;
pub mod settings_commands;

use std::sync::Arc;

use crate::bot::context::{addressed_to_other_bot, guard, GroupMessage};
use crate::bot::state::AppState;
use crate::messages;
use teloxide::prelude::*;

/// Entry point for one new group message.
///
/// Only `UpdateKind::Message` reaches this handler, matching the
/// previous bot: an edited message is not a new download request.
pub async fn handle_message(
    bot: Bot,
    message: Message,
    state: Arc<AppState>,
) -> Result<(), std::convert::Infallible> {
    let Some(mut group) = GroupMessage::parse(&message) else {
        return Ok(());
    };
    let own_username = state.username();
    if addressed_to_other_bot(&group.text, &own_username) {
        return Ok(());
    }
    let settings = match guard(&state.db, &group).await {
        Ok(Some(settings)) => settings,
        Ok(None) => return Ok(()),
        Err(err) => {
            tracing::error!(
                event = "group_settings_failed",
                chat_id = group.chat_id.0,
                "could not load group settings, ignoring message: {err}"
            );
            return Ok(());
        }
    };
    group.settings = settings.clone();

    if compress::handle_compress(&bot, &message, &group, &state).await {
        return Ok(());
    }
    if settings_commands::handle_settings_command(&bot, &message, &group, &settings, &state).await {
        return Ok(());
    }
    if !settings.enabled {
        // Guarded earlier, but keep the invariant local too.
        return Ok(());
    }
    links::handle_links(&bot, &group, &settings, &state).await;
    Ok(())
}

/// Entry point for one callback-query update.
pub async fn handle_callback(
    bot: Bot,
    callback: CallbackQuery,
    state: Arc<AppState>,
) -> Result<(), std::convert::Infallible> {
    let Some(data) = callback.data.as_deref() else {
        return Ok(());
    };
    if !data.starts_with(crate::bot::keyboard::QUALITY_CALLBACK_PREFIX) {
        return Ok(());
    }
    let ctx = state.context();
    quality::handle_quality_selection(&bot, &callback, &ctx).await;
    Ok(())
}

/// Text for commands nothing claimed. Kept here so the fallback and the
/// settings handlers cannot drift apart.
pub const UNKNOWN_TEXT: &str = messages::COMMAND_NOT_FOUND;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_command_text_matches_settings_handlers() {
        assert_eq!(UNKNOWN_TEXT, messages::COMMAND_NOT_FOUND);
        assert_eq!(UNKNOWN_TEXT, "کامند یافت نشد!");
    }
}
