//! Cross-cutting bot behaviour: the per-update context, the group
//! guard, and admin checks.
//!
//! Handlers stay small by taking [`BotContext`] plus the parsed
//! inputs. The group guard mirrors the previous middleware: a disabled
//! group only ever sees `/ctl`, `/enable`, and `/status`, so the bot
//! can always be turned back on.

use std::sync::Arc;

use teloxide::requests::Requester;
use teloxide::types::{Chat, ChatId, Message, MessageId, UserId};

use crate::cache::{Database, GroupSettings};
use crate::config::Settings;
use crate::messages;

/// Everything a handler needs, cloned cheaply per update.
#[derive(Clone)]
pub struct BotContext {
    pub settings: Arc<Settings>,
    pub db: Arc<Database>,
    pub jobs: Arc<crate::bot::jobs::JobSender>,
    pub redis: Arc<tokio::sync::Mutex<redis::aio::ConnectionManager>>,
}

/// A group message that passed the guard.
#[derive(Debug, Clone)]
pub struct GroupMessage {
    pub chat_id: ChatId,
    pub chat: Chat,
    pub message_id: MessageId,
    pub from_id: u64,
    pub text: String,
    pub settings: GroupSettings,
}

impl GroupMessage {
    /// Try to turn a raw message into a group message. Returns `None`
    /// for private chats, channels, and messages without text.
    pub fn parse(message: &Message) -> Option<Self> {
        let chat = message.chat.clone();
        if !chat.is_group() && !chat.is_supergroup() {
            return None;
        }
        let text = message.text().or_else(|| message.caption())?.to_owned();
        let chat_id = chat.id;
        // `Message::from` is a deprecated getter in teloxide 0.13; the
        // field is the supported accessor.
        let from_id = message.from.as_ref().map(|user| user.id.0).unwrap_or(0);
        Some(Self {
            chat_id,
            from_id,
            chat,
            message_id: message.id,
            text,
            settings: GroupSettings {
                chat_id: chat_id.0,
                enabled: true,
                max_duration: None,
            },
        })
    }

    /// True when the message carries no sender (anonymous channel
    /// posts cannot pick qualities).
    #[must_use]
    pub fn has_sender(&self) -> bool {
        self.from_id != 0
    }
}

/// The command token of a message, e.g. `/ctl@tytel_bot` → `/ctl`.
#[must_use]
pub fn command_token(text: &str) -> Option<String> {
    let first = text.split_whitespace().next()?;
    if !first.starts_with('/') {
        return None;
    }
    let bare = first.split('@').next().unwrap_or(first);
    Some(bare.to_lowercase())
}

/// Is this command addressed to a different bot in the group?
#[must_use]
pub fn addressed_to_other_bot(text: &str, own_username: &str) -> bool {
    let Some(first) = text.split_whitespace().next() else {
        return false;
    };
    if !first.starts_with('/') {
        return false;
    }
    match first.split_once('@') {
        Some((_, username)) => !username.eq_ignore_ascii_case(own_username),
        None => false,
    }
}

/// Commands a disabled group still answers.
pub fn allowed_while_disabled(token: Option<&str>) -> bool {
    matches!(token, Some("/ctl" | "/enable" | "/status" | "/compress"))
}

/// Group guard: returns the effective settings when the message may be
/// handled, `None` when the group is off and the message is not a
/// control command.
///
/// # Errors
/// Returns an error when the settings lookup fails, so a broken
/// database cannot silently let a disabled group through.
pub async fn guard(
    db: &Database,
    message: &GroupMessage,
) -> rusqlite::Result<Option<GroupSettings>> {
    let settings = db.get_group_settings(message.chat_id.0)?;
    let token = command_token(&message.text);
    if !settings.enabled && !allowed_while_disabled(token.as_deref()) {
        return Ok(None);
    }
    Ok(Some(settings))
}

/// True when `user_id` is the group creator or an administrator.
///
/// # Errors
/// Returns the Telegram error when the membership lookup fails; the
/// caller answers with the generic "admin only" text rather than
/// granting the change.
pub async fn is_admin(
    bot: &teloxide::Bot,
    chat_id: ChatId,
    user_id: UserId,
) -> Result<bool, teloxide::RequestError> {
    use teloxide::types::ChatMemberKind;
    let member = bot.get_chat_member(chat_id, user_id).await?;
    Ok(matches!(
        member.kind,
        ChatMemberKind::Owner(_) | ChatMemberKind::Administrator(_)
    ))
}

/// Shared admin-only text, used by every settings handler.
pub const ADMIN_ONLY: &str = messages::ADMIN_ONLY;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_tokens_strip_the_bot_suffix() {
        assert_eq!(command_token("/ctl on").as_deref(), Some("/ctl"));
        assert_eq!(command_token("/ctl@tytel_bot on").as_deref(), Some("/ctl"));
        assert_eq!(command_token("  /Status  ").as_deref(), Some("/status"));
        assert_eq!(command_token("https://youtu.be/abc"), None);
    }

    #[test]
    fn commands_for_other_bots_are_detected() {
        assert!(addressed_to_other_bot("/start@other_bot", "tytel_bot"));
        assert!(!addressed_to_other_bot("/start@tytel_bot", "tytel_bot"));
        assert!(!addressed_to_other_bot("/start", "tytel_bot"));
        assert!(!addressed_to_other_bot("plain text", "tytel_bot"));
    }

    #[test]
    fn disabled_groups_keep_control_commands() {
        for token in [
            Some("/ctl"),
            Some("/enable"),
            Some("/status"),
            Some("/compress"),
        ] {
            assert!(allowed_while_disabled(token), "{token:?}");
        }
        for token in [Some("/disable"), Some("/settings"), Some("/start"), None] {
            assert!(!allowed_while_disabled(token), "{token:?}");
        }
    }

    #[test]
    fn group_message_requires_group_and_text() {
        let private: Message = serde_json::from_str(
            r#"{
                "message_id": 1,
                "date": 1700000000,
                "chat": {"id": 42, "type": "private", "first_name": "A"},
                "from": {"id": 42, "is_bot": false, "first_name": "A"},
                "text": "hi"
            }"#,
        )
        .unwrap();
        assert!(GroupMessage::parse(&private).is_none());

        let group: Message = serde_json::from_str(
            r#"{
                "message_id": 7,
                "date": 1700000000,
                "chat": {"id": -1001, "type": "supergroup", "title": "g"},
                "from": {"id": 7, "is_bot": false, "first_name": "A"},
                "text": "https://youtu.be/abcDEF123"
            }"#,
        )
        .unwrap();
        let parsed = GroupMessage::parse(&group).expect("group message");
        assert_eq!(parsed.chat_id.0, -1001);
        assert_eq!(parsed.from_id, 7);
        assert_eq!(parsed.message_id.0, 7);
        assert!(parsed.has_sender());
    }
}
