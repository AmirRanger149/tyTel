//! The bot's long-polling service.
//!
//! The bot validates links, applies group settings and rate limits,
//! shows the quality prompt, and enqueues jobs. It never downloads
//! media.

pub mod context;
pub mod handlers;
pub mod jobs;
pub mod keyboard;
pub mod main;
pub mod state;
