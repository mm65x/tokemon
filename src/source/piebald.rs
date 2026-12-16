use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::sqlite;
use crate::error::Result;
use crate::paths;
use crate::types::Record;

const ENV_PIEBALD_DATA_DIR: &str = "PIEBALD_DATA_DIR";

const CANDIDATE_TABLES: &[&str] = &[
    "usage",
    "token_usage",
    "messages",
    "chat_messages",
    "assistant_messages",
    "generations",
];

pub struct PiebaldSource {
    override_path: Option<PathBuf>,
    db_path: PathBuf,
}

impl Default for PiebaldSource {
    fn default() -> Self {
        Self::new()
    }
}

impl PiebaldSource {
    #[must_use]
    pub fn new() -> Self {
        let env_raw = std::env::var(ENV_PIEBALD_DATA_DIR)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let default_db = default_db_path();
        match env_raw {
            Some(path) if is_sqlite_path(&path) => Self {
                override_path: Some(path.clone()),
                db_path: path,
            },
            Some(dir) => Self {
                override_path: None,
                db_path: dir.join("app.db"),
            },
            None => Self {
                override_path: None,
                db_path: default_db,
            },
        }
    }

    #[cfg(test)]
    #[must_use]
    fn with_db_path(db_path: PathBuf) -> Self {
        Self {
            override_path: None,
            db_path,
        }
    }
}

#[must_use]
fn default_db_path() -> PathBuf {
    if cfg!(target_os = "macos") || cfg!(target_os = "windows") {
        paths::app_support_dir().join("piebald/app.db")
    } else {
        paths::home_dir().join(".local/share/piebald/app.db")
    }
}

#[must_use]
fn is_sqlite_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        e.eq_ignore_ascii_case("db")
            || e.eq_ignore_ascii_case("sqlite")
            || e.eq_ignore_ascii_case("sqlite3")
    })
}

impl super::Source for PiebaldSource {
    fn name(&self) -> &'static str {
        "piebald"
    }

    fn parser_version(&self) -> u32 {
        2
    }

    fn display_name(&self) -> &'static str {
        "Piebald"
    }

    fn data_dir(&self) -> PathBuf {
        self.db_path
            .parent()
            .map_or_else(PathBuf::new, Path::to_path_buf)
    }

    fn env_overrides(&self) -> &'static [&'static str] {
        &[ENV_PIEBALD_DATA_DIR]
    }

    fn discover_files(&self) -> Vec<PathBuf> {
        if let Some(ref exact) = self.override_path {
            return if exact.is_file() {
                vec![exact.clone()]
            } else {
                Vec::new()
            };
        }

        let mut files = Vec::new();
        if self.db_path.is_file() {
            files.push(self.db_path.clone());
        }
        if let Some(parent) = self.db_path.parent() {
            files.extend(super::discover::collect_by_ext(parent, "db"));
            files.extend(super::discover::collect_by_ext(parent, "sqlite"));
            files.extend(super::discover::collect_by_ext(parent, "sqlite3"));
        }
        files.sort();
        files.dedup();
        files
    }

    fn parse_file(&self, path: &Path) -> Result<Vec<Record>> {
        let conn = sqlite::open_readonly(path)?;
        let mut records = Vec::new();
        let mut seen_keys: HashSet<(String, i64)> = HashSet::new();

        for table in CANDIDATE_TABLES {
            if !sqlite::table_exists(&conn, table) {
                continue;
            }
            match query_candidate_table(&conn, table) {
                Ok(rows) => {
                    for rec in rows {
                        if let Some(ref id) = rec.message_id {
                            if !seen_keys.insert((id.clone(), rec.timestamp.timestamp_millis())) {
                                continue;
                            }
                        }
                        records.push(rec);
                    }
                }
                Err(e) => {
                    eprintln!(
                        "[tokemon] Warning: failed to query Piebald table {table} in {}: {e}",
                        path.display()
                    );
                }
            }
        }

        Ok(records)
    }
}

fn query_candidate_table(conn: &rusqlite::Connection, table: &str) -> Result<Vec<Record>> {
    let cols = sqlite::table_columns(conn, table)?;
    let json_col = sqlite::pick_col(
        &cols,
        &[
            "data",
            "metadata",
            "usage",
            "usage_json",
            "payload",
            "extra",
        ],
        "NULL",
    );
    let has_token_cols = [
        "input_tokens",
        "prompt_tokens",
        "tokens_in",
        "output_tokens",
        "completion_tokens",
        "tokens_out",
    ]
    .iter()
    .any(|c| cols.contains(*c));
    if json_col == "NULL" && !has_token_cols {
        return Ok(Vec::new());
    }

    let has_rowid = conn
        .prepare(&format!("SELECT rowid FROM \"{table}\" LIMIT 0"))
        .is_ok();
    let sql = build_candidate_select_sql(&cols, table, json_col, has_rowid);
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], row_to_piebald_record)?;
    Ok(rows.filter_map(std::result::Result::ok).flatten().collect())
}

fn pick_usage_col_exprs(cols: &HashSet<String>) -> [&'static str; 7] {
    [
        sqlite::pick_col(cols, &["input_tokens", "prompt_tokens", "tokens_in"], "0"),
        sqlite::pick_col(
            cols,
            &["output_tokens", "completion_tokens", "tokens_out"],
            "0",
        ),
        sqlite::pick_col(
            cols,
            &[
                "cache_read_tokens",
                "cache_read_input_tokens",
                "cached_tokens",
                "cache_read",
            ],
            "0",
        ),
        sqlite::pick_col(
            cols,
            &[
                "cache_creation_tokens",
                "cache_creation_input_tokens",
                "cache_write_tokens",
                "cache_write",
            ],
            "0",
        ),
        sqlite::pick_col(cols, &["cache_creation_1h_tokens"], "0"),
        sqlite::pick_col(
            cols,
            &["thinking_tokens", "reasoning_tokens", "thoughts_tokens"],
            "0",
        ),
        sqlite::pick_col(
            cols,
            &[
                "cost_usd",
                "cost",
                "total_cost_usd",
                "total_cost",
                "price_usd",
            ],
            "NULL",
        ),
    ]
}

fn build_candidate_select_sql(
    cols: &HashSet<String>,
    table: &str,
    json_col: &str,
    has_rowid: bool,
) -> String {
    let ts_col = sqlite::pick_col(
        cols,
        &[
            "created_at",
            "timestamp",
            "time_created",
            "updated_at",
            "ts",
        ],
        "NULL",
    );
    let id_default = if has_rowid {
        "CAST(rowid AS TEXT)"
    } else {
        "NULL"
    };
    let id_col = sqlite::pick_col(cols, &["message_id", "msg_id", "id"], id_default);
    let req_col = sqlite::pick_col(cols, &["request_id", "req_id"], "NULL");
    let session_col = sqlite::pick_col(
        cols,
        &["session_id", "chat_id", "conversation_id", "thread_id"],
        "NULL",
    );
    let model_col = sqlite::pick_col(
        cols,
        &["model", "model_id", "model_name", "modelID"],
        "NULL",
    );
    let prov_col = sqlite::pick_col(
        cols,
        &["provider", "provider_id", "api_provider", "backend"],
        "NULL",
    );
    let [input_col, output_col, cache_read_col, cache_write_col, cache_write_1h_col, think_col, cost_col] =
        pick_usage_col_exprs(cols);

    let where_clause = if cols.contains("role") {
        "WHERE (role IS NULL OR lower(role) IN ('assistant', 'model'))"
    } else {
        ""
    };
    let order_clause = if ts_col == "NULL" {
        String::new()
    } else {
        format!("ORDER BY {ts_col}")
    };

    format!(
        "SELECT
            {id_col}, {req_col}, {session_col}, {ts_col},
            {model_col}, {prov_col},
            {input_col}, {output_col}, {cache_read_col}, {cache_write_col}, {cache_write_1h_col}, {think_col},
            {cost_col}, {json_col}
         FROM \"{table}\"
         {where_clause}
         {order_clause}"
    )
}

fn row_to_piebald_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<Record>> {
    let msg_id = sqlite::value_ref_to_string(row.get_ref(0)?);
    let request_id = sqlite::value_ref_to_string(row.get_ref(1)?);
    let session_id = sqlite::value_ref_to_string(row.get_ref(2)?);
    let ts_col = sqlite::value_ref_to_timestamp(row.get_ref(3)?);
    let model_col = sqlite::value_ref_to_string(row.get_ref(4)?);
    let prov_col = sqlite::value_ref_to_string(row.get_ref(5)?);

    let structured = sqlite::ExtractedUsage {
        input_tokens: sqlite::value_ref_to_u64(row.get_ref(6)?),
        output_tokens: sqlite::value_ref_to_u64(row.get_ref(7)?),
        cache_read_tokens: sqlite::value_ref_to_u64(row.get_ref(8)?),
        cache_creation_tokens: sqlite::value_ref_to_u64(row.get_ref(9)?),
        cache_creation_1h_tokens: sqlite::value_ref_to_u64(row.get_ref(10)?),
        thinking_tokens: sqlite::value_ref_to_u64(row.get_ref(11)?),
        cost_usd: sqlite::value_ref_to_f64(row.get_ref(12)?),
    };

    let json_val = sqlite::value_ref_to_string(row.get_ref(13)?)
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());

    let from_json = match json_val.as_ref() {
        Some(val) => sqlite::extract_usage_fields(val),
        None => sqlite::ExtractedUsage::default(),
    };

    let nonzero_or = |primary: u64, fallback: u64| if primary > 0 { primary } else { fallback };
    let usage = if structured.has_signal() {
        sqlite::ExtractedUsage {
            input_tokens: nonzero_or(structured.input_tokens, from_json.input_tokens),
            output_tokens: nonzero_or(structured.output_tokens, from_json.output_tokens),
            cache_read_tokens: nonzero_or(
                structured.cache_read_tokens,
                from_json.cache_read_tokens,
            ),
            cache_creation_tokens: nonzero_or(
                structured.cache_creation_tokens,
                from_json.cache_creation_tokens,
            ),
            cache_creation_1h_tokens: nonzero_or(
                structured.cache_creation_1h_tokens,
                from_json.cache_creation_1h_tokens,
            ),
            thinking_tokens: nonzero_or(structured.thinking_tokens, from_json.thinking_tokens),
            cost_usd: structured
                .cost_usd
                .filter(|&c| c > 0.0)
                .or_else(|| from_json.cost_usd.filter(|&c| c > 0.0))
                .or(structured.cost_usd)
                .or(from_json.cost_usd),
        }
    } else {
        from_json
    };

    if !usage.has_signal() {
        return Ok(None);
    }

    let Some(timestamp) = ts_col.or_else(|| {
        json_val.as_ref().and_then(|v| {
            ["created_at", "createdAt", "timestamp", "updated_at"]
                .iter()
                .find_map(|k| v.get(*k).and_then(sqlite::json_timestamp))
        })
    }) else {
        return Ok(None);
    };

    let raw_model = model_col.or_else(|| {
        json_val
            .as_ref()
            .and_then(|v| sqlite::json_str(v, &["model", "model_id", "modelId", "modelName"]))
    });
    let raw_provider = prov_col.or_else(|| {
        json_val
            .as_ref()
            .and_then(|v| sqlite::json_str(v, &["provider", "provider_id", "api_provider"]))
    });
    let model = raw_model.map(|m| apply_provider_prefix(&m, raw_provider.as_deref()));

    Ok(Some(Record {
        timestamp,
        provider: Cow::Borrowed("piebald"),
        model,
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_creation_tokens: usage.cache_creation_tokens,
        cache_creation_1h_tokens: usage.cache_creation_1h_tokens,
        thinking_tokens: usage.thinking_tokens,
        cost_usd: usage.cost_usd,
        message_id: msg_id,
        request_id,
        session_id,
    }))
}

#[must_use]
fn apply_provider_prefix(model: &str, provider: Option<&str>) -> String {
    let trimmed = model.trim();
    if trimmed.contains('/') || trimmed.starts_with("vertexai.") {
        return trimmed.to_string();
    }
    let prefix = match provider.map(str::to_ascii_lowercase).as_deref() {
        Some("vertex" | "google-vertex" | "google-vertex-anthropic" | "vertexai") => "vertexai.",
        Some("openai") => "openai/",
        Some("bedrock" | "aws-bedrock") => "bedrock/",
        Some("azure" | "azure-openai") => "azure/",
        _ => "",
    };
    if prefix.is_empty() {
        trimmed.to_string()
    } else {
        format!("{prefix}{trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    fn temp_db(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tokemon_piebald_test_{}_{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("app.db")
    }

    #[test]
    fn parses_structured_usage_and_dedups_across_tables() {
        let db_path = temp_db("structured");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE usage (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                created_at INTEGER,
                model TEXT,
                provider TEXT,
                input_tokens INTEGER,
                output_tokens INTEGER,
                cache_read_tokens INTEGER,
                cost_usd REAL
             );
             CREATE TABLE messages (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                role TEXT,
                created_at TEXT,
                model_id TEXT,
                input_tokens INTEGER,
                output_tokens INTEGER
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage VALUES ('m1', 's1', 1773136800, 'claude-sonnet-4', 'vertexai', 1000, 200, 300, 0.012)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages VALUES ('m1', 's1', 'assistant', '2026-03-10T10:00:00Z', 'claude-sonnet-4', 1000, 200)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages VALUES ('m2', 's1', 'user', '2026-03-10T10:01:00Z', 'gpt-4o', 50, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages VALUES ('m3', 's1', 'assistant', '2026-03-10T10:02:00Z', 'gpt-4o', 700, 150)",
            [],
        )
        .unwrap();
        drop(conn);

        let src = PiebaldSource::with_db_path(db_path.clone());
        let files = src.discover_files();
        assert_eq!(files, vec![db_path.clone()]);
        let records = src.parse_file(&db_path).unwrap();
        assert_eq!(records.len(), 2);

        let m1 = records
            .iter()
            .find(|r| r.message_id.as_deref() == Some("m1"))
            .unwrap();
        assert_eq!(m1.model.as_deref(), Some("vertexai.claude-sonnet-4"));
        assert_eq!(m1.cache_read_tokens, 300);
        assert_eq!(m1.cost_usd, Some(0.012));

        let m3 = records
            .iter()
            .find(|r| r.message_id.as_deref() == Some("m3"))
            .unwrap();
        assert_eq!(m3.model.as_deref(), Some("gpt-4o"));
        assert_eq!(m3.input_tokens, 700);

        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }

    #[test]
    fn parses_json_payload_column_and_skips_unknown_schema() {
        let db_path = temp_db("json_col");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE chat_messages (
                id TEXT PRIMARY KEY,
                chat_id TEXT,
                created_at TEXT,
                metadata TEXT
             );
             CREATE TABLE unrelated_settings (key TEXT, val TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO chat_messages VALUES ('cm1', 'chat-9', '2026-03-10T12:00:00Z', ?1)",
            [r#"{"model":"claude-opus-4-6","usage":{"input_tokens":500,"output_tokens":180,"thinking_tokens":40,"cost":0.025}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO chat_messages VALUES ('cm2', 'chat-9', '2026-03-10T12:01:00Z', 'not json')",
            [],
        )
        .unwrap();
        drop(conn);

        let src = PiebaldSource::with_db_path(db_path.clone());
        let records = src.parse_file(&db_path).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].session_id.as_deref(), Some("chat-9"));
        assert_eq!(records[0].thinking_tokens, 40);
        assert_eq!(records[0].cost_usd, Some(0.025));

        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }

    #[test]
    fn parses_without_rowid_table_and_model_role() {
        let db_path = temp_db("without_rowid");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                role TEXT,
                created_at TEXT,
                model TEXT,
                input_tokens INTEGER,
                output_tokens INTEGER
             ) WITHOUT ROWID;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages VALUES ('pm1', 'sess-wr', 'model', '2026-03-11T08:00:00Z', 'gemini-2.5-pro', 420, 90)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages VALUES ('pm2', 'sess-wr', 'system', '2026-03-11T08:01:00Z', 'gemini-2.5-pro', 100, 10)",
            [],
        )
        .unwrap();
        drop(conn);

        let src = PiebaldSource::with_db_path(db_path.clone());
        let records = src.parse_file(&db_path).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].message_id.as_deref(), Some("pm1"));
        assert_eq!(records[0].model.as_deref(), Some("gemini-2.5-pro"));
        assert_eq!(records[0].input_tokens, 420);

        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }
}
