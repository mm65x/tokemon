use std::borrow::Cow;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Result, TokemonError};
use crate::paths;
use crate::timestamp;
use crate::types::Record;

const ENV_XDG_DATA_HOME: &str = "XDG_DATA_HOME";
const ENV_TOKEMON_HOME: &str = "TOKEMON_HOME";

/// Reads usage records from Meta Muse Code JSONL session logs.
///
/// Logs live at `~/.local/share/muse/sessions/YYYY/MM/DD/<session-id>/session.jsonl`
/// (or under `$XDG_DATA_HOME/muse/sessions`), with nested subagent transcripts
/// under `.../subagent/<child-id>/session.jsonl`.
pub struct MuseCodeSource {
    base_dir: PathBuf,
}

impl Default for MuseCodeSource {
    fn default() -> Self {
        Self::new()
    }
}

impl MuseCodeSource {
    pub fn new() -> Self {
        let xdg = std::env::var(ENV_XDG_DATA_HOME).ok();
        let tokemon_home = std::env::var(ENV_TOKEMON_HOME).ok();
        Self {
            base_dir: resolve_base_dir(xdg.as_deref(), tokemon_home.as_deref()),
        }
    }
}

#[must_use]
fn resolve_base_dir(xdg_data_home: Option<&str>, tokemon_home: Option<&str>) -> PathBuf {
    if tokemon_home.is_none_or(|s| s.trim().is_empty()) {
        if let Some(xdg) = xdg_data_home.map(str::trim).filter(|s| !s.is_empty()) {
            return PathBuf::from(xdg).join("muse/sessions");
        }
    }
    paths::home_dir().join(".local/share/muse/sessions")
}

#[derive(Deserialize)]
struct MuseEnvelope {
    sequence: Option<u64>,
    recorded_at: Option<String>,
    timestamp: Option<String>,
    payload: Option<MusePayload>,
}

#[derive(Deserialize)]
struct MusePayload {
    run_id: Option<String>,
    event: Option<MuseEvent>,
}

#[derive(Deserialize)]
struct MuseEvent {
    kind: Option<String>,
    model: Option<String>,
    response_id: Option<String>,
    timestamp: Option<String>,
    usage: Option<MuseUsage>,
}

#[derive(Deserialize)]
struct MuseUsage {
    #[serde(alias = "prompt_tokens")]
    input_tokens: Option<u64>,
    #[serde(alias = "completion_tokens")]
    output_tokens: Option<u64>,
    #[serde(alias = "cached_tokens", alias = "cached_input_tokens")]
    cache_read_tokens: Option<u64>,
    #[serde(alias = "cache_creation_tokens")]
    cache_write_tokens: Option<u64>,
    #[serde(alias = "thinking_tokens")]
    reasoning_tokens: Option<u64>,
}

/// Extract the `<session-id>` parent directory for `.../session.jsonl` files,
/// distinguishing main sessions from nested `subagent/<child-id>/session.jsonl`.
#[must_use]
fn extract_session_id(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    if stem == "session" {
        path.parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
    } else {
        timestamp::extract_session_id(path)
    }
}

impl super::Source for MuseCodeSource {
    fn name(&self) -> &'static str {
        "muse-code"
    }

    fn display_name(&self) -> &'static str {
        "Muse Code"
    }

    fn data_dir(&self) -> PathBuf {
        self.base_dir.clone()
    }

    fn env_overrides(&self) -> &'static [&'static str] {
        &[ENV_XDG_DATA_HOME]
    }

    fn discover_files(&self) -> Vec<PathBuf> {
        // Structure: sessions/YYYY/MM/DD/<uuid>/session.jsonl (depth 5)
        // and nested subagent/<child>/session.jsonl (depth 7).
        super::discover::walk_by_ext(&self.base_dir, "jsonl", 8)
    }

    fn parse_file(&self, path: &Path) -> Result<Vec<Record>> {
        let file = fs::File::open(path).map_err(TokemonError::Io)?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let session_id = extract_session_id(path);
        let mut entries = Vec::new();
        let mut line = String::with_capacity(4096);

        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => continue,
                Err(_) => break,
            }

            if !line.contains("\"model_completed\"") {
                continue;
            }

            let Ok(parsed) = serde_json::from_str::<MuseEnvelope>(&line) else {
                continue;
            };
            let Some(payload) = parsed.payload else {
                continue;
            };
            let Some(event) = payload.event else {
                continue;
            };
            if event.kind.as_deref() != Some("model_completed") {
                continue;
            }
            let Some(usage) = event.usage else {
                continue;
            };
            let Some(timestamp) = parsed
                .recorded_at
                .as_deref()
                .or(parsed.timestamp.as_deref())
                .or(event.timestamp.as_deref())
                .and_then(timestamp::parse_timestamp)
            else {
                continue;
            };

            let raw_input = usage.input_tokens.unwrap_or(0);
            let cache_read = usage.cache_read_tokens.unwrap_or(0);
            let cache_write = usage.cache_write_tokens.unwrap_or(0);
            let input_tokens = raw_input.saturating_sub(cache_read);

            let raw_output = usage.output_tokens.unwrap_or(0);
            let reasoning = usage.reasoning_tokens.unwrap_or(0);
            let (output_tokens, thinking_tokens) = if reasoning > 0 && reasoning <= raw_output {
                (raw_output - reasoning, reasoning)
            } else {
                (raw_output, reasoning)
            };

            if input_tokens == 0
                && output_tokens == 0
                && cache_read == 0
                && cache_write == 0
                && thinking_tokens == 0
            {
                continue;
            }

            let message_id = event.response_id.filter(|s| !s.is_empty()).or_else(|| {
                parsed.sequence.map(|seq| match &session_id {
                    Some(sid) => format!("{sid}:{seq}"),
                    None => format!("seq:{seq}"),
                })
            });

            entries.push(Record {
                timestamp,
                provider: Cow::Borrowed("muse-code"),
                model: event.model.filter(|s| !s.is_empty()),
                input_tokens,
                output_tokens,
                cache_read_tokens: cache_read,
                cache_creation_tokens: cache_write,
                cache_creation_1h_tokens: 0,
                thinking_tokens,
                cost_usd: None,
                message_id,
                request_id: payload.run_id.filter(|s| !s.is_empty()),
                session_id: session_id.clone(),
            });
        }

        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dedup;
    use crate::source::Source;

    #[test]
    fn parses_model_completed_events_and_splits_cached_and_reasoning_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let sess_dir = dir.path().join("2026/12/07/sess-uuid-1");
        fs::create_dir_all(&sess_dir).unwrap();
        let file = sess_dir.join("session.jsonl");
        let body = concat!(
            r#"{"sequence":1,"recorded_at":"2026-12-07T10:00:00Z","payload":{"run_id":"run-1","event":{"kind":"user_prompt","text":"hi"}}}"#,
            "\n",
            "not json model_completed\n",
            r#"{"sequence":14,"recorded_at":"2026-12-07T10:00:05Z","payload":{"run_id":"run-1","event":{"kind":"model_completed","model":"muse-spark-1.3","response_id":"resp-1","usage":{"input_tokens":27731,"output_tokens":412,"cache_read_tokens":27121,"cache_write_tokens":200,"reasoning_tokens":300}}}}"#,
            "\n",
            // Duplicate delivery of the same response_id/run_id
            r#"{"sequence":15,"recorded_at":"2026-12-07T10:00:05Z","payload":{"run_id":"run-1","event":{"kind":"model_completed","model":"muse-spark-1.3","response_id":"resp-1","usage":{"input_tokens":27731,"output_tokens":412,"cache_read_tokens":27121,"cache_write_tokens":200,"reasoning_tokens":300}}}}"#,
            "\n",
            // Legacy/alias field names without response_id (falls back to sequence)
            r#"{"sequence":20,"recorded_at":"2026-12-07T10:01:00Z","payload":{"run_id":"run-2","event":{"kind":"model_completed","model":"muse-spark-1.2","usage":{"prompt_tokens":1000,"completion_tokens":100,"cached_tokens":250}}}}"#,
            "\n",
        );
        fs::write(&file, body).unwrap();

        let src = MuseCodeSource {
            base_dir: dir.path().to_path_buf(),
        };
        let records = src.parse_file(&file).unwrap();
        assert_eq!(records.len(), 3);

        assert_eq!(records[0].provider, "muse-code");
        assert_eq!(records[0].model.as_deref(), Some("muse-spark-1.3"));
        assert_eq!(records[0].session_id.as_deref(), Some("sess-uuid-1"));
        assert_eq!(records[0].input_tokens, 27731 - 27121);
        assert_eq!(records[0].cache_read_tokens, 27121);
        assert_eq!(records[0].cache_creation_tokens, 200);
        assert_eq!(records[0].output_tokens, 412 - 300);
        assert_eq!(records[0].thinking_tokens, 300);
        assert_eq!(records[0].total_tokens(), 27731 + 200 + 412);

        let deduped = dedup::deduplicate(records);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[1].message_id.as_deref(), Some("sess-uuid-1:20"));
        assert_eq!(deduped[1].input_tokens, 750);
        assert_eq!(deduped[1].output_tokens, 100);
    }

    #[test]
    fn discovers_main_and_nested_subagent_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let main_dir = dir.path().join("2026/12/07/parent-uuid");
        let sub_dir = main_dir.join("subagent/child-uuid");
        fs::create_dir_all(&sub_dir).unwrap();

        let line = r#"{"sequence":1,"recorded_at":"2026-12-07T12:00:00Z","payload":{"run_id":"r1","event":{"kind":"model_completed","model":"muse-spark-1.3","usage":{"input_tokens":50,"output_tokens":10}}}}"#;
        fs::write(main_dir.join("session.jsonl"), format!("{line}\n")).unwrap();
        fs::write(sub_dir.join("session.jsonl"), format!("{line}\n")).unwrap();

        let src = MuseCodeSource {
            base_dir: dir.path().to_path_buf(),
        };
        let mut files = src.discover_files();
        files.sort();
        assert_eq!(files.len(), 2);

        let r0 = src.parse_file(&files[0]).unwrap();
        let r1 = src.parse_file(&files[1]).unwrap();
        let sessions: Vec<_> = [&r0[0], &r1[0]]
            .into_iter()
            .filter_map(|r| r.session_id.as_deref())
            .collect();
        assert!(sessions.contains(&"parent-uuid"));
        assert!(sessions.contains(&"child-uuid"));
    }

    #[test]
    fn honors_xdg_data_home_when_tokemon_home_unset() {
        let from_xdg = resolve_base_dir(Some("/var/tmp/xdg"), None);
        assert_eq!(from_xdg, PathBuf::from("/var/tmp/xdg/muse/sessions"));

        let from_tokemon = resolve_base_dir(Some("/var/tmp/xdg"), Some("/var/tmp/sandbox"));
        assert_eq!(
            from_tokemon,
            paths::home_dir().join(".local/share/muse/sessions")
        );
    }
}
