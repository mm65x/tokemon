use std::borrow::Cow;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Result, TokemonError};
use crate::paths;
use crate::timestamp;
use crate::types::Record;

pub struct QwenSource {
    base_dir: PathBuf,
}

impl Default for QwenSource {
    fn default() -> Self {
        Self::new()
    }
}

impl QwenSource {
    pub fn new() -> Self {
        Self {
            base_dir: paths::home_dir().join(".qwen"),
        }
    }
}

#[derive(Deserialize)]
struct SessionFile {
    messages: Option<Vec<SessionMessage>>,
}

#[derive(Deserialize)]
struct SessionMessage {
    #[serde(rename = "type")]
    msg_type: Option<String>,
    model: Option<String>,
    timestamp: Option<String>,
    tokens: Option<SessionTokens>,
}

#[derive(Deserialize)]
struct SessionTokens {
    input: Option<u64>,
    output: Option<u64>,
    cached: Option<u64>,
    thoughts: Option<u64>,
}

#[derive(Deserialize)]
struct QwenChatLine {
    uuid: Option<String>,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    #[serde(rename = "type")]
    line_type: Option<String>,
    timestamp: Option<String>,
    model: Option<String>,
    message: Option<QwenChatMessage>,
    #[serde(rename = "usageMetadata")]
    usage_metadata: Option<QwenUsageMetadata>,
    tokens: Option<SessionTokens>,
    usage: Option<QwenGenericUsage>,
}

#[derive(Deserialize)]
struct QwenChatMessage {
    model: Option<String>,
}

#[derive(Deserialize)]
struct QwenUsageMetadata {
    #[serde(rename = "promptTokenCount")]
    prompt_token_count: Option<u64>,
    #[serde(rename = "candidatesTokenCount")]
    candidates_token_count: Option<u64>,
    #[serde(rename = "cachedContentTokenCount")]
    cached_content_token_count: Option<u64>,
    #[serde(rename = "thoughtsTokenCount")]
    thoughts_token_count: Option<u64>,
}

#[derive(Deserialize)]
struct QwenGenericUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    cached_tokens: Option<u64>,
    cache_creation_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
}

fn parse_session_json(path: &Path) -> Result<Vec<Record>> {
    let content = fs::read_to_string(path).map_err(TokemonError::Io)?;
    let session: SessionFile =
        serde_json::from_str(&content).map_err(|e| TokemonError::JsonParse {
            file: path.display().to_string(),
            source: e,
        })?;

    let Some(messages) = session.messages else {
        return Ok(Vec::new());
    };

    // Qwen session.json uses parent dir as session ID
    let session_id = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(String::from);

    let entries = messages
        .into_iter()
        .filter(|msg| {
            let t = msg.msg_type.as_deref().unwrap_or("");
            t.eq_ignore_ascii_case("assistant") || t.eq_ignore_ascii_case("model")
        })
        .filter_map(|msg| {
            let tokens = msg.tokens?;
            let timestamp = msg
                .timestamp
                .as_deref()
                .and_then(timestamp::parse_timestamp)?;

            Some(Record {
                timestamp,
                provider: Cow::Borrowed("qwen"),
                model: msg.model,
                input_tokens: tokens.input.unwrap_or(0),
                output_tokens: tokens.output.unwrap_or(0),
                cache_read_tokens: tokens.cached.unwrap_or(0),
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: tokens.thoughts.unwrap_or(0),
                cost_usd: None,
                message_id: None,
                request_id: None,
                session_id: session_id.clone(),
            })
        })
        .collect();

    Ok(entries)
}

fn parse_chat_jsonl(path: &Path) -> Result<Vec<Record>> {
    let file = fs::File::open(path).map_err(TokemonError::Io)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let fallback_session_id = timestamp::extract_session_id(path);
    let mut entries = Vec::new();
    let mut line = String::with_capacity(4096);

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => continue,
            Err(e) => return Err(TokemonError::Io(e)),
        }

        if !(line.contains("\"usageMetadata\"")
            || line.contains("\"tokens\"")
            || line.contains("\"usage\""))
        {
            continue;
        }

        let Ok(parsed) = serde_json::from_str::<QwenChatLine>(&line) else {
            continue;
        };

        if let Some(t) = parsed.line_type.as_deref() {
            if !(t.eq_ignore_ascii_case("assistant") || t.eq_ignore_ascii_case("model")) {
                continue;
            }
        }

        let Some(timestamp) = parsed
            .timestamp
            .as_deref()
            .and_then(timestamp::parse_timestamp)
        else {
            continue;
        };

        let (
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            thinking_tokens,
        ) = if let Some(um) = parsed.usage_metadata {
            let cached = um.cached_content_token_count.unwrap_or(0);
            let prompt = um.prompt_token_count.unwrap_or(0);
            (
                prompt.saturating_sub(cached),
                um.candidates_token_count.unwrap_or(0),
                cached,
                0,
                um.thoughts_token_count.unwrap_or(0),
            )
        } else if let Some(t) = parsed.tokens {
            (
                t.input.unwrap_or(0),
                t.output.unwrap_or(0),
                t.cached.unwrap_or(0),
                0,
                t.thoughts.unwrap_or(0),
            )
        } else if let Some(u) = parsed.usage {
            (
                u.input_tokens.unwrap_or(0),
                u.output_tokens.unwrap_or(0),
                u.cache_read_tokens.or(u.cached_tokens).unwrap_or(0),
                u.cache_creation_tokens.unwrap_or(0),
                u.reasoning_tokens.unwrap_or(0),
            )
        } else {
            continue;
        };

        if input_tokens == 0
            && output_tokens == 0
            && cache_read_tokens == 0
            && cache_creation_tokens == 0
            && thinking_tokens == 0
        {
            continue;
        }

        let model = parsed
            .model
            .or_else(|| parsed.message.and_then(|m| m.model));

        entries.push(Record {
            timestamp,
            provider: Cow::Borrowed("qwen"),
            model,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            cache_creation_1h_tokens: 0,
            thinking_tokens,
            cost_usd: None,
            message_id: parsed.uuid,
            request_id: None,
            session_id: parsed.session_id.or_else(|| fallback_session_id.clone()),
        });
    }

    Ok(entries)
}

impl super::Source for QwenSource {
    fn name(&self) -> &'static str {
        "qwen"
    }

    fn display_name(&self) -> &'static str {
        "Qwen Code"
    }

    fn data_dir(&self) -> PathBuf {
        self.base_dir.clone()
    }

    fn discover_files(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();

        // Structure 1: tmp/{project}/session.json
        let tmp_dir = self.base_dir.join("tmp");
        if let Ok(projects) = fs::read_dir(&tmp_dir) {
            for entry in projects.filter_map(std::result::Result::ok) {
                let path = entry.path();
                if path.is_dir() {
                    let session_file = path.join("session.json");
                    if session_file.is_file() {
                        files.push(session_file);
                    }
                }
            }
        }

        // Structure 2: projects/{project}/chats/*.jsonl
        let projects_dir = self.base_dir.join("projects");
        if let Ok(projects) = fs::read_dir(&projects_dir) {
            for entry in projects.filter_map(std::result::Result::ok) {
                let path = entry.path();
                if path.is_dir() {
                    let chats_dir = path.join("chats");
                    if chats_dir.is_dir() {
                        files.extend(super::discover::collect_by_ext(&chats_dir, "jsonl"));
                    }
                }
            }
        }

        files.sort();
        files
    }

    fn parse_file(&self, path: &Path) -> Result<Vec<Record>> {
        if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            parse_chat_jsonl(path)
        } else {
            parse_session_json(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    #[test]
    fn discovers_and_parses_both_tmp_session_json_and_projects_chats_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();

        let tmp_proj = base.join("tmp/my-proj");
        fs::create_dir_all(&tmp_proj).unwrap();
        let json_path = tmp_proj.join("session.json");
        fs::write(
            &json_path,
            r#"{
                "messages": [
                    {
                        "type": "assistant",
                        "model": "qwen3-coder",
                        "timestamp": "2026-04-01T10:00:00Z",
                        "tokens": { "input": 100, "output": 50, "cached": 25, "thoughts": 10 }
                    }
                ]
            }"#,
        )
        .unwrap();

        let chats_dir = base.join("projects/repo-a/chats");
        fs::create_dir_all(&chats_dir).unwrap();
        let jsonl_path = chats_dir.join("sess-jsonl-1.jsonl");
        fs::write(
            &jsonl_path,
            concat!(
                r#"{"uuid":"u1","sessionId":"sess-jsonl-1","type":"user","timestamp":"2026-04-02T09:00:00Z"}"#,
                "\n",
                r#"{"uuid":"u2","sessionId":"sess-jsonl-1","type":"assistant","timestamp":"2026-04-02T09:00:05Z","model":"qwen3-coder-plus","usageMetadata":{"promptTokenCount":1250,"candidatesTokenCount":140,"cachedContentTokenCount":850,"thoughtsTokenCount":320}}"#,
                "\n"
            ),
        )
        .unwrap();

        let src = QwenSource {
            base_dir: base.to_path_buf(),
        };
        let files = src.discover_files();
        assert_eq!(files, vec![jsonl_path.clone(), json_path.clone()]);

        let json_records = src.parse_file(&json_path).unwrap();
        assert_eq!(json_records.len(), 1);
        assert_eq!(json_records[0].session_id.as_deref(), Some("my-proj"));
        assert_eq!(json_records[0].input_tokens, 100);
        assert_eq!(json_records[0].cache_read_tokens, 25);

        let jsonl_records = src.parse_file(&jsonl_path).unwrap();
        assert_eq!(jsonl_records.len(), 1);
        assert_eq!(jsonl_records[0].model.as_deref(), Some("qwen3-coder-plus"));
        assert_eq!(jsonl_records[0].input_tokens, 400); // 1250 - 850 cached
        assert_eq!(jsonl_records[0].output_tokens, 140);
        assert_eq!(jsonl_records[0].cache_read_tokens, 850);
        assert_eq!(jsonl_records[0].thinking_tokens, 320);
        assert_eq!(jsonl_records[0].message_id.as_deref(), Some("u2"));
        assert_eq!(jsonl_records[0].session_id.as_deref(), Some("sess-jsonl-1"));
    }
}
