//! Shared bot state inserted into the dispatcher as dependencies.

use std::sync::Arc;

use teloxide::types::Me;

use crate::bot::context::BotContext;
use crate::bot::jobs::JobSender;
use crate::cache::Database;
use crate::config::Settings;

/// Everything handlers may ask for, built once at startup.
#[derive(Clone)]
pub struct AppState {
    pub settings: Arc<Settings>,
    pub db: Arc<Database>,
    pub jobs: Arc<JobSender>,
    /// Shared Redis connection for rate limits, pending prompts, and
    /// cache-hit bookkeeping.
    pub redis: Arc<tokio::sync::Mutex<redis::aio::ConnectionManager>>,
    /// The bot's own identity (username) for `@mention` handling.
    pub me: Arc<std::sync::Mutex<Option<Me>>>,
}

impl AppState {
    #[must_use]
    pub fn new(
        settings: Settings,
        db: Database,
        jobs: JobSender,
        redis: redis::aio::ConnectionManager,
    ) -> Self {
        Self {
            settings: Arc::new(settings),
            db: Arc::new(db),
            jobs: Arc::new(jobs),
            redis: Arc::new(tokio::sync::Mutex::new(redis)),
            me: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// The context slice handlers use for cross-cutting behaviour.
    #[must_use]
    pub fn context(&self) -> BotContext {
        BotContext {
            settings: Arc::clone(&self.settings),
            db: Arc::clone(&self.db),
            jobs: Arc::clone(&self.jobs),
            redis: Arc::clone(&self.redis),
        }
    }

    pub fn set_me(&self, me: Me) {
        if let Ok(mut slot) = self.me.lock() {
            *slot = Some(me);
        }
    }

    #[must_use]
    pub fn username(&self) -> String {
        self.me
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|me| me.username().to_owned()))
            .unwrap_or_default()
    }
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AppState")
            .field("database", &self.settings.database_path)
            .finish_non_exhaustive()
    }
}
