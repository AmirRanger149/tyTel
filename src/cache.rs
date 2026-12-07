//! SQLite cache keyed by normalized URL and quality, plus per-group
//! settings.
//!
//! The schema is identical to the previous Python implementation, so a
//! database created by an older version keeps working (including the
//! ignored legacy `audio_only` column, if present).
//!
//! Calls are synchronous and short. Each one opens a connection, which
//! is cheap for SQLite with WAL enabled and avoids sharing a mutex
//! between the bot's handlers and the worker tasks.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};

/// One cached Telegram file, reusable across groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub file_id: String,
    pub media_type: String,
}

/// Per-group enable/disable state and duration cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupSettings {
    pub chat_id: i64,
    pub enabled: bool,
    pub max_duration: Option<i64>,
}

impl GroupSettings {
    /// The limit that actually applies, clamped by the global one.
    #[must_use]
    pub fn effective_max_duration(&self, global_max: i64) -> i64 {
        self.max_duration
            .map_or(global_max, |own| own.min(global_max))
    }
}

/// Handle to the SQLite file; cheap to clone.
#[derive(Debug, Clone)]
pub struct Database {
    path: PathBuf,
}

type DbResult<T> = Result<T, rusqlite::Error>;

impl Database {
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn connect(&self) -> DbResult<Connection> {
        let connection = Connection::open(&self.path)?;
        connection.busy_timeout(Duration::from_secs(30))?;
        connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=30000;")?;
        Ok(connection)
    }

    /// Create the directory and tables, switch the file to WAL.
    ///
    /// # Errors
    /// Returns an error if the directory or database cannot be
    /// created; startup should fail loudly in that case.
    pub fn initialize(&self) -> DbResult<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
        }
        let connection = self.connect()?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS media_cache (
                normalized_url TEXT NOT NULL,
                quality TEXT NOT NULL,
                file_id TEXT NOT NULL,
                media_type TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                PRIMARY KEY (normalized_url, quality)
            );

            -- Audio is a per-link choice, not a group setting. Databases
            -- created by older versions may carry an audio_only column;
            -- it is ignored and harmless.
            CREATE TABLE IF NOT EXISTS group_settings (
                chat_id INTEGER PRIMARY KEY,
                enabled INTEGER NOT NULL DEFAULT 1,
                max_duration INTEGER
            );",
        )?;
        Ok(())
    }

    /// # Errors
    /// Returns an error if the query fails.
    pub fn get_cached(&self, normalized_url: &str, quality: &str) -> DbResult<Option<CacheEntry>> {
        let connection = self.connect()?;
        connection
            .query_row(
                "SELECT file_id, media_type FROM media_cache \
                 WHERE normalized_url=? AND quality=?",
                params![normalized_url, quality],
                |row| {
                    Ok(CacheEntry {
                        file_id: row.get(0)?,
                        media_type: row.get(1)?,
                    })
                },
            )
            .optional()
    }

    /// # Errors
    /// Returns an error if the insert fails.
    pub fn store_cached(
        &self,
        normalized_url: &str,
        quality: &str,
        file_id: &str,
        media_type: &str,
    ) -> DbResult<()> {
        let connection = self.connect()?;
        connection.execute(
            "INSERT INTO media_cache (normalized_url, quality, file_id, media_type) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(normalized_url, quality) DO UPDATE SET \
                 file_id=excluded.file_id, \
                 media_type=excluded.media_type, \
                 created_at=CURRENT_TIMESTAMP",
            params![normalized_url, quality, file_id, media_type],
        )?;
        Ok(())
    }

    /// # Errors
    /// Returns an error if the delete fails.
    pub fn delete_cached(&self, normalized_url: &str, quality: &str) -> DbResult<()> {
        let connection = self.connect()?;
        connection.execute(
            "DELETE FROM media_cache WHERE normalized_url=? AND quality=?",
            params![normalized_url, quality],
        )?;
        Ok(())
    }

    /// Unknown groups default to enabled with no local duration cap.
    ///
    /// # Errors
    /// Returns an error if the query fails.
    pub fn get_group_settings(&self, chat_id: i64) -> DbResult<GroupSettings> {
        let connection = self.connect()?;
        let found = connection
            .query_row(
                "SELECT chat_id, enabled, max_duration FROM group_settings WHERE chat_id=?",
                params![chat_id],
                |row| {
                    Ok(GroupSettings {
                        chat_id: row.get(0)?,
                        enabled: row.get::<_, i64>(1)? != 0,
                        max_duration: row.get(2)?,
                    })
                },
            )
            .optional()?;
        Ok(found.unwrap_or(GroupSettings {
            chat_id,
            enabled: true,
            max_duration: None,
        }))
    }

    /// # Errors
    /// Returns an error if the upsert fails.
    pub fn set_group_enabled(&self, chat_id: i64, enabled: bool) -> DbResult<()> {
        let connection = self.connect()?;
        connection.execute(
            "INSERT INTO group_settings (chat_id, enabled) VALUES (?, ?) \
             ON CONFLICT(chat_id) DO UPDATE SET enabled=excluded.enabled",
            params![chat_id, i64::from(enabled)],
        )?;
        Ok(())
    }

    /// # Errors
    /// Returns an error if the upsert fails.
    pub fn set_group_duration(&self, chat_id: i64, seconds: i64) -> DbResult<()> {
        let connection = self.connect()?;
        connection.execute(
            "INSERT INTO group_settings (chat_id, max_duration) VALUES (?, ?) \
             ON CONFLICT(chat_id) DO UPDATE SET max_duration=excluded.max_duration",
            params![chat_id, seconds],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = Database::new(dir.path().join("cache.db"));
        db.initialize().expect("initialize");
        (dir, db)
    }

    #[test]
    fn sqlite_uses_wal_and_busy_timeout() {
        let (_dir, db) = database();
        let connection = db.connect().unwrap();
        let journal: String = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        let busy: i64 = connection
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal.to_lowercase(), "wal");
        assert_eq!(busy, 30000);
    }

    #[test]
    fn cache_is_scoped_by_url_and_quality() {
        let (_dir, db) = database();
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        assert_eq!(db.get_cached(url, "video-720p").unwrap(), None);
        db.store_cached(url, "video-720p", "video-id", "video")
            .unwrap();
        db.store_cached(url, "audio", "audio-id", "audio").unwrap();
        assert_eq!(
            db.get_cached(url, "video-720p").unwrap(),
            Some(CacheEntry {
                file_id: "video-id".to_owned(),
                media_type: "video".to_owned()
            })
        );
        assert_eq!(
            db.get_cached(url, "audio").unwrap(),
            Some(CacheEntry {
                file_id: "audio-id".to_owned(),
                media_type: "audio".to_owned()
            })
        );
    }

    #[test]
    fn group_settings_default_and_persist() {
        let (_dir, db) = database();
        let defaults = db.get_group_settings(-1001).unwrap();
        assert!(defaults.enabled);
        assert_eq!(defaults.max_duration, None);
        db.set_group_enabled(-1001, false).unwrap();
        db.set_group_duration(-1001, 300).unwrap();
        let updated = db.get_group_settings(-1001).unwrap();
        assert!(!updated.enabled);
        assert_eq!(updated.max_duration, Some(300));
    }

    #[test]
    fn stale_cache_entry_can_be_replaced_and_deleted() {
        let (_dir, db) = database();
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        db.store_cached(url, "video-720p", "old", "video").unwrap();
        db.store_cached(url, "video-720p", "new", "video").unwrap();
        assert_eq!(
            db.get_cached(url, "video-720p").unwrap().unwrap().file_id,
            "new"
        );
        db.delete_cached(url, "video-720p").unwrap();
        assert_eq!(db.get_cached(url, "video-720p").unwrap(), None);
    }

    #[test]
    fn legacy_audio_only_column_is_tolerated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.db");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE group_settings (
                        chat_id INTEGER PRIMARY KEY,
                        enabled INTEGER NOT NULL DEFAULT 1,
                        audio_only INTEGER NOT NULL DEFAULT 0,
                        max_duration INTEGER
                    );",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO group_settings (chat_id, enabled) VALUES (-5, 0)",
                    [],
                )
                .unwrap();
        }
        let db = Database::new(&path);
        db.initialize().unwrap();
        let settings = db.get_group_settings(-5).unwrap();
        assert!(!settings.enabled);
        assert_eq!(settings.max_duration, None);
    }

    #[test]
    fn effective_duration_is_clamped_by_global_limit() {
        let settings = GroupSettings {
            chat_id: 1,
            enabled: true,
            max_duration: Some(900),
        };
        assert_eq!(settings.effective_max_duration(600), 600);
        let stricter = GroupSettings {
            chat_id: 1,
            enabled: true,
            max_duration: Some(120),
        };
        assert_eq!(stricter.effective_max_duration(600), 120);
        let inherited = GroupSettings {
            chat_id: 1,
            enabled: true,
            max_duration: None,
        };
        assert_eq!(inherited.effective_max_duration(600), 600);
    }
}
