use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{types::ValueRef, Connection};

use crate::error::Result;
use crate::paths;
use crate::timestamp;
use crate::types::Record;

const ENV_HERMES_HOME: &str = "HERMES_HOME";
const ENV_TOKEMON_HOME: &str = "TOKEMON_HOME";
const DB_FILENAME: &str = "state.db";

/// Reads usage records from Hermes Agent SQLite databases (`state.db`).
///
/// Discovers both `<HERMES_HOME>/state.db` and named profiles at
/// `<HERMES_HOME>/profiles/*/state.db`, defaulting `HERMES_HOME` to `~/.hermes`
/// (and `%LOCALAPPDATA%/hermes` on Windows).
pub struct HermesSource {
    root_dirs: Vec<PathBuf>,
}

impl Default for HermesSource {
    fn default() -> Self {
        Self::new()
    }
}

impl HermesSource {
    pub fn new() -> Self {
        let hermes_home = std::env::var(ENV_HERMES_HOME).ok();
        let tokemon_home = std::env::var(ENV_TOKEMON_HOME).ok();
        Self {
            root_dirs: resolve_root_dirs(hermes_home.as_deref(), tokemon_home.as_deref()),
        }
    }
}

#[must_use]
fn resolve_root_dirs(hermes_home: Option<&str>, tokemon_home: Option<&str>) -> Vec<PathBuf> {
    if let Some(dir) = hermes_home.map(str::trim).filter(|s| !s.is_empty()) {
        return vec![PathBuf::from(dir)];
    }

    let mut dirs = vec![paths::home_dir().join(".hermes")];
    if cfg!(target_os = "windows") && tokemon_home.is_none_or(|s| s.trim().is_empty()) {
        if let Some(base) = directories::BaseDirs::new() {
            let local = base.data_local_dir().join("hermes");
            if !dirs.contains(&local) {
                dirs.push(local);
            }
        }
    }
    let _ = tokemon_home;
    dirs
}

#[must_use]
fn billing_provider_prefix(provider: Option<&str>) -> &'static str {
    match provider.map(str::trim) {
        Some(p)
            if p.eq_ignore_ascii_case("google-vertex")
                || p.eq_ignore_ascii_case("vertex")
                || p.eq_ignore_ascii_case("vertexai") =>
        {
            "vertexai."
        }
        Some(p) if p.eq_ignore_ascii_case("openai") => "openai/",
        Some(p) if p.eq_ignore_ascii_case("anthropic") => "anthropic/",
        Some(p) if p.eq_ignore_ascii_case("bedrock") || p.eq_ignore_ascii_case("aws-bedrock") => {
            "bedrock/"
        }
        Some(p) if p.eq_ignore_ascii_case("azure") || p.eq_ignore_ascii_case("azure-openai") => {
            "azure/"
        }
        _ => "",
    }
}

#[must_use]
fn format_model(model: Option<&str>, billing_provider: Option<&str>) -> Option<String> {
    let model = model.map(str::trim).filter(|m| !m.is_empty())?;
    if model.contains('/')
        || model.starts_with("vertexai.")
        || model.starts_with("anthropic.")
        || model.starts_with("amazon.")
    {
        return Some(model.to_string());
    }
    let prefix = billing_provider_prefix(billing_provider);
    if prefix.is_empty() {
        Some(model.to_string())
    } else {
        Some(format!("{prefix}{model}"))
    }
}

#[must_use]
fn resolve_cost(actual: Option<f64>, estimated: Option<f64>) -> Option<f64> {
    actual
        .filter(|c| c.is_finite() && *c > 0.0)
        .or_else(|| estimated.filter(|c| c.is_finite() && *c > 0.0))
}

fn parse_sqlite_timestamp(value: ValueRef<'_>) -> Option<DateTime<Utc>> {
    match value {
        ValueRef::Real(f) => timestamp::parse_timestamp_f64(f),
        ValueRef::Integer(i) => timestamp::parse_timestamp_numeric(i),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .ok()
            .map(str::trim)
            .and_then(timestamp::parse_timestamp),
        ValueRef::Null | ValueRef::Blob(_) => None,
    }
}

fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>> {
    let sql = format!("PRAGMA table_info(\"{table}\")");
    let mut stmt = conn.prepare(&sql)?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(std::result::Result::ok)
        .collect();
    Ok(cols)
}

fn col_expr(cols: &HashSet<String>, alias: &str, name: &str, default_expr: &str) -> String {
    if cols.contains(name) {
        if alias.is_empty() {
            name.to_string()
        } else {
            format!("{alias}.{name}")
        }
    } else {
        default_expr.to_string()
    }
}

fn token_nonzero_clause(cols: &HashSet<String>, alias: &str) -> Option<String> {
    let terms: Vec<String> = [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "reasoning_tokens",
    ]
    .into_iter()
    .filter(|col| cols.contains(*col))
    .map(|col| {
        if alias.is_empty() {
            format!("COALESCE({col}, 0) > 0")
        } else {
            format!("COALESCE({alias}.{col}, 0) > 0")
        }
    })
    .collect();

    (!terms.is_empty()).then(|| format!("({})", terms.join(" OR ")))
}

struct UsageQueryRow {
    session_id: String,
    raw_model: Option<String>,
    raw_provider: Option<String>,
    raw_task: Option<String>,
    primary_ts: Option<DateTime<Utc>>,
    secondary_ts: Option<DateTime<Utc>>,
    sess_ended_ts: Option<DateTime<Utc>>,
    sess_started_ts: Option<DateTime<Utc>>,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    reasoning_tokens: i64,
    estimated_cost_usd: Option<f64>,
    actual_cost_usd: Option<f64>,
}

fn build_usage_query_sql(
    usage_cols: &HashSet<String>,
    session_cols: &HashSet<String>,
    nonzero: &str,
) -> String {
    let has_sessions = session_cols.contains("id");
    let join_clause = if has_sessions {
        "LEFT JOIN sessions s ON s.id = u.session_id"
    } else {
        ""
    };

    format!(
        "SELECT
            u.session_id,
            {},
            {},
            {},
            {},
            {},
            {},
            {},
            {},
            {},
            {},
            {},
            {},
            {},
            {}
         FROM session_model_usage u
         {join_clause}
         WHERE {nonzero}",
        col_expr(usage_cols, "u", "model", "NULL"),
        col_expr(usage_cols, "u", "billing_provider", "NULL"),
        col_expr(usage_cols, "u", "task", "NULL"),
        col_expr(usage_cols, "u", "last_seen", "NULL"),
        col_expr(usage_cols, "u", "first_seen", "NULL"),
        if has_sessions {
            col_expr(session_cols, "s", "ended_at", "NULL")
        } else {
            "NULL".to_string()
        },
        if has_sessions {
            col_expr(session_cols, "s", "started_at", "NULL")
        } else {
            "NULL".to_string()
        },
        col_expr(usage_cols, "u", "input_tokens", "0"),
        col_expr(usage_cols, "u", "output_tokens", "0"),
        col_expr(usage_cols, "u", "cache_read_tokens", "0"),
        col_expr(usage_cols, "u", "cache_write_tokens", "0"),
        col_expr(usage_cols, "u", "reasoning_tokens", "0"),
        col_expr(usage_cols, "u", "estimated_cost_usd", "NULL"),
        col_expr(usage_cols, "u", "actual_cost_usd", "NULL"),
    )
}

fn query_session_model_usage(
    conn: &Connection,
    usage_cols: &HashSet<String>,
    session_cols: &HashSet<String>,
) -> Result<(Vec<Record>, HashSet<String>)> {
    let mut records = Vec::new();
    let mut covered_sessions = HashSet::new();

    if !usage_cols.contains("session_id") {
        return Ok((records, covered_sessions));
    }
    let Some(nonzero) = token_nonzero_clause(usage_cols, "u") else {
        return Ok((records, covered_sessions));
    };

    let sql = build_usage_query_sql(usage_cols, session_cols, &nonzero);
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| {
        Ok(UsageQueryRow {
            session_id: row.get(0)?,
            raw_model: row.get(1)?,
            raw_provider: row.get(2)?,
            raw_task: row.get(3)?,
            primary_ts: parse_sqlite_timestamp(row.get_ref(4)?),
            secondary_ts: parse_sqlite_timestamp(row.get_ref(5)?),
            sess_ended_ts: parse_sqlite_timestamp(row.get_ref(6)?),
            sess_started_ts: parse_sqlite_timestamp(row.get_ref(7)?),
            input_tokens: row.get::<_, Option<i64>>(8)?.unwrap_or(0),
            output_tokens: row.get::<_, Option<i64>>(9)?.unwrap_or(0),
            cache_read_tokens: row.get::<_, Option<i64>>(10)?.unwrap_or(0),
            cache_write_tokens: row.get::<_, Option<i64>>(11)?.unwrap_or(0),
            reasoning_tokens: row.get::<_, Option<i64>>(12)?.unwrap_or(0),
            estimated_cost_usd: row.get(13)?,
            actual_cost_usd: row.get(14)?,
        })
    })?;

    for row in rows.filter_map(std::result::Result::ok) {
        let Some(timestamp) = row
            .primary_ts
            .or(row.secondary_ts)
            .or(row.sess_ended_ts)
            .or(row.sess_started_ts)
        else {
            continue;
        };

        let raw_model = row.raw_model.as_deref().unwrap_or("");
        let raw_provider = row.raw_provider.as_deref().unwrap_or("");
        let raw_task = row.raw_task.as_deref().unwrap_or("");
        let message_id = format!("{}:{raw_model}:{raw_provider}:{raw_task}", row.session_id);
        let model = format_model(row.raw_model.as_deref(), row.raw_provider.as_deref());

        covered_sessions.insert(row.session_id.clone());
        records.push(Record {
            timestamp,
            provider: Cow::Borrowed("hermes"),
            model,
            input_tokens: row.input_tokens.max(0) as u64,
            output_tokens: row.output_tokens.max(0) as u64,
            cache_read_tokens: row.cache_read_tokens.max(0) as u64,
            cache_creation_tokens: row.cache_write_tokens.max(0) as u64,
            cache_creation_1h_tokens: 0,
            thinking_tokens: row.reasoning_tokens.max(0) as u64,
            cost_usd: resolve_cost(row.actual_cost_usd, row.estimated_cost_usd),
            message_id: Some(message_id),
            request_id: None,
            session_id: Some(row.session_id),
        });
    }

    Ok((records, covered_sessions))
}

fn query_sessions(
    conn: &Connection,
    session_cols: &HashSet<String>,
    covered_sessions: &HashSet<String>,
) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    if !session_cols.contains("id") {
        return Ok(records);
    }
    let Some(nonzero) = token_nonzero_clause(session_cols, "") else {
        return Ok(records);
    };

    let sql = format!(
        "SELECT
            id,
            {},
            {},
            {},
            {},
            {},
            {},
            {},
            {},
            {},
            {},
            {}
         FROM sessions
         WHERE {nonzero}",
        col_expr(session_cols, "", "model", "NULL"),
        col_expr(session_cols, "", "billing_provider", "NULL"),
        col_expr(session_cols, "", "ended_at", "NULL"),
        col_expr(session_cols, "", "started_at", "NULL"),
        col_expr(session_cols, "", "input_tokens", "0"),
        col_expr(session_cols, "", "output_tokens", "0"),
        col_expr(session_cols, "", "cache_read_tokens", "0"),
        col_expr(session_cols, "", "cache_write_tokens", "0"),
        col_expr(session_cols, "", "reasoning_tokens", "0"),
        col_expr(session_cols, "", "estimated_cost_usd", "NULL"),
        col_expr(session_cols, "", "actual_cost_usd", "NULL"),
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| {
        Ok(UsageQueryRow {
            session_id: row.get(0)?,
            raw_model: row.get(1)?,
            raw_provider: row.get(2)?,
            raw_task: None,
            primary_ts: parse_sqlite_timestamp(row.get_ref(3)?),
            secondary_ts: parse_sqlite_timestamp(row.get_ref(4)?),
            sess_ended_ts: None,
            sess_started_ts: None,
            input_tokens: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
            output_tokens: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
            cache_read_tokens: row.get::<_, Option<i64>>(7)?.unwrap_or(0),
            cache_write_tokens: row.get::<_, Option<i64>>(8)?.unwrap_or(0),
            reasoning_tokens: row.get::<_, Option<i64>>(9)?.unwrap_or(0),
            estimated_cost_usd: row.get(10)?,
            actual_cost_usd: row.get(11)?,
        })
    })?;

    for row in rows.filter_map(std::result::Result::ok) {
        if covered_sessions.contains(&row.session_id) {
            continue;
        }
        let Some(timestamp) = row.primary_ts.or(row.secondary_ts) else {
            continue;
        };

        let model = format_model(row.raw_model.as_deref(), row.raw_provider.as_deref());
        records.push(Record {
            timestamp,
            provider: Cow::Borrowed("hermes"),
            model,
            input_tokens: row.input_tokens.max(0) as u64,
            output_tokens: row.output_tokens.max(0) as u64,
            cache_read_tokens: row.cache_read_tokens.max(0) as u64,
            cache_creation_tokens: row.cache_write_tokens.max(0) as u64,
            cache_creation_1h_tokens: 0,
            thinking_tokens: row.reasoning_tokens.max(0) as u64,
            cost_usd: resolve_cost(row.actual_cost_usd, row.estimated_cost_usd),
            message_id: Some(row.session_id.clone()),
            request_id: None,
            session_id: Some(row.session_id),
        });
    }

    Ok(records)
}

impl super::Source for HermesSource {
    fn name(&self) -> &'static str {
        "hermes"
    }

    fn display_name(&self) -> &'static str {
        "Hermes Agent"
    }

    fn data_dir(&self) -> PathBuf {
        self.root_dirs.first().cloned().unwrap_or_default()
    }

    fn watch_dirs(&self) -> Vec<PathBuf> {
        self.root_dirs.clone()
    }

    fn env_overrides(&self) -> &'static [&'static str] {
        &[ENV_HERMES_HOME]
    }

    fn discover_files(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for root in &self.root_dirs {
            let main_db = root.join(DB_FILENAME);
            if main_db.is_file() {
                files.push(main_db);
            }

            let profiles_dir = root.join("profiles");
            let Ok(entries) = fs::read_dir(profiles_dir) else {
                continue;
            };
            for entry in entries.filter_map(std::result::Result::ok) {
                if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                    continue;
                }
                let profile_db = entry.path().join(DB_FILENAME);
                if profile_db.is_file() {
                    files.push(profile_db);
                }
            }
        }
        files.sort();
        files.dedup();
        files
    }

    fn parse_file(&self, path: &Path) -> Result<Vec<Record>> {
        let conn = super::antigravity::open_sqlite_read_only(path, Duration::from_secs(5))?;
        let usage_cols = table_columns(&conn, "session_model_usage")?;
        let session_cols = table_columns(&conn, "sessions")?;

        let (mut records, covered_sessions) = if usage_cols.is_empty() {
            (Vec::new(), HashSet::new())
        } else {
            query_session_model_usage(&conn, &usage_cols, &session_cols)?
        };

        if !session_cols.is_empty() {
            records.extend(query_sessions(&conn, &session_cols, &covered_sessions)?);
        }

        Ok(records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    #[test]
    fn parses_sessions_schema_v6_and_live_wal_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                model TEXT,
                started_at REAL NOT NULL,
                ended_at REAL,
                input_tokens INTEGER DEFAULT 0,
                output_tokens INTEGER DEFAULT 0,
                cache_read_tokens INTEGER DEFAULT 0,
                cache_write_tokens INTEGER DEFAULT 0,
                reasoning_tokens INTEGER DEFAULT 0,
                billing_provider TEXT,
                estimated_cost_usd REAL,
                actual_cost_usd REAL
            );
            INSERT INTO sessions VALUES (
                'sess-free', 'cli', 'nvidia/nemotron-3-nano-30b-a3b:free',
                1774803402.02799, NULL, 12577, 295, 0, 0, 0, 'openrouter', 0.0, NULL
            );
            INSERT INTO sessions VALUES (
                'sess-empty', 'cli', 'minimax-m2.5-free',
                1774802760.36154, NULL, 0, 0, 0, 0, 0, NULL, NULL, NULL
            );",
        )
        .unwrap();

        // Add an uncheckpointed WAL write.
        conn.pragma_update(None, "journal_mode", "wal").unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES (
                'sess-paid', 'cli', 'claude-opus-4-6',
                1774804000.0, 1774804120.5, 500, 120, 4000, 200, 80, 'google-vertex', 0.04, 0.055
            )",
            [],
        )
        .unwrap();

        let src = HermesSource {
            root_dirs: vec![dir.path().to_path_buf()],
        };
        let files = src.discover_files();
        assert_eq!(files, vec![db_path]);

        let mut records = src.parse_file(&files[0]).unwrap();
        records.sort_by(|a, b| a.session_id.cmp(&b.session_id));

        assert_eq!(records.len(), 2);
        assert_eq!(records[0].session_id.as_deref(), Some("sess-free"));
        assert_eq!(
            records[0].model.as_deref(),
            Some("nvidia/nemotron-3-nano-30b-a3b:free")
        );
        assert_eq!(records[0].input_tokens, 12577);
        assert_eq!(records[0].output_tokens, 295);
        assert_eq!(records[0].cost_usd, None);

        assert_eq!(records[1].session_id.as_deref(), Some("sess-paid"));
        assert_eq!(
            records[1].model.as_deref(),
            Some("vertexai.claude-opus-4-6")
        );
        assert_eq!(records[1].cache_read_tokens, 4000);
        assert_eq!(records[1].cache_creation_tokens, 200);
        assert_eq!(records[1].thinking_tokens, 80);
        assert_eq!(records[1].cost_usd, Some(0.055));
        assert_eq!(records[1].timestamp.timestamp(), 1_774_804_120);
    }

    #[test]
    fn prefers_session_model_usage_without_double_counting_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                model TEXT,
                started_at REAL NOT NULL,
                ended_at REAL,
                input_tokens INTEGER DEFAULT 0,
                output_tokens INTEGER DEFAULT 0
            );
            CREATE TABLE session_model_usage (
                session_id TEXT,
                model TEXT,
                billing_provider TEXT,
                billing_base_url TEXT,
                billing_mode TEXT,
                task TEXT,
                api_call_count INTEGER,
                input_tokens INTEGER,
                output_tokens INTEGER,
                cache_read_tokens INTEGER,
                cache_write_tokens INTEGER,
                reasoning_tokens INTEGER,
                estimated_cost_usd REAL,
                actual_cost_usd REAL,
                first_seen REAL,
                last_seen REAL
            );
            INSERT INTO sessions VALUES ('s-multi', 'cli', 'gpt-4o', 1774800000.0, 1774800100.0, 1000, 300);
            INSERT INTO sessions VALUES ('s-legacy', 'cli', 'gpt-4o-mini', 1774800200.0, NULL, 250, 50);
            INSERT INTO session_model_usage VALUES (
                's-multi', 'gpt-4o', 'openai', NULL, NULL, 'main', 2,
                600, 200, 100, 0, 0, 0.012, NULL, 1774800000.0, 1774800050.0
            );
            INSERT INTO session_model_usage VALUES (
                's-multi', 'claude-sonnet-4-6', 'anthropic', NULL, NULL, 'subagent', 1,
                400, 100, 0, 50, 25, NULL, NULL, 1774800060.0, 1774800090.0
            );",
        )
        .unwrap();
        drop(conn);

        let src = HermesSource {
            root_dirs: vec![dir.path().to_path_buf()],
        };
        let mut records = src.parse_file(&db_path).unwrap();
        records.sort_by(|a, b| a.message_id.cmp(&b.message_id));

        assert_eq!(records.len(), 3);
        let total_input: u64 = records.iter().map(|r| r.input_tokens).sum();
        assert_eq!(total_input, 600 + 400 + 250);
        assert!(records
            .iter()
            .any(|r| r.model.as_deref() == Some("anthropic/claude-sonnet-4-6")));
        assert!(records
            .iter()
            .any(|r| r.model.as_deref() == Some("openai/gpt-4o") && r.cost_usd == Some(0.012)));
        assert!(records
            .iter()
            .any(|r| r.session_id.as_deref() == Some("s-legacy")
                && r.model.as_deref() == Some("gpt-4o-mini")));
    }

    #[test]
    fn discovers_main_and_profile_databases_and_respects_hermes_home() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("profiles/work")).unwrap();
        fs::create_dir_all(root.join("profiles/empty")).unwrap();
        fs::write(root.join("state.db"), "").unwrap();
        fs::write(root.join("profiles/work/state.db"), "").unwrap();

        let src = HermesSource {
            root_dirs: resolve_root_dirs(Some(&root.display().to_string()), Some("/tmp/sandbox")),
        };
        assert_eq!(
            src.discover_files(),
            vec![root.join("profiles/work/state.db"), root.join("state.db"),]
        );
    }

    #[test]
    fn handles_legacy_minimal_sessions_table() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                model TEXT,
                started_at INTEGER NOT NULL,
                input_tokens INTEGER,
                output_tokens INTEGER
            );
            INSERT INTO sessions VALUES ('old-1', 'claude-sonnet-4', 1770000000, 120, 30);",
        )
        .unwrap();
        drop(conn);

        let src = HermesSource {
            root_dirs: vec![dir.path().to_path_buf()],
        };
        let records = src.parse_file(&db_path).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].total_tokens(), 150);
        assert_eq!(records[0].model.as_deref(), Some("claude-sonnet-4"));
    }
}
