use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use rusqlite::{params, types::Value, Connection, OpenFlags, Row};

use crate::dedup;
use crate::paths;
use crate::types::Record;

const DB_FILENAME: &str = "usage.db";
const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

static INITIALIZED_PATHS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PreservedStats {
    pub preserved_entries: usize,
    pub unfrozen_preserved_entries: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct ImportResult {
    pub total: usize,
    pub imported: usize,
    pub skipped_duplicates: usize,
}

pub struct Cache {
    conn: Connection,
}

impl Cache {
    pub fn open() -> crate::error::Result<Self> {
        Self::open_with_busy_timeout(DEFAULT_BUSY_TIMEOUT)
    }

    #[cfg(test)]
    pub(crate) fn open_in_memory_for_test() -> Self {
        let conn = Connection::open_in_memory().unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        let cache = Self { conn };
        cache.init_schema().unwrap();
        cache
    }

    /// Open the writable cache with a caller-selected lock wait.
    ///
    /// Interactive callers use a short timeout so a cache lock cannot freeze
    /// the UI, while batch commands retain the normal five-second timeout.
    pub(crate) fn open_with_busy_timeout(busy_timeout: Duration) -> crate::error::Result<Self> {
        Self::open_writable_path(&Self::db_path(), busy_timeout)
    }

    /// Open the existing cache for reads without taking a write lock.
    ///
    /// This deliberately skips schema creation and the writable canary. The
    /// writable open performed by the refresh path owns those responsibilities.
    #[allow(dead_code)]
    pub(crate) fn open_read_only_with_busy_timeout(
        busy_timeout: Duration,
    ) -> crate::error::Result<Self> {
        Self::open_read_only_path(&Self::db_path(), busy_timeout)
    }

    /// Open an isolated in-memory SQLite cache with the full schema for unit tests.
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn open_in_memory() -> Self {
        let conn = Connection::open_in_memory().expect("in-memory sqlite");
        conn.busy_timeout(Duration::from_secs(5))
            .expect("busy timeout");
        let cache = Self { conn };
        cache.init_schema().expect("init schema");
        cache
    }

    pub(crate) fn open_writable_path(
        db_path: &Path,
        busy_timeout: Duration,
    ) -> crate::error::Result<Self> {
        let already_initialized = INITIALIZED_PATHS
            .get_or_init(|| Mutex::new(HashSet::new()))
            .lock()
            .is_ok_and(|set| set.contains(db_path))
            && db_path.exists();

        if !already_initialized {
            if let Some(parent) = db_path.parent() {
                paths::ensure_private_dir(parent)?;
            }
        }
        let conn = Connection::open(db_path)?;
        if !already_initialized {
            let _ = paths::set_private_file_permissions(db_path);
        }

        // Set busy timeout FIRST — before any other operation that could
        // encounter a lock held by another process (e.g. the watcher thread).
        conn.busy_timeout(busy_timeout)?;

        conn.pragma_update(None, "synchronous", "normal")?;
        conn.pragma_update(None, "cache_size", -10_000_i32)?;
        conn.pragma_update(None, "temp_store", "memory")?;
        conn.pragma_update(None, "mmap_size", 268_435_456_i64)?;

        let cache = Self { conn };
        if !already_initialized {
            cache.conn.pragma_update(None, "journal_mode", "wal")?;
            let mode: String = cache
                .conn
                .pragma_query_value(None, "journal_mode", |row| row.get(0))?;
            if mode != "wal" {
                eprintln!(
                    "[tokemon] Warning: requested WAL journal mode but got '{mode}'; \
                     writes may be slower"
                );
            }
            cache.init_schema()?;
        }

        // Verify writes actually work — a canary test (also enforces busy_timeout
        // behavior when another writer holds BEGIN IMMEDIATE).
        cache.verify_writable()?;

        if !already_initialized {
            let _ = paths::set_private_file_permissions(db_path);
            for suffix in ["-wal", "-shm"] {
                let sidecar = paths::sqlite_sidecar_path(db_path, suffix);
                if sidecar.exists() {
                    let _ = paths::set_private_file_permissions(&sidecar);
                }
            }
            if let Ok(mut set) = INITIALIZED_PATHS
                .get_or_init(|| Mutex::new(HashSet::new()))
                .lock()
            {
                set.insert(db_path.to_path_buf());
            }
        }

        Ok(cache)
    }

    /// Return SQLite's `PRAGMA data_version` counter (changes whenever another
    /// connection commits a write to this database).
    pub fn data_version(&self) -> crate::error::Result<i64> {
        let ver: i64 = self
            .conn
            .pragma_query_value(None, "data_version", |row| row.get(0))?;
        Ok(ver)
    }

    pub(crate) fn open_read_only_path(
        db_path: &Path,
        busy_timeout: Duration,
    ) -> crate::error::Result<Self> {
        let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(busy_timeout)?;
        Ok(Self { conn })
    }

    fn db_path() -> PathBuf {
        paths::cache_dir().join(DB_FILENAME)
    }

    #[must_use]
    pub fn cache_file_path() -> PathBuf {
        Self::db_path()
    }

    fn init_schema(&self) -> crate::error::Result<()> {
        // Create tables with individual statements so failures are isolated
        // and provide clear error messages.
        self.conn.execute(
            "CREATE TABLE IF NOT EXISTS usage_entries (
                id INTEGER PRIMARY KEY,
                provider TEXT NOT NULL,
                source_file TEXT NOT NULL,
                source_mtime INTEGER NOT NULL,
                timestamp TEXT NOT NULL,
                model TEXT,
                input_tokens INTEGER NOT NULL,
                output_tokens INTEGER NOT NULL,
                cache_read_tokens INTEGER NOT NULL,
                cache_creation_tokens INTEGER NOT NULL,
                cache_creation_1h_tokens INTEGER NOT NULL DEFAULT 0,
                thinking_tokens INTEGER NOT NULL,
                cost_usd REAL,
                message_id TEXT,
                request_id TEXT,
                session_id TEXT,
                dedup_key TEXT
            )",
            [],
        )?;

        self.conn.execute(
            "CREATE TABLE IF NOT EXISTS cache_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            )",
            [],
        )?;

        // Indexes — each individually so we get a clear error if one fails.
        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_timestamp ON usage_entries(timestamp)",
            [],
        )?;
        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_source_file ON usage_entries(source_file, source_mtime)",
            [],
        )?;
        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_provider_timestamp ON usage_entries(provider, timestamp)",
            [],
        )?;

        self.run_migrations()
    }

    fn run_migrations(&self) -> crate::error::Result<()> {
        // Migration: add cache_creation_1h_tokens column if missing
        let has_cache_creation_1h: bool = self
            .conn
            .prepare(
                "SELECT COUNT(*) FROM pragma_table_info('usage_entries') WHERE name='cache_creation_1h_tokens'",
            )?
            .query_row([], |row| row.get::<_, i64>(0))
            .unwrap_or(0)
            > 0;
        if !has_cache_creation_1h {
            self.conn.execute(
                "ALTER TABLE usage_entries ADD COLUMN cache_creation_1h_tokens INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }

        // Migration: add preserved column if missing
        let has_preserved: bool = self
            .conn
            .prepare(
                "SELECT COUNT(*) FROM pragma_table_info('usage_entries') WHERE name='preserved'",
            )?
            .query_row([], |row| row.get::<_, i64>(0))
            .unwrap_or(0)
            > 0;
        if !has_preserved {
            self.conn.execute(
                "ALTER TABLE usage_entries ADD COLUMN preserved INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }

        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_preserved_timestamp ON usage_entries(preserved, timestamp)",
            [],
        )?;

        self.conn.execute(
            "CREATE TABLE IF NOT EXISTS source_files (
                source_file TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                source_mtime INTEGER NOT NULL,
                preserved INTEGER NOT NULL DEFAULT 0
            )",
            [],
        )?;
        self.conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_source_files_provider ON source_files(provider)",
            [],
        )?;

        let backfilled: bool = self
            .conn
            .query_row(
                "SELECT value FROM cache_meta WHERE key = 'source_files_backfilled'",
                [],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .as_deref()
            == Some("1");
        if !backfilled {
            self.conn.execute(
                "INSERT OR IGNORE INTO source_files (source_file, provider, source_mtime, preserved)
                 SELECT source_file, MIN(provider), MAX(source_mtime), MIN(preserved)
                 FROM usage_entries
                 GROUP BY source_file",
                [],
            )?;
            self.conn.execute(
                "INSERT OR REPLACE INTO cache_meta (key, value) VALUES ('source_files_backfilled', '1')",
                [],
            )?;
        }

        Ok(())
    }

    /// Verify the database is actually writable by doing a round-trip
    /// write/read/delete to `cache_meta`.
    fn verify_writable(&self) -> crate::error::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO cache_meta (key, value) VALUES ('_write_test', '1')",
            [],
        )?;
        let val: String = self.conn.query_row(
            "SELECT value FROM cache_meta WHERE key = '_write_test'",
            [],
            |row| row.get(0),
        )?;
        if val != "1" {
            return Err(crate::error::TokemonError::Cache(format!(
                "cache write verification failed: read back '{val}'"
            )));
        }
        self.conn
            .execute("DELETE FROM cache_meta WHERE key = '_write_test'", [])?;
        Ok(())
    }

    /// Get all cached (file, mtime) pairs in one query for bulk staleness checking.
    pub fn cached_file_mtimes(
        &self,
    ) -> crate::error::Result<std::collections::HashMap<String, i64>> {
        let mut map = std::collections::HashMap::new();
        let mut stmt = self
            .conn
            .prepare("SELECT source_file, source_mtime FROM source_files")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (file, mtime) = row?;
            map.insert(file, mtime);
        }
        Ok(map)
    }

    const ENTRY_COLUMNS: &str = "provider, timestamp, model, input_tokens, output_tokens, \
        cache_read_tokens, cache_creation_tokens, cache_creation_1h_tokens, thinking_tokens, \
        cost_usd, message_id, request_id, session_id";

    /// Load ALL cached entries in one query.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn load_all_entries(&self) -> crate::error::Result<Vec<Record>> {
        Ok(self.load_all_entries_with_stats()?.0)
    }

    /// Load ALL cached entries and return `(entries, dedup_dropped)`.
    pub fn load_all_entries_with_stats(&self) -> crate::error::Result<(Vec<Record>, usize)> {
        let sql = format!(
            "SELECT {} FROM usage_entries ORDER BY timestamp",
            Self::ENTRY_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut entries = Vec::new();
        let mut skipped = 0u64;
        for row in stmt.query_map([], Self::row_to_entry)? {
            match row {
                Ok(record) => entries.push(record),
                Err(_) => skipped += 1,
            }
        }
        if skipped > 0 {
            eprintln!("[tokemon] Warning: skipped {skipped} cached entries with parse errors");
        }
        Ok(dedup::deduplicate_with_stats(entries))
    }

    /// Load cached entries with SQL-level filtering by date range and provider.
    pub fn load_entries_filtered(
        &self,
        since: Option<NaiveDate>,
        until: Option<NaiveDate>,
        providers: &[String],
    ) -> crate::error::Result<Vec<Record>> {
        Ok(self
            .load_entries_filtered_with_stats(since, until, providers)?
            .0)
    }

    /// Load cached entries with SQL-level filtering and return `(entries, dedup_dropped)`.
    pub fn load_entries_filtered_with_stats(
        &self,
        since: Option<NaiveDate>,
        until: Option<NaiveDate>,
        providers: &[String],
    ) -> crate::error::Result<(Vec<Record>, usize)> {
        let mut conditions: Vec<String> = Vec::new();
        let mut param_values: Vec<Value> = Vec::new();

        if let Some(s) = since {
            conditions.push("timestamp >= ?".to_string());
            param_values.push(Value::Text(s.to_string()));
        }

        if let Some(u) = until {
            if let Some(next) = u.succ_opt() {
                conditions.push("timestamp < ?".to_string());
                param_values.push(Value::Text(next.to_string()));
            }
        }

        if !providers.is_empty() {
            let placeholders: Vec<&str> = providers.iter().map(|_| "?").collect();
            conditions.push(format!("provider IN ({})", placeholders.join(",")));
            for p in providers {
                param_values.push(Value::Text(p.clone()));
            }
        }

        let where_clause = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        let sql = format!(
            "SELECT {} FROM usage_entries{} ORDER BY timestamp",
            Self::ENTRY_COLUMNS,
            where_clause
        );

        let mut stmt = self.conn.prepare(&sql)?;
        let mut entries = Vec::new();
        let mut skipped = 0u64;
        for row in stmt.query_map(rusqlite::params_from_iter(param_values), Self::row_to_entry)? {
            match row {
                Ok(record) => entries.push(record),
                Err(_) => skipped += 1,
            }
        }
        if skipped > 0 {
            eprintln!("[tokemon] Warning: skipped {skipped} cached entries with parse errors");
        }
        Ok(dedup::deduplicate_with_stats(entries))
    }

    /// Remove stale entries for a file and store new ones.
    ///
    /// Used directly by parsers to store single-file results.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn store_file_entries(
        &self,
        path: &Path,
        mtime_secs: i64,
        entries: &[Record],
    ) -> crate::error::Result<()> {
        let path_str = path.display().to_string();

        self.conn.execute(
            "DELETE FROM usage_entries WHERE source_file = ?1",
            params![path_str],
        )?;

        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO usage_entries (
                provider, source_file, source_mtime, timestamp, model,
                input_tokens, output_tokens, cache_read_tokens,
                cache_creation_tokens, cache_creation_1h_tokens, thinking_tokens,
                cost_usd, message_id, request_id, session_id, dedup_key
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        )?;

        for entry in entries {
            stmt.execute(params![
                &*entry.provider,
                path_str,
                mtime_secs,
                entry.timestamp.to_rfc3339(),
                entry.model,
                entry.input_tokens,
                entry.output_tokens,
                entry.cache_read_tokens,
                entry.cache_creation_tokens,
                entry.cache_creation_1h_tokens,
                entry.thinking_tokens,
                entry.cost_usd,
                entry.message_id,
                entry.request_id,
                entry.session_id,
                Some(entry.dedup_key()),
            ])?;
        }

        let provider = entries.first().map_or("", |e| &*e.provider);
        self.conn.execute(
            "INSERT OR REPLACE INTO source_files (source_file, provider, source_mtime, preserved)
             VALUES (?1, ?2, ?3, 0)",
            params![path_str, provider, mtime_secs],
        )?;

        Ok(())
    }

    /// Write entries for multiple files in a single transaction.
    ///
    /// Uses rusqlite's `Transaction` API which guarantees commit-or-rollback
    /// semantics. On success, also updates the discovery timestamp.
    ///
    /// Returns the total number of entries written.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn write_entries(
        &mut self,
        files: &[(&Path, i64, Vec<Record>)],
    ) -> crate::error::Result<usize> {
        let borrowed: Vec<(&str, &Path, i64, &[Record])> = files
            .iter()
            .map(|(path, mtime, entries)| {
                let provider = entries.first().map_or("", |e| &*e.provider);
                (provider, *path, *mtime, entries.as_slice())
            })
            .collect();
        self.write_file_entries_slices(&borrowed)
    }

    /// Write entries for multiple files with explicit provider names in one
    /// transaction, recording empty files in `source_files` so 0-record logs
    /// are not re-parsed on every run.
    pub fn write_file_entries(
        &mut self,
        files: &[(&str, &Path, i64, Vec<Record>)],
    ) -> crate::error::Result<usize> {
        let borrowed: Vec<(&str, &Path, i64, &[Record])> = files
            .iter()
            .map(|(provider, path, mtime, entries)| (*provider, *path, *mtime, entries.as_slice()))
            .collect();
        self.write_file_entries_slices(&borrowed)
    }

    fn write_file_entries_slices(
        &mut self,
        files: &[(&str, &Path, i64, &[Record])],
    ) -> crate::error::Result<usize> {
        if files.is_empty() {
            return Ok(0);
        }

        let tx = self.conn.transaction()?;
        let mut total = 0;

        {
            let mut del_stmt =
                tx.prepare_cached("DELETE FROM usage_entries WHERE source_file = ?1")?;
            let mut sf_stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO source_files (source_file, provider, source_mtime, preserved)
                 VALUES (?1, ?2, ?3, 0)",
            )?;
            let mut ins_stmt = tx.prepare_cached(
                "INSERT INTO usage_entries (
                    provider, source_file, source_mtime, timestamp, model,
                    input_tokens, output_tokens, cache_read_tokens,
                    cache_creation_tokens, cache_creation_1h_tokens, thinking_tokens,
                    cost_usd, message_id, request_id, session_id, dedup_key
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            )?;

            for &(provider, path, mtime, entries) in files {
                let path_str = path.display().to_string();
                del_stmt.execute(params![path_str])?;
                let effective_provider = if provider.is_empty() {
                    entries.first().map_or("", |e| &*e.provider)
                } else {
                    provider
                };
                sf_stmt.execute(params![path_str, effective_provider, mtime])?;

                for entry in entries {
                    ins_stmt.execute(params![
                        &*entry.provider,
                        path_str,
                        mtime,
                        entry.timestamp.to_rfc3339(),
                        entry.model,
                        entry.input_tokens,
                        entry.output_tokens,
                        entry.cache_read_tokens,
                        entry.cache_creation_tokens,
                        entry.cache_creation_1h_tokens,
                        entry.thinking_tokens,
                        entry.cost_usd,
                        entry.message_id,
                        entry.request_id,
                        entry.session_id,
                        Some(entry.dedup_key()),
                    ])?;
                    total += 1;
                }
            }
        }

        // Update discovery timestamp inside the same transaction
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        tx.execute(
            "INSERT OR REPLACE INTO cache_meta (key, value) VALUES ('last_discovery_at', ?1)",
            params![now.to_string()],
        )?;

        tx.commit()?;
        Ok(total)
    }

    /// Check whether file discovery should be skipped because
    /// the cache was populated recently (within `max_age_secs`).
    #[must_use]
    pub fn should_rediscover(&self, max_age_secs: u64) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let last: Option<u64> = self
            .conn
            .query_row(
                "SELECT value FROM cache_meta WHERE key = 'last_discovery_at'",
                [],
                |row| {
                    let v: String = row.get(0)?;
                    Ok(v.parse::<u64>().unwrap_or(0))
                },
            )
            .ok();

        match last {
            Some(ts) => now.saturating_sub(ts) > max_age_secs,
            None => true,
        }
    }

    /// Make sure cached records for `provider` were produced by `version` of
    /// its parser.
    ///
    /// A provider with no stored version is treated as version 1. When the
    /// stored version differs, the provider's cached files are flagged stale
    /// (their recorded mtime is reset so the next run re-parses them) and the
    /// discovery timestamp is cleared so that run is not short-circuited.
    /// Entries are kept, so history from files that no longer exist survives.
    ///
    /// Returns `true` if cached records were invalidated.
    pub fn sync_parser_version(&self, provider: &str, version: u32) -> crate::error::Result<bool> {
        let key = format!("parser_version:{provider}");
        let stored: u32 = self
            .conn
            .query_row(
                "SELECT value FROM cache_meta WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        if stored == version {
            return Ok(false);
        }

        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE usage_entries SET source_mtime = -1 WHERE provider = ?1",
            params![provider],
        )?;
        tx.execute(
            "UPDATE source_files SET source_mtime = -1 WHERE provider = ?1",
            params![provider],
        )?;
        tx.execute("DELETE FROM cache_meta WHERE key = 'last_discovery_at'", [])?;
        tx.execute(
            "INSERT OR REPLACE INTO cache_meta (key, value) VALUES (?1, ?2)",
            params![key, version.to_string()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Record the current time as the last discovery timestamp.
    pub fn set_last_discovery(&self) -> crate::error::Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.conn.execute(
            "INSERT OR REPLACE INTO cache_meta (key, value) VALUES ('last_discovery_at', ?1)",
            params![now.to_string()],
        )?;
        Ok(())
    }

    /// Mark entries as preserved when their source files no longer exist on disk.
    /// `discovered_files` is the set of currently-existing source file paths.
    pub fn mark_preserved(
        &self,
        discovered_files: &std::collections::HashSet<String>,
    ) -> crate::error::Result<()> {
        let mut cached_files = Vec::new();
        let mut skipped = 0u64;
        {
            let mut stmt = self
                .conn
                .prepare("SELECT source_file FROM source_files WHERE preserved = 0")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;

            for row in rows {
                match row {
                    Ok(file) => cached_files.push(file),
                    Err(_) => skipped += 1,
                }
            }
        }
        if skipped > 0 {
            eprintln!(
                "[tokemon] Warning: skipped {skipped} cached rows while checking preserved files"
            );
        }

        let missing: Vec<&String> = cached_files
            .iter()
            .filter(|file| !discovered_files.contains(*file))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }

        let tx = self.conn.unchecked_transaction()?;
        {
            let mut upd_entries = tx.prepare_cached(
                "UPDATE usage_entries SET preserved = 1 WHERE source_file = ?1 AND preserved = 0",
            )?;
            let mut upd_files =
                tx.prepare_cached("UPDATE source_files SET preserved = 1 WHERE source_file = ?1")?;
            for file in missing {
                upd_entries.execute(params![file])?;
                upd_files.execute(params![file])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Delete preserved entries with timestamps before the given date, plus any
    /// orphaned `source_files` rows that no longer back any cached entries.
    pub fn prune_before(&self, before: NaiveDate) -> crate::error::Result<usize> {
        let before_str = before.to_string();
        let tx = self.conn.unchecked_transaction()?;
        let deleted = tx.execute(
            "DELETE FROM usage_entries WHERE preserved = 1 AND timestamp < ?1",
            params![before_str],
        )?;
        tx.execute(
            "DELETE FROM source_files
             WHERE preserved = 1
               AND NOT EXISTS (
                   SELECT 1 FROM usage_entries ue WHERE ue.source_file = source_files.source_file
               )",
            [],
        )?;
        tx.commit()?;
        Ok(deleted)
    }

    /// Count preserved rows and how many still lack a frozen `cost_usd`.
    pub fn preserved_stats(&self) -> crate::error::Result<PreservedStats> {
        let (total, unfrozen): (i64, i64) = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN cost_usd IS NULL THEN 1 ELSE 0 END), 0)
             FROM usage_entries WHERE preserved = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(PreservedStats {
            preserved_entries: usize::try_from(total.max(0)).unwrap_or(0),
            unfrozen_preserved_entries: usize::try_from(unfrozen.max(0)).unwrap_or(0),
        })
    }

    /// Persist pricing for preserved entries (`preserved = 1`) whose `cost_usd` is `NULL`
    /// or `0.0` (updating `0.0` placeholders only when computed catalog cost is positive),
    /// insulating historical spend from future pricing catalog shifts or drift.
    pub fn freeze_preserved_costs(
        &self,
        pricing: &crate::cost::PricingEngine,
    ) -> crate::error::Result<usize> {
        let sql = format!(
            "SELECT {}, rowid FROM usage_entries WHERE preserved = 1 AND (cost_usd IS NULL OR cost_usd = 0.0)",
            Self::ENTRY_COLUMNS
        );
        let mut updates: Vec<(i64, f64)> = Vec::new();
        let mut model_cache: std::collections::HashMap<String, Option<&crate::cost::ModelPricing>> =
            std::collections::HashMap::new();
        {
            let mut stmt = self.conn.prepare(&sql)?;
            let mut rows = stmt.query([])?;
            let mut skipped = 0usize;
            while let Some(row) = rows.next()? {
                let Ok(rec) = Self::row_to_entry(row) else {
                    skipped += 1;
                    continue;
                };
                let Ok(rowid) = row.get::<_, i64>(13) else {
                    skipped += 1;
                    continue;
                };
                let Some(model) = rec.model.as_deref().filter(|m| !m.trim().is_empty()) else {
                    continue;
                };
                let model_pricing = *model_cache
                    .entry(model.to_owned())
                    .or_insert_with(|| pricing.resolve_model_pricing(model));
                if let Some(p) = model_pricing {
                    let cost = crate::cost::PricingEngine::compute_entry_cost(&rec, p);
                    if rec.cost_usd.is_none() || cost > 0.0 {
                        updates.push((rowid, cost));
                    }
                }
            }
            if skipped > 0 {
                eprintln!(
                    "[tokemon] Warning: skipped {skipped} corrupted rows while freezing preserved costs"
                );
            }
        }
        if updates.is_empty() {
            return Ok(0);
        }

        let tx = self.conn.unchecked_transaction()?;
        let mut frozen = 0usize;
        {
            let mut upd = tx.prepare_cached(
                "UPDATE usage_entries SET cost_usd = ?1
                 WHERE rowid = ?2 AND preserved = 1 AND (cost_usd IS NULL OR cost_usd = 0.0)",
            )?;
            for (rowid, cost) in updates {
                frozen = frozen.saturating_add(upd.execute(params![cost, rowid])?);
            }
        }
        tx.commit()?;
        Ok(frozen)
    }

    pub(crate) fn plan_import_entries_against<'a>(
        existing_by_hash: &mut std::collections::HashMap<u64, Vec<Record>>,
        records: &'a [Record],
    ) -> (Vec<&'a Record>, usize) {
        let mut to_insert: Vec<&'a Record> = Vec::new();
        let mut skipped_duplicates = 0usize;
        for rec in records {
            let hash = rec.dedup_hash();
            let already_present = existing_by_hash.get(&hash).is_some_and(|bucket| {
                bucket
                    .iter()
                    .any(|existing| existing.same_dedup_identity(rec))
            });
            if already_present {
                skipped_duplicates = skipped_duplicates.saturating_add(1);
                continue;
            }
            existing_by_hash.entry(hash).or_default().push(rec.clone());
            to_insert.push(rec);
        }
        (to_insert, skipped_duplicates)
    }

    fn plan_import_entries<'a>(
        &self,
        records: &'a [Record],
    ) -> crate::error::Result<(Vec<&'a Record>, usize)> {
        let mut existing_by_hash: std::collections::HashMap<u64, Vec<Record>> =
            std::collections::HashMap::new();
        {
            let sql = format!("SELECT {} FROM usage_entries", Self::ENTRY_COLUMNS);
            let mut stmt = self.conn.prepare(&sql)?;
            let mut rows = stmt.query([])?;
            let mut skipped = 0usize;
            while let Some(row) = rows.next()? {
                match Self::row_to_entry(row) {
                    Ok(rec) => {
                        existing_by_hash
                            .entry(rec.dedup_hash())
                            .or_default()
                            .push(rec);
                    }
                    Err(_) => {
                        skipped += 1;
                    }
                }
            }
            if skipped > 0 {
                eprintln!(
                    "[tokemon] Warning: skipped {skipped} corrupted cached rows during import planning"
                );
            }
        }

        Ok(Self::plan_import_entries_against(
            &mut existing_by_hash,
            records,
        ))
    }

    /// Preview how many records from `records` would be imported vs skipped as duplicates.
    pub fn preview_import_preserved(
        &self,
        records: &[Record],
    ) -> crate::error::Result<ImportResult> {
        let (to_insert, skipped_duplicates) = self.plan_import_entries(records)?;
        Ok(ImportResult {
            total: records.len(),
            imported: to_insert.len(),
            skipped_duplicates,
        })
    }

    /// Idempotently import archived usage entries into the cache as `preserved = 1`.
    pub fn import_preserved_entries(
        &self,
        source_tag: &str,
        records: &[Record],
    ) -> crate::error::Result<ImportResult> {
        let (to_insert, skipped_duplicates) = self.plan_import_entries(records)?;
        if to_insert.is_empty() {
            return Ok(ImportResult {
                total: records.len(),
                imported: 0,
                skipped_duplicates,
            });
        }

        let now_secs = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        )
        .unwrap_or(0);

        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO usage_entries (
                    provider, source_file, source_mtime, timestamp, model,
                    input_tokens, output_tokens, cache_read_tokens,
                    cache_creation_tokens, cache_creation_1h_tokens, thinking_tokens,
                    cost_usd, message_id, request_id, session_id, dedup_key, preserved
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 1)",
            )?;
            for entry in &to_insert {
                stmt.execute(params![
                    &*entry.provider,
                    source_tag,
                    now_secs,
                    entry.timestamp.to_rfc3339(),
                    entry.model,
                    entry.input_tokens,
                    entry.output_tokens,
                    entry.cache_read_tokens,
                    entry.cache_creation_tokens,
                    entry.cache_creation_1h_tokens,
                    entry.thinking_tokens,
                    entry.cost_usd,
                    entry.message_id,
                    entry.request_id,
                    entry.session_id,
                    Some(entry.dedup_key()),
                ])?;
            }

            let first_provider = to_insert.first().map_or("", |e| &*e.provider);
            let single_provider = to_insert
                .iter()
                .all(|e| e.provider.as_ref() == first_provider);
            let provider = if single_provider {
                first_provider
            } else {
                "archive"
            };
            tx.execute(
                "INSERT OR REPLACE INTO source_files (source_file, provider, source_mtime, preserved)
                 VALUES (?1, ?2, ?3, 1)",
                params![source_tag, provider, now_secs],
            )?;
        }
        tx.commit()?;

        Ok(ImportResult {
            total: records.len(),
            imported: to_insert.len(),
            skipped_duplicates,
        })
    }

    /// Single source of truth for mapping a SQLite row to a Record.
    /// Column order must match `ENTRY_COLUMNS`.
    fn row_to_entry(row: &Row) -> rusqlite::Result<Record> {
        let provider = static_provider(row.get_ref(0)?.as_str()?);
        let ts_str = row.get_ref(1)?.as_str()?;
        let timestamp = if let Some(ts) = parse_rfc3339_utc_fast(ts_str) {
            ts
        } else {
            DateTime::parse_from_rfc3339(ts_str)
                .map(|dt| dt.to_utc())
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        1,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?
        };

        Ok(Record {
            timestamp,
            provider,
            model: row.get(2)?,
            input_tokens: row.get::<_, i64>(3)?.max(0) as u64,
            output_tokens: row.get::<_, i64>(4)?.max(0) as u64,
            cache_read_tokens: row.get::<_, i64>(5)?.max(0) as u64,
            cache_creation_tokens: row.get::<_, i64>(6)?.max(0) as u64,
            cache_creation_1h_tokens: row.get::<_, i64>(7)?.max(0) as u64,
            thinking_tokens: row.get::<_, i64>(8)?.max(0) as u64,
            cost_usd: row.get(9)?,
            message_id: row.get(10)?,
            request_id: row.get(11)?,
            session_id: row.get(12)?,
        })
    }
}

#[must_use]
pub(crate) fn static_provider(raw: &str) -> Cow<'static, str> {
    match raw {
        "claude-code" => Cow::Borrowed("claude-code"),
        "codex" => Cow::Borrowed("codex"),
        "gemini" => Cow::Borrowed("gemini"),
        "antigravity" => Cow::Borrowed("antigravity"),
        "opencode" => Cow::Borrowed("opencode"),
        "amp" => Cow::Borrowed("amp"),
        "cline" => Cow::Borrowed("cline"),
        "roo-code" => Cow::Borrowed("roo-code"),
        "kilo-code" => Cow::Borrowed("kilo-code"),
        "copilot" => Cow::Borrowed("copilot"),
        "continue" => Cow::Borrowed("continue"),
        "pi-agent" => Cow::Borrowed("pi-agent"),
        "kimi" => Cow::Borrowed("kimi"),
        "droid" => Cow::Borrowed("droid"),
        "openclaw" => Cow::Borrowed("openclaw"),
        "qwen" => Cow::Borrowed("qwen"),
        "piebald" => Cow::Borrowed("piebald"),
        "cursor" => Cow::Borrowed("cursor"),
        "hermes" => Cow::Borrowed("hermes"),
        "muse-code" => Cow::Borrowed("muse-code"),
        other => Cow::Owned(other.to_string()),
    }
}

/// Fast-path parser for canonical `DateTime<Utc>::to_rfc3339()` strings
/// (`YYYY-MM-DDTHH:MM:SS[.frac](Z|+00:00)`), producing exact nanosecond parity
/// with `DateTime::parse_from_rfc3339` without general-format overhead.
#[must_use]
fn parse_rfc3339_utc_fast(s: &str) -> Option<DateTime<Utc>> {
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }

    let year = parse_digits_i32(&b[0..4])?;
    let month = parse_digits_u32(&b[5..7])?;
    let day = parse_digits_u32(&b[8..10])?;
    let hour = parse_digits_u32(&b[11..13])?;
    let minute = parse_digits_u32(&b[14..16])?;
    let second = parse_digits_u32(&b[17..19])?;

    let (nanos, rest_idx) = if b[19] == b'.' {
        let mut idx = 20;
        let mut ns = 0u32;
        let mut digits = 0u32;
        while idx < b.len() && b[idx].is_ascii_digit() {
            if digits >= 9 {
                return None;
            }
            ns = ns * 10 + u32::from(b[idx] - b'0');
            digits += 1;
            idx += 1;
        }
        if digits == 0 {
            return None;
        }
        while digits < 9 {
            ns *= 10;
            digits += 1;
        }
        (ns, idx)
    } else {
        (0, 19)
    };

    let suffix = &b[rest_idx..];
    if suffix != b"Z" && suffix != b"+00:00" {
        return None;
    }

    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    let time = chrono::NaiveTime::from_hms_nano_opt(hour, minute, second, nanos)?;
    Some(NaiveDateTime::new(date, time).and_utc())
}

fn parse_digits_i32(bytes: &[u8]) -> Option<i32> {
    let mut val = 0i32;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        val = val * 10 + i32::from(byte - b'0');
    }
    Some(val)
}

fn parse_digits_u32(bytes: &[u8]) -> Option<u32> {
    let mut val = 0u32;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        val = val * 10 + u32::from(byte - b'0');
    }
    Some(val)
}

/// Get file modification time as seconds since epoch.
pub fn file_mtime_secs(path: &Path) -> Option<i64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

/// Get file modification time, with SQLite WAL awareness.
///
/// For `.db` files, returns the maximum mtime across the main file
/// and its `-wal` and `-shm` siblings. This is necessary because
/// SQLite in WAL mode writes to the `-wal` file first; the main
/// `.db` file's mtime may not update until a checkpoint occurs.
pub fn file_mtime_secs_for_db(path: &Path) -> Option<i64> {
    let base = file_mtime_secs(path)?;

    let ext = path.extension().and_then(|e| e.to_str());
    let is_sqlite = ext.is_some_and(|e| {
        e.eq_ignore_ascii_case("db")
            || e.eq_ignore_ascii_case("vscdb")
            || e.eq_ignore_ascii_case("sqlite")
            || e.eq_ignore_ascii_case("sqlite3")
    });
    if !is_sqlite {
        return Some(base);
    }

    let wal_mtime = file_mtime_secs(&paths::sqlite_sidecar_path(path, "-wal")).unwrap_or(0);
    let shm_mtime = file_mtime_secs(&paths::sqlite_sidecar_path(path, "-shm")).unwrap_or(0);

    Some(base.max(wal_mtime).max(shm_mtime))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::time::Instant;

    /// Create an in-memory cache for testing.
    fn test_cache() -> Cache {
        Cache::open_in_memory_for_test()
    }

    #[test]
    fn parser_version_change_invalidates_only_that_provider() {
        let mut cache = test_cache();
        let a = Path::new("/tmp/a.jsonl");
        let b = Path::new("/tmp/b.jsonl");
        let entries = vec![
            (
                a,
                100,
                vec![make_record("alpha", "2026-03-01T10:00:00Z", None)],
            ),
            (
                b,
                200,
                vec![make_record("beta", "2026-03-01T11:00:00Z", None)],
            ),
        ];
        cache.write_entries(&entries).unwrap();
        assert!(!cache.should_rediscover(3600));

        // Unversioned providers are at version 1: nothing to do.
        assert!(!cache.sync_parser_version("alpha", 1).unwrap());
        assert_eq!(cache.cached_file_mtimes().unwrap()["/tmp/a.jsonl"], 100);

        // A newer parser flags that provider's files stale and forces discovery.
        assert!(cache.sync_parser_version("alpha", 2).unwrap());
        let mtimes = cache.cached_file_mtimes().unwrap();
        assert_eq!(mtimes["/tmp/a.jsonl"], -1);
        assert_eq!(mtimes["/tmp/b.jsonl"], 200);
        assert!(cache.should_rediscover(3600));
        // The entries themselves are kept.
        assert_eq!(cache.load_all_entries().unwrap().len(), 2);

        // Idempotent once recorded.
        assert!(!cache.sync_parser_version("alpha", 2).unwrap());
    }

    fn make_record(provider: &str, timestamp: &str, session_id: Option<&str>) -> Record {
        Record {
            timestamp: DateTime::parse_from_rfc3339(timestamp).unwrap().to_utc(),
            provider: Cow::Owned(provider.to_string()),
            model: Some("test-model".to_string()),
            input_tokens: 100,
            output_tokens: 50,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(0.01),
            message_id: None,
            request_id: None,
            session_id: session_id.map(String::from),
        }
    }

    #[test]
    fn migration_adds_cache_creation_1h_column_and_roundtrips() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE usage_entries (
                id INTEGER PRIMARY KEY,
                provider TEXT NOT NULL,
                source_file TEXT NOT NULL,
                source_mtime INTEGER NOT NULL,
                timestamp TEXT NOT NULL,
                model TEXT,
                input_tokens INTEGER NOT NULL,
                output_tokens INTEGER NOT NULL,
                cache_read_tokens INTEGER NOT NULL,
                cache_creation_tokens INTEGER NOT NULL,
                thinking_tokens INTEGER NOT NULL,
                cost_usd REAL,
                message_id TEXT,
                request_id TEXT,
                session_id TEXT,
                dedup_key TEXT
            );",
        )
        .unwrap();
        let cache = Cache { conn };
        cache.init_schema().unwrap();

        let mut rec = make_record("claude-code", "2026-03-01T10:00:00Z", Some("s1"));
        rec.cache_creation_tokens = 200;
        rec.cache_creation_1h_tokens = 800;
        cache
            .store_file_entries(Path::new("/tmp/claude.jsonl"), 1234, &[rec])
            .unwrap();

        let loaded = cache.load_all_entries().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].cache_creation_tokens, 200);
        assert_eq!(loaded[0].cache_creation_1h_tokens, 800);
    }

    #[test]
    fn test_store_and_load() {
        let cache = test_cache();
        let entries = vec![
            make_record("claude-code", "2026-02-20T10:00:00Z", Some("sess-1")),
            make_record("claude-code", "2026-02-21T10:00:00Z", Some("sess-1")),
        ];

        cache
            .store_file_entries(Path::new("/tmp/test.jsonl"), 1000, &entries)
            .unwrap();

        let loaded = cache.load_all_entries().unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].provider, "claude-code");
        assert_eq!(loaded[0].session_id.as_deref(), Some("sess-1"));
    }

    #[test]
    fn test_write_entries_transaction() {
        let mut cache = test_cache();
        let entries_a = vec![make_record("opencode", "2026-03-10T10:00:00Z", None)];
        let entries_b = vec![
            make_record("claude-code", "2026-03-10T11:00:00Z", Some("s1")),
            make_record("claude-code", "2026-03-10T12:00:00Z", Some("s1")),
        ];

        let files: Vec<(&Path, i64, Vec<Record>)> = vec![
            (Path::new("/data/opencode.db"), 5000, entries_a),
            (Path::new("/data/session.jsonl"), 6000, entries_b),
        ];

        let written = cache.write_entries(&files).unwrap();
        assert_eq!(written, 3);

        let loaded = cache.load_all_entries().unwrap();
        assert_eq!(loaded.len(), 3);

        // Verify discovery timestamp was set
        assert!(!cache.should_rediscover(60));
    }

    #[test]
    fn test_mark_preserved() {
        let cache = test_cache();

        // Store entries from two different files
        let entries_a = vec![make_record("claude-code", "2026-02-20T10:00:00Z", None)];
        let entries_b = vec![make_record("codex", "2026-02-21T10:00:00Z", None)];

        cache
            .store_file_entries(Path::new("/data/file_a.jsonl"), 1000, &entries_a)
            .unwrap();
        cache
            .store_file_entries(Path::new("/data/file_b.jsonl"), 2000, &entries_b)
            .unwrap();

        // Only file_a still exists on disk
        let discovered: HashSet<String> = ["/data/file_a.jsonl".to_string()].into_iter().collect();

        cache.mark_preserved(&discovered).unwrap();

        // file_b's entries should be preserved=1
        let preserved_count: i64 = cache
            .conn
            .query_row(
                "SELECT COUNT(*) FROM usage_entries WHERE preserved = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(preserved_count, 1);

        // file_a's entries should still be preserved=0
        let active_count: i64 = cache
            .conn
            .query_row(
                "SELECT COUNT(*) FROM usage_entries WHERE preserved = 0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(active_count, 1);

        // All entries still load (preserved entries are regular rows)
        let all = cache.load_all_entries().unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn test_mark_preserved_empty_discovered_marks_all() {
        let cache = test_cache();
        let entries = vec![make_record("claude-code", "2026-02-20T10:00:00Z", None)];
        cache
            .store_file_entries(Path::new("/data/file.jsonl"), 1000, &entries)
            .unwrap();

        // Empty discovered set should mark everything as preserved
        cache.mark_preserved(&HashSet::new()).unwrap();

        let preserved_count: i64 = cache
            .conn
            .query_row(
                "SELECT COUNT(*) FROM usage_entries WHERE preserved = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(preserved_count, 1);
    }

    #[test]
    fn test_prune_before() {
        let cache = test_cache();

        let entries = vec![
            make_record("claude-code", "2025-06-15T10:00:00Z", None),
            make_record("claude-code", "2026-02-20T10:00:00Z", None),
        ];
        cache
            .store_file_entries(Path::new("/data/old.jsonl"), 1000, &entries)
            .unwrap();

        // Mark all as preserved (simulating file deletion)
        // Empty discovered set would be a no-op due to guard, so mark manually
        cache
            .conn
            .execute("UPDATE usage_entries SET preserved = 1", [])
            .unwrap();

        // Prune entries before 2026-01-01
        let deleted = cache
            .prune_before(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap())
            .unwrap();
        assert_eq!(deleted, 1);

        // Only the 2026 entry should remain
        let remaining = cache.load_all_entries().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(
            remaining[0].timestamp.date_naive().to_string(),
            "2026-02-20"
        );
    }

    #[test]
    fn test_prune_ignores_non_preserved() {
        let cache = test_cache();

        let entries = vec![make_record("claude-code", "2025-06-15T10:00:00Z", None)];
        cache
            .store_file_entries(Path::new("/data/active.jsonl"), 1000, &entries)
            .unwrap();

        // preserved=0 (default), so prune should not delete it
        let deleted = cache
            .prune_before(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap())
            .unwrap();
        assert_eq!(deleted, 0);

        let remaining = cache.load_all_entries().unwrap();
        assert_eq!(remaining.len(), 1);
    }

    #[test]
    fn test_preserved_column_migration_idempotent() {
        // Calling init_schema twice should not error
        let cache = test_cache();
        cache.init_schema().unwrap();
        cache.init_schema().unwrap();
    }

    #[test]
    fn read_only_cache_remains_available_during_writer_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.db");
        let writer = Cache::open_writable_path(&path, Duration::from_secs(1)).unwrap();
        writer.conn.execute_batch("BEGIN IMMEDIATE").unwrap();

        let started = Instant::now();
        let reader = Cache::open_read_only_path(&path, Duration::from_millis(50)).unwrap();
        let records = reader.load_all_entries().unwrap();

        assert!(records.is_empty());
        assert!(started.elapsed() < Duration::from_secs(1));
        writer.conn.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn writable_cache_respects_short_busy_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.db");
        let writer = Cache::open_writable_path(&path, Duration::from_secs(1)).unwrap();
        writer.conn.execute_batch("BEGIN IMMEDIATE").unwrap();

        let started = Instant::now();
        let result = Cache::open_writable_path(&path, Duration::from_millis(50));

        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
        writer.conn.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn read_only_open_does_not_create_a_missing_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.db");

        assert!(Cache::open_read_only_path(&path, Duration::from_millis(50)).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn zero_record_files_are_recorded_in_source_files() {
        let mut cache = test_cache();
        let empty_path = Path::new("/tmp/empty-session.jsonl");
        let files = vec![("codex", empty_path, 4242, Vec::new())];
        assert_eq!(cache.write_file_entries(&files).unwrap(), 0);
        let mtimes = cache.cached_file_mtimes().unwrap();
        assert_eq!(mtimes.get("/tmp/empty-session.jsonl"), Some(&4242));

        // Bumping parser version marks empty file stale in source_files too.
        assert!(cache.sync_parser_version("codex", 2).unwrap());
        let mtimes_after = cache.cached_file_mtimes().unwrap();
        assert_eq!(mtimes_after.get("/tmp/empty-session.jsonl"), Some(&-1));
    }

    #[test]
    fn fast_rfc3339_matches_chrono_exact_nanoseconds() {
        let samples = [
            "2026-02-20T10:00:00Z",
            "2026-02-20T10:00:00+00:00",
            "2026-02-20T10:00:00.5Z",
            "2026-02-20T10:00:00.123456Z",
            "2026-02-20T10:00:00.123456789+00:00",
            "2024-02-29T23:59:59.000000001Z",
        ];
        for s in samples {
            let expected = DateTime::parse_from_rfc3339(s).unwrap().to_utc();
            assert_eq!(parse_rfc3339_utc_fast(s), Some(expected), "failed for {s}");
        }
        // Non-UTC offsets and invalid formats cleanly defer to fallback.
        assert!(parse_rfc3339_utc_fast("2026-02-20T12:00:00+02:00").is_none());
        assert!(parse_rfc3339_utc_fast("2026-02-20T10:00:00.Z").is_none());
    }

    #[test]
    fn data_version_tracks_external_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.db");
        let mut writer = Cache::open_writable_path(&path, Duration::from_secs(1)).unwrap();
        let reader = Cache::open_read_only_path(&path, Duration::from_secs(1)).unwrap();

        let v0 = reader.data_version().unwrap();
        let entries = vec![make_record("codex", "2026-02-20T10:00:00Z", None)];
        writer
            .write_file_entries(&[("codex", Path::new("/tmp/a.jsonl"), 100, entries)])
            .unwrap();
        let v1 = reader.data_version().unwrap();
        assert_ne!(v0, v1);
    }

    #[test]
    fn freeze_preserved_costs_prices_only_null_preserved_rows() {
        let mut cache = Cache::open_in_memory_for_test();
        let mut r_preserved_unpriced = make_record("claude-code", "2026-02-20T10:00:00Z", None);
        r_preserved_unpriced.model = Some("claude-sonnet-4-6".to_string());
        r_preserved_unpriced.cost_usd = None;
        let mut r_live_unpriced = make_record("claude-code", "2026-02-21T10:00:00Z", None);
        r_live_unpriced.model = Some("claude-sonnet-4-6".to_string());
        r_live_unpriced.cost_usd = None;
        cache
            .write_file_entries(&[
                (
                    "claude-code",
                    Path::new("/tmp/deleted.jsonl"),
                    100,
                    vec![r_preserved_unpriced],
                ),
                (
                    "claude-code",
                    Path::new("/tmp/active.jsonl"),
                    100,
                    vec![r_live_unpriced],
                ),
            ])
            .unwrap();

        let mut discovered = HashSet::new();
        discovered.insert("/tmp/active.jsonl".to_string());
        cache.mark_preserved(&discovered).unwrap();

        let before = cache.preserved_stats().unwrap();
        assert_eq!(
            before,
            PreservedStats {
                preserved_entries: 1,
                unfrozen_preserved_entries: 1
            }
        );

        let json = r#"{
            "claude-sonnet-4-6": {
                "input_cost_per_token": 0.000003,
                "output_cost_per_token": 0.000015
            }
        }"#;
        let engine = crate::cost::PricingEngine::parse_pricing_for_test(json).unwrap();
        let frozen = cache.freeze_preserved_costs(&engine).unwrap();
        assert_eq!(frozen, 1);

        let after = cache.preserved_stats().unwrap();
        assert_eq!(
            after,
            PreservedStats {
                preserved_entries: 1,
                unfrozen_preserved_entries: 0
            }
        );
        assert_eq!(cache.freeze_preserved_costs(&engine).unwrap(), 0);
    }

    #[test]
    fn import_preserved_entries_is_idempotent() {
        let cache = Cache::open_in_memory_for_test();
        let mut rec = make_record("codex", "2026-02-20T10:00:00Z", Some("m1"));
        rec.cost_usd = Some(0.05);
        let first = cache
            .import_preserved_entries("archive:test.json", std::slice::from_ref(&rec))
            .unwrap();
        assert_eq!(
            first,
            ImportResult {
                total: 1,
                imported: 1,
                skipped_duplicates: 0
            }
        );

        let second = cache
            .import_preserved_entries("archive:test.json", &[rec])
            .unwrap();
        assert_eq!(
            second,
            ImportResult {
                total: 1,
                imported: 0,
                skipped_duplicates: 1
            }
        );
        assert_eq!(
            cache.preserved_stats().unwrap(),
            PreservedStats {
                preserved_entries: 1,
                unfrozen_preserved_entries: 0
            }
        );
    }

    #[test]
    fn prune_before_cleans_orphaned_preserved_sources_and_freeze_updates_zero_cost() {
        let cache = Cache::open_in_memory_for_test();
        let mut old_rec = make_record("claude-code", "2026-01-10T10:00:00Z", Some("old-s"));
        old_rec.model = Some("claude-sonnet-4-6".to_string());
        old_rec.cost_usd = Some(0.0);

        let mut new_rec = make_record("claude-code", "2026-03-10T10:00:00Z", Some("new-s"));
        new_rec.model = Some("claude-sonnet-4-6".to_string());
        new_rec.cost_usd = Some(0.0);

        cache
            .import_preserved_entries("archive:old.json:111111111111", &[old_rec])
            .unwrap();
        cache
            .import_preserved_entries("archive:new.json:222222222222", &[new_rec])
            .unwrap();

        let pruned = cache
            .prune_before(NaiveDate::from_ymd_opt(2026, 2, 1).unwrap())
            .unwrap();
        assert_eq!(pruned, 1);

        let mtimes = cache.cached_file_mtimes().unwrap();
        assert!(!mtimes.contains_key("archive:old.json:111111111111"));
        assert!(mtimes.contains_key("archive:new.json:222222222222"));

        let json = r#"{
            "claude-sonnet-4-6": {
                "input_cost_per_token": 0.000003,
                "output_cost_per_token": 0.000015
            }
        }"#;
        let engine = crate::cost::PricingEngine::parse_pricing_for_test(json).unwrap();
        let frozen = cache.freeze_preserved_costs(&engine).unwrap();
        assert_eq!(frozen, 1);
        assert_eq!(
            cache.preserved_stats().unwrap(),
            PreservedStats {
                preserved_entries: 1,
                unfrozen_preserved_entries: 0
            }
        );
        assert_eq!(cache.freeze_preserved_costs(&engine).unwrap(), 0);
    }

    #[test]
    fn plan_import_entries_against_handles_empty_map_and_batch_duplicates() {
        let mut map = std::collections::HashMap::new();
        let r1 = make_record("codex", "2026-02-20T10:00:00Z", Some("s1"));
        let r1_dup = r1.clone();
        let r2 = make_record("codex", "2026-02-20T10:05:00Z", Some("s2"));
        let batch = vec![r1, r1_dup, r2];

        let (to_insert, skipped) = Cache::plan_import_entries_against(&mut map, &batch);
        assert_eq!(to_insert.len(), 2);
        assert_eq!(skipped, 1);

        let (to_insert_again, skipped_again) = Cache::plan_import_entries_against(&mut map, &batch);
        assert_eq!(to_insert_again.len(), 0);
        assert_eq!(skipped_again, 3);
    }
}
