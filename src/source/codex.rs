use std::borrow::Cow;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Result, TokemonError};
use crate::paths;
use crate::timestamp;
use crate::types::Record;

const ENV_CODEX_HOME: &str = "CODEX_HOME";

pub struct CodexSource {
    codex_home: PathBuf,
}

impl Default for CodexSource {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexSource {
    pub fn new() -> Self {
        let env_home = std::env::var(ENV_CODEX_HOME).ok();
        Self {
            codex_home: resolve_codex_home(env_home.as_deref(), &paths::home_dir()),
        }
    }
}

#[must_use]
fn resolve_codex_home(codex_home_env: Option<&str>, home: &Path) -> PathBuf {
    codex_home_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| home.join(".codex"), PathBuf::from)
}

/// Codex data directory (`CODEX_HOME` or `~/.codex`).
#[must_use]
pub fn codex_home_dir() -> PathBuf {
    let env_home = std::env::var(ENV_CODEX_HOME).ok();
    resolve_codex_home(env_home.as_deref(), &paths::home_dir())
}

#[derive(Deserialize)]
struct CodexLine {
    #[serde(rename = "type")]
    line_type: Option<String>,
    timestamp: Option<String>,
    payload: Option<CodexPayload>,
}

#[derive(Deserialize)]
struct CodexPayload {
    #[serde(rename = "type")]
    payload_type: Option<String>,
    model: Option<String>,
    info: Option<CodexTokenInfo>,
}

#[derive(Deserialize)]
struct CodexTokenInfo {
    last_token_usage: Option<TokenUsage>,
    total_token_usage: Option<TokenUsage>,
}

#[derive(Deserialize)]
struct TokenUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
}

impl super::Source for CodexSource {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn display_name(&self) -> &'static str {
        "Codex CLI"
    }

    fn data_dir(&self) -> PathBuf {
        let sessions = self.codex_home.join("sessions");
        if sessions.exists() {
            return sessions;
        }
        let archived = self.codex_home.join("archived_sessions");
        if archived.exists() {
            return archived;
        }
        sessions
    }

    fn watch_dirs(&self) -> Vec<PathBuf> {
        vec![
            self.codex_home.join("sessions"),
            self.codex_home.join("archived_sessions"),
        ]
    }

    fn env_overrides(&self) -> &'static [&'static str] {
        &[ENV_CODEX_HOME]
    }

    fn discover_files(&self) -> Vec<PathBuf> {
        // Structure: sessions/YYYY/MM/DD/rollout-*.jsonl (depth 4)
        //            archived_sessions/[YYYY/MM/DD/]rollout-*.jsonl
        let mut files = super::discover::walk_by_ext(&self.codex_home.join("sessions"), "jsonl", 4);
        files.extend(super::discover::walk_by_ext(
            &self.codex_home.join("archived_sessions"),
            "jsonl",
            4,
        ));
        files
    }

    fn parse_file(&self, path: &Path) -> Result<Vec<Record>> {
        let file = fs::File::open(path).map_err(TokemonError::Io)?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let mut entries = Vec::new();

        let session_id = timestamp::extract_session_id(path);

        // State machine: track current model from turn_context lines
        let mut current_model: Option<String> = None;
        let mut line = String::with_capacity(4096);

        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => continue,
                Err(_) => break,
            }

            // Pre-filter: skip lines that are neither turn_context nor token_count event_msg
            if !(line.contains("\"turn_context\"")
                || (line.contains("\"event_msg\"") && line.contains("\"token_count\"")))
            {
                continue;
            }

            let Ok(parsed) = serde_json::from_str::<CodexLine>(&line) else {
                continue;
            };

            let Some(line_type) = parsed.line_type.as_deref() else {
                continue;
            };

            match line_type {
                "turn_context" => {
                    if let Some(model) = parsed.payload.and_then(|p| p.model) {
                        current_model = Some(model);
                    }
                }
                "event_msg" => {
                    let Some(payload) = parsed.payload else {
                        continue;
                    };

                    if payload.payload_type.as_deref() != Some("token_count") {
                        continue;
                    }

                    let Some(info) = payload.info else {
                        continue;
                    };

                    // Try last_token_usage first, then total_token_usage
                    let Some(usage) = info.last_token_usage.or(info.total_token_usage) else {
                        continue;
                    };

                    let Some(timestamp) = parsed
                        .timestamp
                        .as_deref()
                        .and_then(timestamp::parse_timestamp)
                    else {
                        continue;
                    };

                    let raw_input = usage.input_tokens.unwrap_or(0);
                    let cached = usage.cached_input_tokens.unwrap_or(0);
                    // Codex input_tokens includes cached tokens
                    let actual_input = if cached > raw_input {
                        eprintln!(
                            "[tokemon] Warning: cached tokens ({}) > input tokens ({}) in {}",
                            cached,
                            raw_input,
                            path.display()
                        );
                        0
                    } else {
                        raw_input - cached
                    };

                    entries.push(Record {
                        timestamp,
                        provider: Cow::Borrowed("codex"),
                        model: current_model.clone(),
                        input_tokens: actual_input,
                        output_tokens: usage.output_tokens.unwrap_or(0),
                        cache_read_tokens: cached,
                        cache_creation_tokens: 0,
                        cache_creation_1h_tokens: 0,
                        thinking_tokens: 0,
                        cost_usd: None,
                        message_id: None,
                        request_id: None,
                        session_id: session_id.clone(),
                    });
                }
                _ => {}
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
    fn resolves_codex_home_and_discovers_sessions_and_archived_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let custom_codex = home.join("custom-codex");

        assert_eq!(resolve_codex_home(None, home), home.join(".codex"));
        assert_eq!(
            resolve_codex_home(Some(custom_codex.to_str().unwrap()), home),
            custom_codex
        );

        let active_dir = custom_codex.join("sessions/2026/04/01");
        let archived_dir = custom_codex.join("archived_sessions");
        fs::create_dir_all(&active_dir).unwrap();
        fs::create_dir_all(&archived_dir).unwrap();
        fs::write(active_dir.join("rollout-active.jsonl"), "").unwrap();
        fs::write(archived_dir.join("rollout-archived.jsonl"), "").unwrap();

        let src = CodexSource {
            codex_home: custom_codex.clone(),
        };
        assert_eq!(
            src.watch_dirs(),
            vec![
                custom_codex.join("sessions"),
                custom_codex.join("archived_sessions"),
            ]
        );
        let mut files = src.discover_files();
        files.sort();
        assert_eq!(files.len(), 2);
    }
}
