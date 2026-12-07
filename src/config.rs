//! Environment-backed settings shared by the bot and worker.
//!
//! Every field maps to one `.env` variable. Empty values for optional
//! variables are treated as "unset", mirroring the previous Python
//! behaviour (an empty `MAX_FILE_SIZE_MB=` must not be a parse error).

use std::path::PathBuf;

/// Settings parsed once at startup. A missing or invalid value is a
/// startup error, never a silent default change.
#[derive(Debug, Clone)]
pub struct Settings {
    /// BotFather token. Required; there is no usable default.
    pub bot_token: String,
    pub redis_url: String,
    pub database_path: PathBuf,
    pub temp_dir: PathBuf,

    pub worker_concurrency: usize,
    pub user_rate_limit: u32,
    pub group_rate_limit: u32,
    pub max_duration_seconds: i64,
    pub max_file_size_mb: Option<u64>,
    pub local_bot_api_url: Option<String>,
    /// Path of the mounted cookie file, used by the worker and self-check.
    pub cookies_path: Option<PathBuf>,
    pub proxy_url: Option<String>,
    pub admin_chat_id: Option<i64>,
    pub dedup_lock_timeout_seconds: u64,
    pub job_timeout_seconds: u64,
    pub quality_prompt_ttl_seconds: u64,
    pub log_level: String,
}

/// Why the environment could not be turned into [`Settings`].
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(pub String);

type Result<T> = std::result::Result<T, ConfigError>;

fn raw(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Some(value.trim().to_owned()),
        _ => None,
    }
}

fn string(name: &str, default: &str) -> String {
    raw(name).unwrap_or_else(|| default.to_owned())
}

fn parse<T>(name: &str, value: &str) -> Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    value
        .parse()
        .map_err(|err| ConfigError(format!("{name} is invalid: {err}")))
}

fn integer<T>(name: &str, default: T) -> Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    match raw(name) {
        Some(value) => parse(name, &value),
        None => Ok(default),
    }
}

fn optional<T>(name: &str) -> Result<Option<T>>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    raw(name).map(|value| parse(name, &value)).transpose()
}

fn bounded<T>(name: &str, value: T, min: T, max: T) -> Result<T>
where
    T: PartialOrd + std::fmt::Display + Copy,
{
    if value < min || value > max {
        return Err(ConfigError(format!(
            "{name} must be between {min} and {max}, got {value}"
        )));
    }
    Ok(value)
}

impl Settings {
    /// Read settings from the process environment (`std::env::var`).
    ///
    /// Docker Compose passes `.env` variables as real environment
    /// variables, which is the supported way to configure both
    /// services. Invalid values fail fast with the variable's name.
    pub fn from_env() -> Result<Self> {
        let bot_token =
            raw("BOT_TOKEN").ok_or_else(|| ConfigError("BOT_TOKEN is required".to_owned()))?;
        let worker_concurrency = bounded(
            "WORKER_CONCURRENCY",
            integer("WORKER_CONCURRENCY", 2u32)?,
            1,
            32,
        )? as usize;
        let user_rate_limit = bounded(
            "USER_RATE_LIMIT",
            integer("USER_RATE_LIMIT", 5u32)?,
            1,
            1_000_000,
        )?;
        let group_rate_limit = integer("GROUP_RATE_LIMIT", 0u32)?;
        let max_duration_seconds = bounded(
            "MAX_DURATION_SECONDS",
            integer::<i64>("MAX_DURATION_SECONDS", 600)?,
            1,
            i64::MAX,
        )?;
        let max_file_size_mb = optional::<u64>("MAX_FILE_SIZE_MB")?;
        if max_file_size_mb == Some(0) {
            return Err(ConfigError("MAX_FILE_SIZE_MB must be positive".to_owned()));
        }
        let dedup_lock_timeout_seconds = bounded(
            "DEDUP_LOCK_TIMEOUT_SECONDS",
            integer::<u64>("DEDUP_LOCK_TIMEOUT_SECONDS", 1800)?,
            30,
            u64::MAX,
        )?;
        let job_timeout_seconds = bounded(
            "JOB_TIMEOUT_SECONDS",
            integer::<u64>("JOB_TIMEOUT_SECONDS", 1800)?,
            60,
            u64::MAX,
        )?;
        let quality_prompt_ttl_seconds = bounded(
            "QUALITY_PROMPT_TTL_SECONDS",
            integer::<u64>("QUALITY_PROMPT_TTL_SECONDS", 600)?,
            60,
            3600,
        )?;
        Ok(Self {
            bot_token,
            redis_url: string("REDIS_URL", "redis://localhost:6379/0"),
            database_path: PathBuf::from(string("DATABASE_PATH", "./data/tytel.db")),
            temp_dir: PathBuf::from(string("TEMP_DIR", "./data/tmp")),
            worker_concurrency,
            user_rate_limit,
            group_rate_limit,
            max_duration_seconds,
            max_file_size_mb,
            local_bot_api_url: raw("LOCAL_BOT_API_URL"),
            cookies_path: raw("COOKIES_PATH").map(PathBuf::from),
            proxy_url: raw("PROXY_URL"),
            admin_chat_id: optional("ADMIN_CHAT_ID")?,
            dedup_lock_timeout_seconds,
            job_timeout_seconds,
            quality_prompt_ttl_seconds,
            log_level: string("LOG_LEVEL", "INFO"),
        })
    }

    /// Upload/output limit in bytes: 50 MB on the hosted Bot API and
    /// 2000 MB against a local Bot API server, unless overridden.
    pub fn upload_limit_bytes(&self) -> u64 {
        let default_mb = if self.local_bot_api_url.is_some() {
            2000
        } else {
            50
        };
        self.max_file_size_mb.unwrap_or(default_mb) * 1024 * 1024
    }

    /// Secrets that must never appear in log lines.
    pub fn secrets(&self) -> Vec<String> {
        let mut secrets = vec![self.bot_token.clone()];
        if let Some(path) = &self.cookies_path {
            secrets.push(path.display().to_string());
        }
        if let Some(proxy) = &self.proxy_url {
            secrets.push(proxy.clone());
        }
        secrets
    }
}
