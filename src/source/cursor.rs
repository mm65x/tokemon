use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::sqlite;
use crate::error::{Result, TokemonError};
use crate::paths;
use crate::timestamp;
use crate::types::Record;

const ENV_CURSOR_DATA_DIR: &str = "CURSOR_DATA_DIR";

pub struct CursorSource {
    override_dir: Option<PathBuf>,
    cursor_home: PathBuf,
    global_storage_db: PathBuf,
    csv_cache_dir: PathBuf,
}

impl Default for CursorSource {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorSource {
    #[must_use]
    pub fn new() -> Self {
        let override_dir = std::env::var(ENV_CURSOR_DATA_DIR)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let home = paths::home_dir();
        Self {
            override_dir,
            cursor_home: home.join(".cursor"),
            global_storage_db: paths::cursor_global_storage_db(),
            csv_cache_dir: home.join(".config/tokscale/cursor-cache"),
        }
    }

    #[cfg(test)]
    #[must_use]
    fn with_test_dirs(
        cursor_home: PathBuf,
        global_storage_db: PathBuf,
        csv_cache_dir: PathBuf,
    ) -> Self {
        Self {
            override_dir: None,
            cursor_home,
            global_storage_db,
            csv_cache_dir,
        }
    }
}

impl super::Source for CursorSource {
    fn name(&self) -> &'static str {
        "cursor"
    }

    fn parser_version(&self) -> u32 {
        2
    }

    fn display_name(&self) -> &'static str {
        "Cursor"
    }

    fn data_dir(&self) -> PathBuf {
        if let Some(ref dir) = self.override_dir {
            return dir.clone();
        }
        if self.cursor_home.exists() {
            return self.cursor_home.clone();
        }
        if let Some(parent) = self.global_storage_db.parent() {
            if parent.exists() {
                return parent.to_path_buf();
            }
        }
        if self.csv_cache_dir.exists() {
            return self.csv_cache_dir.clone();
        }
        self.cursor_home.clone()
    }

    fn watch_dirs(&self) -> Vec<PathBuf> {
        if let Some(ref dir) = self.override_dir {
            if dir.is_file() {
                return dir
                    .parent()
                    .map_or_else(Vec::new, |p| vec![p.to_path_buf()]);
            }
            return vec![dir.clone()];
        }
        let candidates = [
            self.cursor_home.join("chats"),
            self.cursor_home.join("projects"),
            self.global_storage_db
                .parent()
                .map_or_else(PathBuf::new, Path::to_path_buf),
            self.csv_cache_dir.clone(),
        ];
        let mut dirs: Vec<PathBuf> = candidates
            .into_iter()
            .filter(|p| !p.as_os_str().is_empty() && p.exists())
            .collect();
        if dirs.is_empty() {
            dirs.push(self.data_dir());
        }
        dirs.sort();
        dirs.dedup();
        dirs
    }

    fn env_overrides(&self) -> &'static [&'static str] {
        &[ENV_CURSOR_DATA_DIR]
    }

    fn discover_files(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        if let Some(ref root) = self.override_dir {
            if root.is_file() {
                return vec![root.clone()];
            }
            discover_in_custom_root(root, &mut files);
        } else {
            if self.global_storage_db.is_file() {
                files.push(self.global_storage_db.clone());
            }
            let chats_dir = self.cursor_home.join("chats");
            files.extend(
                super::discover::walk_by_ext(&chats_dir, "db", 4)
                    .into_iter()
                    .filter(|p| p.file_name().is_some_and(|n| n == "store.db")),
            );
            let projects_dir = self.cursor_home.join("projects");
            files.extend(
                super::discover::walk_by_ext(&projects_dir, "jsonl", 5)
                    .into_iter()
                    .filter(|p| has_component(p, "agent-transcripts")),
            );
            files.extend(
                super::discover::collect_by_ext(&self.csv_cache_dir, "csv")
                    .into_iter()
                    .filter(|p| is_usage_csv(p)),
            );
        }
        files.sort();
        files.dedup();
        files
    }

    fn parse_file(&self, path: &Path) -> Result<Vec<Record>> {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();

        if ext.eq_ignore_ascii_case("csv") {
            parse_csv_file(path)
        } else if ext.eq_ignore_ascii_case("jsonl") {
            parse_transcript_jsonl(path)
        } else if file_name == "state.vscdb" || ext.eq_ignore_ascii_case("vscdb") {
            parse_global_state_vscdb(path)
        } else if file_name == "store.db" || ext.eq_ignore_ascii_case("db") {
            parse_chat_store_db(path)
        } else {
            Ok(Vec::new())
        }
    }
}

fn discover_in_custom_root(root: &Path, out: &mut Vec<PathBuf>) {
    out.extend(
        super::discover::walk_by_ext(root, "vscdb", 4)
            .into_iter()
            .filter(|p| p.file_name().is_some_and(|n| n == "state.vscdb")),
    );
    out.extend(
        super::discover::walk_by_ext(root, "db", 5)
            .into_iter()
            .filter(|p| p.file_name().is_some_and(|n| n == "store.db")),
    );
    out.extend(
        super::discover::walk_by_ext(root, "jsonl", 5)
            .into_iter()
            .filter(|p| has_component(p, "agent-transcripts") || p.parent() == Some(root)),
    );
    out.extend(
        super::discover::walk_by_ext(root, "csv", 2)
            .into_iter()
            .filter(|p| is_usage_csv(p)),
    );
}

#[must_use]
fn has_component(path: &Path, target: &str) -> bool {
    path.components()
        .any(|c| matches!(c, Component::Normal(name) if name == target))
}

#[must_use]
fn is_usage_csv(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|f| f.to_string_lossy().starts_with("usage"))
}

#[derive(Default)]
struct ComposerMeta {
    created_at: Option<DateTime<Utc>>,
    model: Option<String>,
    standalone: Option<Record>,
}

fn load_cursor_composer_meta(conn: &rusqlite::Connection) -> Result<HashMap<String, ComposerMeta>> {
    let mut composers: HashMap<String, ComposerMeta> = HashMap::new();
    let mut stmt =
        conn.prepare("SELECT key, value FROM cursorDiskKV WHERE key LIKE 'composerData:%'")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let Ok(key) = row.get::<_, String>(0) else {
            continue;
        };
        let Some(composer_id) = key.strip_prefix("composerData:") else {
            continue;
        };
        let Ok(raw_ref) = row.get_ref(1) else {
            continue;
        };
        let Some(raw_json) = sqlite::value_ref_to_utf8_text(raw_ref) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw_json) else {
            continue;
        };
        let created_at = extract_cursor_timestamp(&val);
        let model = extract_cursor_model(&val);
        let standalone = if looks_like_usage_line(&raw_json) {
            record_from_cursor_json(
                &val,
                created_at,
                model.as_deref(),
                Some(format!("composerData:{composer_id}")),
                (!composer_id.is_empty()).then(|| composer_id.to_owned()),
            )
        } else {
            None
        };
        composers.insert(
            composer_id.to_owned(),
            ComposerMeta {
                created_at,
                model,
                standalone,
            },
        );
    }
    Ok(composers)
}

fn parse_global_state_vscdb(path: &Path) -> Result<Vec<Record>> {
    let conn = sqlite::open_readonly(path)?;
    if !sqlite::table_exists(&conn, "cursorDiskKV") {
        return Ok(Vec::new());
    }

    let composers = load_cursor_composer_meta(&conn)?;

    let mut records = Vec::new();
    let mut composers_with_bubbles: HashSet<String> = HashSet::new();
    {
        let mut stmt =
            conn.prepare("SELECT key, value FROM cursorDiskKV WHERE key LIKE 'bubbleId:%'")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let Ok(key) = row.get::<_, String>(0) else {
                continue;
            };
            let Some(rest) = key.strip_prefix("bubbleId:") else {
                continue;
            };
            let Ok(raw_ref) = row.get_ref(1) else {
                continue;
            };
            let Some(raw_json) = sqlite::value_ref_to_utf8_text(raw_ref) else {
                continue;
            };
            if !looks_like_usage_line(&raw_json) {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(&raw_json) else {
                continue;
            };
            if is_non_assistant_role(&val) || val.get("type").and_then(Value::as_i64) == Some(1) {
                continue;
            }
            let composer_id = rest.split(':').next().unwrap_or_default().to_owned();
            let meta = composers.get(&composer_id);
            let Some(rec) = record_from_cursor_json(
                &val,
                meta.and_then(|m| m.created_at),
                meta.and_then(|m| m.model.as_deref()),
                Some(key),
                (!composer_id.is_empty()).then_some(composer_id.clone()),
            ) else {
                continue;
            };
            if !composer_id.is_empty() {
                composers_with_bubbles.insert(composer_id);
            }
            records.push(rec);
        }
    }

    for (composer_id, meta) in composers {
        if !composers_with_bubbles.contains(&composer_id) {
            if let Some(rec) = meta.standalone {
                records.push(rec);
            }
        }
    }

    Ok(records)
}

#[derive(Default)]
struct ChatStoreMeta {
    agent_id: Option<String>,
    created_at: Option<DateTime<Utc>>,
    last_used_model: Option<String>,
}

fn parse_chat_store_db(path: &Path) -> Result<Vec<Record>> {
    let conn = sqlite::open_readonly(path)?;
    let meta = read_chat_store_meta(&conn);
    if !sqlite::table_exists(&conn, "blobs") {
        return Ok(Vec::new());
    }

    let dir_session = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let session_id = meta.agent_id.clone().or(dir_session);

    let mut stmt = conn.prepare("SELECT id, data FROM blobs")?;
    let rows = stmt.query_map([], |row| {
        let id = sqlite::value_ref_to_string(row.get_ref(0)?).unwrap_or_default();
        let data = match row.get_ref(1)? {
            rusqlite::types::ValueRef::Blob(b) | rusqlite::types::ValueRef::Text(b) => b.to_vec(),
            _ => Vec::new(),
        };
        Ok((id, data))
    })?;

    let mut records = Vec::new();
    let session_prefix = session_id.as_deref().unwrap_or("unknown");
    for (row_idx, row) in rows.enumerate() {
        let Ok((blob_id, bytes)) = row else {
            continue;
        };
        if bytes.is_empty() || !has_usage_marker_bytes(&bytes) {
            continue;
        }
        let values = decode_blob_json_values(&bytes);
        let multi = values.len() > 1;
        let has_blob_id = !blob_id.is_empty();
        let base_id = if has_blob_id {
            blob_id
        } else {
            format!("cursor-store:{session_prefix}:row-{row_idx}")
        };
        for (idx, val) in values.into_iter().enumerate() {
            let scoped_id = if multi {
                format!("{base_id}:{idx}")
            } else {
                base_id.clone()
            };
            collect_records_from_blob_value(
                &val,
                &meta,
                &scoped_id,
                session_id.as_deref(),
                &mut records,
            );
        }
    }

    Ok(records)
}

fn read_chat_store_meta(conn: &rusqlite::Connection) -> ChatStoreMeta {
    if !sqlite::table_exists(conn, "meta") {
        return ChatStoreMeta::default();
    }
    let Ok(mut stmt) = conn.prepare("SELECT key, value FROM meta") else {
        return ChatStoreMeta::default();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            sqlite::value_ref_to_string(row.get_ref(0)?).unwrap_or_default(),
            sqlite::value_ref_to_utf8_text(row.get_ref(1)?),
        ))
    }) else {
        return ChatStoreMeta::default();
    };

    let mut out = ChatStoreMeta::default();
    for (_, maybe_val) in rows.filter_map(std::result::Result::ok) {
        let Some(raw) = maybe_val else {
            continue;
        };
        let Some(val) = decode_hex_or_json(&raw) else {
            continue;
        };
        if out.agent_id.is_none() {
            out.agent_id = sqlite::json_str(&val, &["agentId", "sessionId", "chatId"]);
        }
        if out.created_at.is_none() {
            out.created_at = extract_cursor_timestamp(&val);
        }
        if out.last_used_model.is_none() {
            out.last_used_model = sqlite::json_str(&val, &["lastUsedModel", "model", "modelName"]);
        }
    }
    out
}

#[must_use]
fn decode_hex_or_json(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str::<Value>(trimmed).ok();
    }
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut decoded = Vec::with_capacity(trimmed.len() / 2);
    for pair in trimmed.as_bytes().chunks(2) {
        if pair.len() != 2 {
            return None;
        }
        let hex_pair = std::str::from_utf8(pair).ok()?;
        let byte = u8::from_str_radix(hex_pair, 16).ok()?;
        decoded.push(byte);
    }
    serde_json::from_slice::<Value>(&decoded).ok()
}

fn has_usage_marker_bytes(bytes: &[u8]) -> bool {
    const MARKERS: &[&[u8]] = &[
        b"\"usage\"",
        b"\"tokenCount\"",
        b"\"tokenUsage\"",
        b"\"tokens\"",
        b"\"input_tokens\"",
        b"\"inputTokens\"",
        b"\"prompt_tokens\"",
        b"\"promptTokens\"",
        b"\"output_tokens\"",
        b"\"outputTokens\"",
        b"\"completion_tokens\"",
        b"\"completionTokens\"",
        b"\"cost_usd\"",
        b"\"costUsd\"",
        b"\"costUSD\"",
    ];
    MARKERS
        .iter()
        .any(|needle| bytes.windows(needle.len()).any(|w| w == *needle))
}

#[must_use]
fn is_non_assistant_role(val: &Value) -> bool {
    let Some(role) = sqlite::json_str(val, &["role"]) else {
        return false;
    };
    !matches!(
        role.to_ascii_lowercase().as_str(),
        "assistant" | "model" | "ai"
    )
}

fn decode_blob_json_values(bytes: &[u8]) -> Vec<Value> {
    if let Ok(val) = serde_json::from_slice::<Value>(bytes) {
        return match val {
            Value::Array(items) => items,
            other => vec![other],
        };
    }
    scan_json_objects(bytes)
}

fn scan_json_objects(bytes: &[u8]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut pos = 0_usize;
    while let Some(rel) = bytes[pos..].iter().position(|&b| b == b'{') {
        let start = pos + rel;
        let mut de = serde_json::Deserializer::from_slice(&bytes[start..]).into_iter::<Value>();
        if let Some(Ok(val)) = de.next() {
            let consumed = de.byte_offset().max(1);
            out.push(val);
            pos = start.saturating_add(consumed);
        } else {
            pos = start + 1;
        }
    }
    out
}

fn collect_records_from_blob_value(
    val: &Value,
    meta: &ChatStoreMeta,
    scoped_id: &str,
    session_id: Option<&str>,
    out: &mut Vec<Record>,
) {
    let message_obj = val.get("message").filter(|m| m.is_object());
    if let Some(inner) = message_obj {
        if is_non_assistant_role(inner) {
            return;
        }
    } else if is_non_assistant_role(val) {
        return;
    }

    let inner = message_obj.unwrap_or(val);
    let ts = extract_cursor_timestamp(val)
        .or_else(|| extract_cursor_timestamp(inner))
        .or(meta.created_at);
    let model_fallback = extract_cursor_model(inner)
        .or_else(|| extract_cursor_model(val))
        .or_else(|| meta.last_used_model.clone());
    let explicit_id = sqlite::json_str(inner, &["id", "messageId", "bubbleId"])
        .or_else(|| sqlite::json_str(val, &["id", "messageId", "bubbleId"]));
    let resolved_msg_id = explicit_id.unwrap_or_else(|| scoped_id.to_owned());
    let resolved_session = sqlite::json_str(val, &["sessionId", "agentId", "chatId"])
        .or_else(|| session_id.map(str::to_owned));

    if let Some(rec) = record_from_cursor_json(
        inner,
        ts,
        model_fallback.as_deref(),
        Some(resolved_msg_id.clone()),
        resolved_session.clone(),
    ) {
        out.push(rec);
    } else if message_obj.is_some() {
        if let Some(rec) = record_from_cursor_json(
            val,
            ts,
            model_fallback.as_deref(),
            Some(resolved_msg_id),
            resolved_session,
        ) {
            out.push(rec);
        }
    }
}

fn parse_transcript_jsonl(path: &Path) -> Result<Vec<Record>> {
    let file = File::open(path).map_err(TokemonError::Io)?;
    let reader = BufReader::with_capacity(64 * 1024, file);
    let fallback_session = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut records = Vec::new();
    for (idx, line_res) in reader.lines().enumerate() {
        let Ok(line) = line_res else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() || !looks_like_usage_line(trimmed) {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let message_obj = val.get("message").filter(|m| m.is_object());
        let payload = message_obj.unwrap_or(&val);
        if is_non_assistant_role(payload) {
            continue;
        }
        let ts = extract_cursor_timestamp(&val).or_else(|| extract_cursor_timestamp(payload));
        let model_fallback = extract_cursor_model(payload).or_else(|| extract_cursor_model(&val));
        let session_id =
            sqlite::json_str(&val, &["sessionId", "session_id", "composerId", "chatId"])
                .or_else(|| fallback_session.clone());
        let msg_id = sqlite::json_str(payload, &["id", "messageId", "uuid"])
            .or_else(|| sqlite::json_str(&val, &["id", "messageId", "uuid"]))
            .or_else(|| {
                Some(format!(
                    "cursor-transcript:{}:{}",
                    session_id.as_deref().unwrap_or("unknown"),
                    idx + 1
                ))
            });

        if let Some(rec) = record_from_cursor_json(
            payload,
            ts,
            model_fallback.as_deref(),
            msg_id.clone(),
            session_id.clone(),
        ) {
            records.push(rec);
        } else if message_obj.is_some() {
            if let Some(rec) =
                record_from_cursor_json(&val, ts, model_fallback.as_deref(), msg_id, session_id)
            {
                records.push(rec);
            }
        }
    }
    Ok(records)
}

#[must_use]
fn looks_like_usage_line(line: &str) -> bool {
    [
        "usage",
        "tokenCount",
        "tokenUsage",
        "tokens",
        "input_tokens",
        "inputTokens",
        "prompt_tokens",
        "promptTokens",
        "output_tokens",
        "outputTokens",
        "completion_tokens",
        "completionTokens",
        "cost_usd",
        "costUsd",
        "costUSD",
    ]
    .iter()
    .any(|kw| line.contains(kw))
}

fn split_csv_row(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    cur.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            in_quotes = true;
        } else if c == ',' {
            fields.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    fields.push(cur.trim().to_string());
    fields
}

fn parse_csv_file(path: &Path) -> Result<Vec<Record>> {
    let file = File::open(path).map_err(TokemonError::Io)?;
    let reader = BufReader::with_capacity(64 * 1024, file);

    let entries = reader
        .lines()
        .skip(1) // Skip header row
        .filter_map(std::result::Result::ok)
        .filter_map(|line| {
            let fields = split_csv_row(&line);
            if fields.len() < 5 {
                return None;
            }

            let timestamp = timestamp::parse_timestamp(fields[0].as_str())?;
            let model = fields[1].as_str();
            let cost_usd = fields[4]
                .parse::<f64>()
                .ok()
                .filter(|c| c.is_finite() && *c >= 0.0);

            Some(Record {
                timestamp,
                provider: Cow::Borrowed("cursor"),
                model: if model.is_empty() {
                    None
                } else {
                    Some(model.to_string())
                },
                input_tokens: fields[2].parse().unwrap_or(0),
                output_tokens: fields[3].parse().unwrap_or(0),
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd,
                message_id: None,
                request_id: None,
                session_id: None,
            })
        })
        .collect();

    Ok(entries)
}

fn record_from_cursor_json(
    val: &Value,
    fallback_ts: Option<DateTime<Utc>>,
    fallback_model: Option<&str>,
    message_id: Option<String>,
    session_id: Option<String>,
) -> Option<Record> {
    let usage = sqlite::extract_usage_fields(val);
    if !usage.has_signal() {
        return None;
    }
    let timestamp = extract_cursor_timestamp(val).or(fallback_ts)?;
    let model = extract_cursor_model(val).or_else(|| fallback_model.map(str::to_owned));

    Some(Record {
        timestamp,
        provider: Cow::Borrowed("cursor"),
        model,
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_creation_tokens: usage.cache_creation_tokens,
        cache_creation_1h_tokens: usage.cache_creation_1h_tokens,
        thinking_tokens: usage.thinking_tokens,
        cost_usd: usage.cost_usd,
        message_id,
        request_id: sqlite::json_str(val, &["requestId", "request_id"]),
        session_id,
    })
}

#[must_use]
fn extract_cursor_timestamp(val: &Value) -> Option<DateTime<Utc>> {
    ["createdAt", "timestamp", "updatedAt", "created_at", "ts"]
        .iter()
        .find_map(|key| val.get(*key).and_then(sqlite::json_timestamp))
        .or_else(|| {
            let timing = val.get("timingInfo")?;
            ["clientEndTime", "clientRpcSendTime", "clientStartTime"]
                .iter()
                .find_map(|key| timing.get(*key).and_then(sqlite::json_timestamp))
        })
}

#[must_use]
fn extract_cursor_model(val: &Value) -> Option<String> {
    if let Some(m) = ["modelInfo", "modelConfig"].iter().find_map(|key| {
        val.get(*key)
            .filter(|v| v.is_object())
            .and_then(|obj| sqlite::json_str(obj, &["modelName", "model", "name", "id"]))
    }) {
        return Some(m);
    }
    if let Some(m) = val
        .get("model")
        .filter(|v| v.is_object())
        .and_then(|obj| sqlite::json_str(obj, &["modelName", "name", "id", "model"]))
    {
        return Some(m);
    }
    sqlite::json_str(val, &["modelName", "model", "modelId", "lastUsedModel"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tokemon_cursor_test_{}_{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_state_vscdb_composer_and_bubbles() {
        let root = temp_dir("vscdb");
        let global_dir = root.join("User/globalStorage");
        fs::create_dir_all(&global_dir).unwrap();
        let db_path = global_dir.join("state.vscdb");

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT);")
            .unwrap();
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            [
                "composerData:comp-1",
                r#"{"createdAt":1773136800000,"modelConfig":{"modelName":"claude-sonnet-4"}}"#,
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            [
                "bubbleId:comp-1:b1",
                r#"{"type":2,"tokenCount":{"inputTokens":1200,"outputTokens":350,"cacheReadTokens":400}}"#,
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            [
                "bubbleId:comp-1:b2",
                r#"{"type":1,"tokenCount":{"inputTokens":0,"outputTokens":0}}"#,
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            [
                "composerData:comp-2",
                r#"{"createdAt":"2026-03-10T11:00:00Z","modelInfo":{"modelName":"gpt-4o"},"usage":{"input_tokens":500,"output_tokens":100,"cost_usd":0.005}}"#,
            ],
        )
        .unwrap();
        drop(conn);

        let src = CursorSource::with_test_dirs(root.join(".cursor"), db_path, root.join("csv"));
        let files = src.discover_files();
        assert_eq!(files.len(), 1);
        let records = src.parse_file(&files[0]).unwrap();
        assert_eq!(records.len(), 2);

        let b1 = records
            .iter()
            .find(|r| r.message_id.as_deref() == Some("bubbleId:comp-1:b1"))
            .unwrap();
        assert_eq!(b1.model.as_deref(), Some("claude-sonnet-4"));
        assert_eq!(b1.session_id.as_deref(), Some("comp-1"));
        assert_eq!(b1.input_tokens, 1200);
        assert_eq!(b1.output_tokens, 350);
        assert_eq!(b1.cache_read_tokens, 400);

        let c2 = records
            .iter()
            .find(|r| r.message_id.as_deref() == Some("composerData:comp-2"))
            .unwrap();
        assert_eq!(c2.model.as_deref(), Some("gpt-4o"));
        assert_eq!(c2.cost_usd, Some(0.005));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_chat_store_db_hex_meta_and_blobs() {
        let root = temp_dir("store_db");
        let chat_dir = root.join("chats/ws1/chat-42");
        fs::create_dir_all(&chat_dir).unwrap();
        let db_path = chat_dir.join("store.db");

        let meta_json =
            r#"{"agentId":"agent-42","createdAt":1773137400000,"lastUsedModel":"claude-opus-4-6"}"#;
        let meta_hex: String = meta_json.bytes().map(|b| format!("{b:02x}")).collect();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('0', ?1)",
            [&meta_hex],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO blobs (id, data) VALUES ('blob-1', ?1)",
            [br#"{"role":"assistant","usage":{"inputTokens":900,"outputTokens":250,"thinkingTokens":80}}"#.as_slice()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO blobs (id, data) VALUES ('blob-2', ?1)",
            [b"\x08\x01\x12\x10{\"usage\":{\"input_tokens\":300,\"output_tokens\":50},\"model\":\"o3-mini\"}\x18\x02".as_slice()],
        )
        .unwrap();
        drop(conn);

        let src = CursorSource::with_test_dirs(
            root.clone(),
            root.join("missing.vscdb"),
            root.join("csv"),
        );
        let files = src.discover_files();
        assert_eq!(files, vec![db_path.clone()]);
        let records = src.parse_file(&db_path).unwrap();
        assert_eq!(records.len(), 2);

        let first = records
            .iter()
            .find(|r| r.message_id.as_deref() == Some("blob-1"))
            .unwrap();
        assert_eq!(first.session_id.as_deref(), Some("agent-42"));
        assert_eq!(first.model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(first.input_tokens, 900);
        assert_eq!(first.thinking_tokens, 80);

        let second = records
            .iter()
            .find(|r| r.message_id.as_deref() == Some("blob-2"))
            .unwrap();
        assert_eq!(second.model.as_deref(), Some("o3-mini"));
        assert_eq!(second.input_tokens, 300);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_agent_transcript_jsonl_and_csv_fallback() {
        let root = temp_dir("transcripts_csv");
        let transcript_dir = root.join("projects/proj-a/agent-transcripts");
        let csv_dir = root.join("csv");
        fs::create_dir_all(&transcript_dir).unwrap();
        fs::create_dir_all(&csv_dir).unwrap();

        let jsonl_path = transcript_dir.join("sess-99.jsonl");
        fs::write(
            &jsonl_path,
            concat!(
                "{\"role\":\"user\",\"content\":\"hi\"}\n",
                "{\"type\":\"assistant\",\"timestamp\":\"2026-03-10T12:00:00Z\",\"message\":{\"id\":\"m-1\",\"model\":\"claude-3-5-sonnet\",\"usage\":{\"input_tokens\":400,\"output_tokens\":120,\"cache_read_input_tokens\":50}}}\n",
                "not json\n"
            ),
        )
        .unwrap();

        let csv_path = csv_dir.join("usage-2026-03.csv");
        fs::write(
            &csv_path,
            "Date,Model,Input Tokens,Output Tokens,Cost\n2026-03-10T13:00:00Z,gpt-4o,100,40,0.002\n",
        )
        .unwrap();

        let src = CursorSource::with_test_dirs(root.clone(), root.join("missing.vscdb"), csv_dir);
        let files = src.discover_files();
        assert_eq!(files.len(), 2);

        let jsonl_records = src.parse_file(&jsonl_path).unwrap();
        assert_eq!(jsonl_records.len(), 1);
        assert_eq!(jsonl_records[0].session_id.as_deref(), Some("sess-99"));
        assert_eq!(jsonl_records[0].message_id.as_deref(), Some("m-1"));
        assert_eq!(jsonl_records[0].cache_read_tokens, 50);

        let csv_records = src.parse_file(&csv_path).unwrap();
        assert_eq!(csv_records.len(), 1);
        assert_eq!(csv_records[0].model.as_deref(), Some("gpt-4o"));
        assert_eq!(csv_records[0].cost_usd, Some(0.002));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_quoted_csv_fields_and_skips_null_usage_and_user_roles() {
        let root = temp_dir("csv_quotes_and_null_usage");
        let transcript_dir = root.join("projects/proj-b/agent-transcripts");
        let csv_dir = root.join("csv");
        fs::create_dir_all(&transcript_dir).unwrap();
        fs::create_dir_all(&csv_dir).unwrap();

        let jsonl_path = transcript_dir.join("sess-null.jsonl");
        fs::write(
            &jsonl_path,
            concat!(
                "{\"message\":{\"role\":\"user\",\"usage\":{\"input_tokens\":999,\"output_tokens\":10}}}\n",
                "{\"timestamp\":\"2026-03-11T09:00:00Z\",\"message\":{\"role\":\"assistant\",\"usage\":null},\"usage\":{\"inputTokens\":250,\"outputTokens\":60},\"model\":\"claude-opus-4-6\"}\n"
            ),
        )
        .unwrap();

        let csv_path = csv_dir.join("usage-quoted.csv");
        fs::write(
            &csv_path,
            "Date,Model,Input Tokens,Output Tokens,Cost\n\"2026-03-11T10:00:00Z\",\"gpt-4o, custom\",120,30,0.004\n",
        )
        .unwrap();

        let src = CursorSource::with_test_dirs(root.clone(), root.join("missing.vscdb"), csv_dir);
        let jsonl_records = src.parse_file(&jsonl_path).unwrap();
        assert_eq!(jsonl_records.len(), 1);
        assert_eq!(jsonl_records[0].input_tokens, 250);
        assert_eq!(jsonl_records[0].output_tokens, 60);

        let csv_records = src.parse_file(&csv_path).unwrap();
        assert_eq!(csv_records.len(), 1);
        assert_eq!(csv_records[0].model.as_deref(), Some("gpt-4o, custom"));
        assert_eq!(csv_records[0].input_tokens, 120);
        assert_eq!(csv_records[0].cost_usd, Some(0.004));

        let _ = fs::remove_dir_all(&root);
    }
}
