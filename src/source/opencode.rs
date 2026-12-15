use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::paths;
use crate::timestamp;
use crate::types::Record;

const ENV_OPENCODE_DATA_DIR: &str = "OPENCODE_DATA_DIR";

pub struct OpenCodeSource {
    data_dir: PathBuf,
}

impl Default for OpenCodeSource {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenCodeSource {
    pub fn new() -> Self {
        let env_dir = std::env::var(ENV_OPENCODE_DATA_DIR).ok();
        Self {
            data_dir: resolve_data_dir(env_dir.as_deref(), &paths::home_dir()),
        }
    }
}

#[must_use]
fn resolve_data_dir(opencode_data_dir: Option<&str>, home: &Path) -> PathBuf {
    opencode_data_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| home.join(".local/share/opencode"), PathBuf::from)
}

/// Map an OpenCode `providerID` to a model-name prefix that
/// `display::infer_api_provider` already understands.
#[must_use]
fn provider_prefix(provider_id: &str) -> &str {
    match provider_id {
        "google-vertex" | "google-vertex-anthropic" => "vertexai.",
        "openai" => "openai/",
        "bedrock" | "aws-bedrock" => "bedrock/",
        "azure" | "azure-openai" => "azure/",
        _ => "", // anthropic, opencode, etc. — model name alone is sufficient
    }
}

fn table_exists(conn: &rusqlite::Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

fn table_columns(conn: &rusqlite::Connection, table: &str) -> Result<HashSet<String>> {
    let sql = format!("PRAGMA table_info(\"{table}\")");
    let mut stmt = conn.prepare(&sql)?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(std::result::Result::ok)
        .collect();
    Ok(cols)
}

#[allow(clippy::type_complexity)]
fn query_json_message_table(
    conn: &rusqlite::Connection,
    table: &str,
    ts_col: &str,
) -> Result<Vec<Record>> {
    let sql = format!(
        "SELECT
            m.id, m.session_id, m.{ts_col},
            json_extract(m.data, '$.modelID'),
            json_extract(m.data, '$.providerID'),
            json_extract(m.data, '$.cost'),
            json_extract(m.data, '$.tokens.input'),
            json_extract(m.data, '$.tokens.output'),
            json_extract(m.data, '$.tokens.reasoning'),
            json_extract(m.data, '$.tokens.cache.read'),
            json_extract(m.data, '$.tokens.cache.write')
         FROM \"{table}\" m
         WHERE json_extract(m.data, '$.role') = 'assistant'
           AND (json_extract(m.data, '$.tokens.input') > 0
                OR json_extract(m.data, '$.tokens.output') > 0
                OR json_extract(m.data, '$.tokens.reasoning') > 0
                OR json_extract(m.data, '$.tokens.cache.read') > 0
                OR json_extract(m.data, '$.tokens.cache.write') > 0)
         ORDER BY m.{ts_col}"
    );
    let mut stmt = conn.prepare(&sql)?;
    Ok(collect_opencode_rows(&mut stmt))
}

fn pick_col<'a>(cols: &HashSet<String>, candidates: &[&'a str], default_expr: &'a str) -> &'a str {
    candidates
        .iter()
        .copied()
        .find(|c| cols.contains(*c))
        .unwrap_or(default_expr)
}

fn query_structured_session_message_table(
    conn: &rusqlite::Connection,
    cols: &HashSet<String>,
) -> Result<Vec<Record>> {
    if !cols.contains("id") || !cols.contains("session_id") {
        return Ok(Vec::new());
    }
    let ts_col = pick_col(cols, &["time_created", "created_at", "timestamp"], "0");
    let model_col = pick_col(cols, &["model_id", "model", "modelID"], "NULL");
    let prov_col = pick_col(cols, &["provider_id", "provider", "providerID"], "NULL");
    let cost_col = pick_col(cols, &["cost", "cost_usd"], "NULL");
    let in_col = pick_col(cols, &["input_tokens", "tokens_input"], "0");
    let out_col = pick_col(cols, &["output_tokens", "tokens_output"], "0");
    let reas_col = pick_col(
        cols,
        &["reasoning_tokens", "thinking_tokens", "tokens_reasoning"],
        "0",
    );
    let cache_read_col = pick_col(cols, &["cache_read_tokens", "tokens_cache_read"], "0");
    let cache_write_col = pick_col(
        cols,
        &[
            "cache_write_tokens",
            "cache_creation_tokens",
            "tokens_cache_write",
        ],
        "0",
    );
    let role_filter = if cols.contains("role") {
        "role = 'assistant' AND "
    } else {
        ""
    };

    let sql = format!(
        "SELECT
            id, session_id, {ts_col},
            {model_col}, {prov_col}, {cost_col},
            {in_col}, {out_col}, {reas_col}, {cache_read_col}, {cache_write_col}
         FROM session_message
         WHERE {role_filter}({in_col} > 0 OR {out_col} > 0 OR {reas_col} > 0 OR {cache_read_col} > 0 OR {cache_write_col} > 0)
         ORDER BY {ts_col}"
    );
    let mut stmt = conn.prepare(&sql)?;
    Ok(collect_opencode_rows(&mut stmt))
}

fn collect_opencode_rows(stmt: &mut rusqlite::Statement<'_>) -> Vec<Record> {
    stmt.query_map([], |row| {
        let msg_id: String = row.get(0)?;
        let session_id: String = row.get(1)?;
        let time_created: i64 = row.get(2)?;
        let model_id: Option<String> = row.get(3)?;
        let provider_id: Option<String> = row.get(4)?;
        let cost: Option<f64> = row.get(5)?;
        let input_tokens: i64 = row.get::<_, Option<i64>>(6)?.unwrap_or(0);
        let output_tokens: i64 = row.get::<_, Option<i64>>(7)?.unwrap_or(0);
        let reasoning_tokens: i64 = row.get::<_, Option<i64>>(8)?.unwrap_or(0);
        let cache_read: i64 = row.get::<_, Option<i64>>(9)?.unwrap_or(0);
        let cache_write: i64 = row.get::<_, Option<i64>>(10)?.unwrap_or(0);
        Ok((
            msg_id,
            session_id,
            time_created,
            model_id,
            provider_id,
            cost,
            input_tokens,
            output_tokens,
            reasoning_tokens,
            cache_read,
            cache_write,
        ))
    })
    .ok()
    .into_iter()
    .flatten()
    .filter_map(|row| {
        let (
            msg_id,
            session_id,
            time_created,
            model_id,
            provider_id,
            cost,
            input_tokens,
            output_tokens,
            reasoning_tokens,
            cache_read,
            cache_write,
        ) = row.ok()?;

        let ts = timestamp::parse_timestamp_numeric(time_created)?;

        // Strip @... suffix (e.g. "claude-opus-4-6@default" → "claude-opus-4-6")
        let model_raw = model_id.as_deref().unwrap_or("unknown");
        let model_clean = model_raw.split('@').next().unwrap_or(model_raw);

        // Prefix model with provider hint for infer_api_provider
        let prefix = provider_prefix(provider_id.as_deref().unwrap_or(""));
        let model = if prefix.is_empty() {
            model_clean.to_string()
        } else {
            format!("{prefix}{model_clean}")
        };

        Some(Record {
            timestamp: ts,
            provider: Cow::Borrowed("opencode"),
            model: Some(model),
            input_tokens: input_tokens.max(0) as u64,
            output_tokens: output_tokens.max(0) as u64,
            cache_read_tokens: cache_read.max(0) as u64,
            cache_creation_tokens: cache_write.max(0) as u64,
            cache_creation_1h_tokens: 0,
            thinking_tokens: reasoning_tokens.max(0) as u64,
            cost_usd: cost,
            message_id: Some(msg_id),
            request_id: None,
            session_id: Some(session_id),
        })
    })
    .collect()
}

impl super::Source for OpenCodeSource {
    fn name(&self) -> &'static str {
        "opencode"
    }

    fn parser_version(&self) -> u32 {
        2
    }

    fn display_name(&self) -> &'static str {
        "OpenCode"
    }

    fn data_dir(&self) -> PathBuf {
        self.data_dir.clone()
    }

    fn env_overrides(&self) -> &'static [&'static str] {
        &[ENV_OPENCODE_DATA_DIR]
    }

    fn discover_files(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.data_dir) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .filter(|path| {
                path.is_file()
                    && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                        n == "opencode.db"
                            || (n.starts_with("opencode-")
                                && Path::new(n)
                                    .extension()
                                    .is_some_and(|ext| ext.eq_ignore_ascii_case("db")))
                    })
            })
            .collect();
        files.sort();
        files
    }

    #[allow(clippy::too_many_lines)]
    fn parse_file(&self, path: &Path) -> Result<Vec<Record>> {
        let conn = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        // Wait up to 5s if the DB is locked by a running OpenCode process
        let _ = conn.busy_timeout(std::time::Duration::from_secs(5));

        let mut entries = Vec::new();
        let mut seen_ids = HashSet::new();

        if table_exists(&conn, "session_message") {
            let cols = table_columns(&conn, "session_message")?;
            let sm_records = if cols.contains("data") {
                let ts_col = if cols.contains("time_created") {
                    "time_created"
                } else {
                    "created_at"
                };
                query_json_message_table(&conn, "session_message", ts_col)?
            } else {
                query_structured_session_message_table(&conn, &cols)?
            };
            for rec in sm_records {
                if let Some(ref id) = rec.message_id {
                    seen_ids.insert(id.clone());
                }
                entries.push(rec);
            }
        }

        if table_exists(&conn, "message") {
            for rec in query_json_message_table(&conn, "message", "time_created")? {
                if rec
                    .message_id
                    .as_ref()
                    .is_some_and(|id| seen_ids.contains(id))
                {
                    continue;
                }
                entries.push(rec);
            }
        }

        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    #[test]
    fn preserves_message_id_and_cache_only_turns() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("opencode.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             INSERT INTO message VALUES (
                 'msg-cache-1', 'sess-1', 1770000000,
                 '{\"role\":\"assistant\",\"modelID\":\"claude-opus-4-6@default\",\"providerID\":\"google-vertex\",\"cost\":0.05,\"tokens\":{\"input\":0,\"output\":0,\"reasoning\":25,\"cache\":{\"read\":400,\"write\":0}}}'
             );",
        )
        .unwrap();
        drop(conn);

        let src = OpenCodeSource {
            data_dir: dir.path().to_path_buf(),
        };
        assert_eq!(src.parser_version(), 2);
        let records = src.parse_file(&src.discover_files()[0]).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].message_id.as_deref(), Some("msg-cache-1"));
        assert_eq!(records[0].cache_read_tokens, 400);
        assert_eq!(records[0].thinking_tokens, 25);
        assert_eq!(
            records[0].model.as_deref(),
            Some("vertexai.claude-opus-4-6")
        );
    }

    #[test]
    fn resolves_env_dir_discovers_channel_dbs_and_parses_session_message_table() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let custom_dir = home.join("custom-opencode");
        fs::create_dir_all(&custom_dir).unwrap();

        assert_eq!(
            resolve_data_dir(None, home),
            home.join(".local/share/opencode")
        );
        assert_eq!(
            resolve_data_dir(Some(custom_dir.to_str().unwrap()), home),
            custom_dir
        );

        let main_db = custom_dir.join("opencode.db");
        let channel_db = custom_dir.join("opencode-work.db");
        let ignored_db = custom_dir.join("other.db");
        fs::write(&main_db, "").unwrap();
        fs::write(&ignored_db, "").unwrap();

        let conn = rusqlite::Connection::open(&channel_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             INSERT INTO session_message VALUES (
                 'sm-1', 'sess-2', 1770000100,
                 '{\"role\":\"assistant\",\"modelID\":\"claude-sonnet-4-6\",\"providerID\":\"anthropic\",\"cost\":0.02,\"tokens\":{\"input\":150,\"output\":50,\"reasoning\":0,\"cache\":{\"read\":100,\"write\":25}}}'
             );",
        )
        .unwrap();
        drop(conn);

        let src = OpenCodeSource {
            data_dir: custom_dir.clone(),
        };
        let files = src.discover_files();
        assert_eq!(files, vec![channel_db.clone(), main_db]);

        let records = src.parse_file(&channel_db).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].message_id.as_deref(), Some("sm-1"));
        assert_eq!(records[0].input_tokens, 150);
        assert_eq!(records[0].output_tokens, 50);
        assert_eq!(records[0].cache_read_tokens, 100);
        assert_eq!(records[0].cache_creation_tokens, 25);
    }

    #[test]
    fn parses_opencode_2x_structured_session_message_columns() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("opencode-v2.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_message (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                created_at INTEGER,
                role TEXT,
                model_id TEXT,
                provider_id TEXT,
                cost REAL,
                input_tokens INTEGER,
                output_tokens INTEGER,
                reasoning_tokens INTEGER,
                cache_read_tokens INTEGER,
                cache_write_tokens INTEGER
            );
            INSERT INTO session_message VALUES (
                'sm-struct-1', 'sess-2x', 1770000200, 'assistant',
                'gpt-5', 'openai', 0.03, 300, 100, 20, 50, 10
            );",
        )
        .unwrap();
        drop(conn);

        let src = OpenCodeSource {
            data_dir: dir.path().to_path_buf(),
        };
        let records = src.parse_file(&db_path).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].model.as_deref(), Some("openai/gpt-5"));
        assert_eq!(records[0].input_tokens, 300);
        assert_eq!(records[0].output_tokens, 100);
        assert_eq!(records[0].thinking_tokens, 20);
        assert_eq!(records[0].cache_read_tokens, 50);
        assert_eq!(records[0].cache_creation_tokens, 10);
    }
}
