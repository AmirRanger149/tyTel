//! Startup, polling, and shutdown for the bot service.

use std::sync::Arc;

use teloxide::prelude::*;
use teloxide::types::BotCommand;

use crate::bot::handlers;
use crate::bot::jobs::JobSender;
use crate::bot::state::AppState;
use crate::cache::Database;
use crate::config::{ConfigError, Settings};
use crate::log;

/// Commands shown by Telegram when a user types `/` in the composer.
#[must_use]
pub fn bot_commands() -> Vec<BotCommand> {
    [
        (
            "compress",
            "Compress a video (reply to it or use as caption)",
        ),
        ("ctl", "Show or change this group's status"),
        ("enable", "Enable link processing"),
        ("disable", "Disable link processing"),
        ("status", "Show group status or set its duration"),
    ]
    .into_iter()
    .map(|(command, description)| BotCommand::new(command, description))
    .collect()
}

/// Build the Telegram client, honouring `LOCAL_BOT_API_URL`.
///
/// The local Bot API server takes the same `bot<token>/<method>` path
/// shape as the hosted one, so pointing teloxide at
/// `http://telegram-bot-api:8081` is all that is needed.
///
/// # Errors
/// Returns a [`ConfigError`] when the URL or token cannot be used.
pub fn create_bot(settings: &Settings) -> Result<Bot, ConfigError> {
    if settings.bot_token.trim().is_empty() {
        return Err(ConfigError("BOT_TOKEN is required".to_owned()));
    }
    let bot = Bot::new(settings.bot_token.clone());
    match &settings.local_bot_api_url {
        Some(url) => {
            let parsed = url::Url::parse(url)
                .map_err(|err| ConfigError(format!("LOCAL_BOT_API_URL is invalid: {err}")))?;
            Ok(bot.set_api_url(parsed))
        }
        None => Ok(bot),
    }
}

/// Run the bot until Ctrl-C / SIGTERM.
///
/// # Errors
/// Returns an error when configuration, Redis, or Telegram startup
/// fails; the process then exits non-zero so orchestration restarts it
/// visibly instead of looping silently.
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let settings = Settings::from_env()?;
    log::init(&settings.log_level, settings.secrets());

    let db = Database::new(settings.database_path.clone());
    db.initialize()?;
    let redis = crate::redis_client::connect(&settings.redis_url).await?;
    let jobs = JobSender::new(redis.clone());
    let state = Arc::new(AppState::new(settings.clone(), db, jobs, redis));
    let bot = create_bot(&settings)?;

    let me = bot.get_me().await?;
    tracing::info!(event = "bot_started", "polling as @{}", me.username());
    state.set_me(me);
    if let Err(err) = bot.set_my_commands(bot_commands()).await {
        tracing::warn!(
            event = "command_menu_failed",
            "could not register Telegram commands: {err}"
        );
    }

    // Endpoints return `Result<(), Infallible>`: handler failures are
    // handled where they happen (so a Telegram redelivery can never
    // duplicate a download), and the error type must be explicit for
    // the dispatcher.
    let handler = dptree::entry()
        .branch(Update::filter_callback_query().endpoint(handlers::handle_callback))
        .branch(Update::filter_message().endpoint(handlers::handle_message));

    let mut dispatcher = Dispatcher::builder(bot, handler)
        .dependencies(dptree::deps![state])
        .enable_ctrlc_handler()
        .build();
    dispatcher.dispatch().await;

    tracing::info!(event = "bot_stopping", "bot stopped");
    Ok(())
}
