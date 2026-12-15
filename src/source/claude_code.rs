use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Result, TokemonError};
use crate::paths;
use crate::timestamp;
use crate::types::Record;

const ENV_CLAUDE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";

pub struct ClaudeCodeSource {
    base_dirs: Vec<PathBuf>,
}

impl Default for ClaudeCodeSource {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeCodeSource {
    pub fn new() -> Self {
        let env_dir = std::env::var_os(ENV_CLAUDE_CONFIG_DIR);
        Self {
            base_dirs: resolve_base_dirs(env_dir.as_deref(), &paths::home_dir()),
        }
    }
}

/// Split `CLAUDE_CONFIG_DIR` supporting both OS path separators (`:` / `;`)
/// and comma-separated lists.
#[must_use]
pub(crate) fn split_claude_config_dirs(raw: &OsStr) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::env::split_paths(raw) {
        if let Some(s) = entry.to_str() {
            if s.contains(',') {
                for part in s.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        out.push(PathBuf::from(trimmed));
                    }
                }
                continue;
            }
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(PathBuf::from(trimmed));
            }
        } else if !entry.as_os_str().is_empty() {
            out.push(entry);
        }
    }
    out
}

/// Canonicalize `path` when possible so symlinked locations (e.g. `~/.config/claude -> ~/.claude`
/// or `/var` vs `/private/var`) deduplicate cleanly.
#[must_use]
pub(crate) fn canonical_or_original(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[must_use]
fn resolve_base_dirs(claude_config_dir: Option<&OsStr>, home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(3);
    let mut seen_canonical: HashSet<PathBuf> = HashSet::with_capacity(3);
    let mut push_unique = |path: PathBuf| {
        let key = canonical_or_original(&path);
        if seen_canonical.insert(key) {
            dirs.push(path);
        }
    };

    push_unique(home.join(".claude/projects"));
    push_unique(home.join(".config/claude/projects"));

    if let Some(raw) = claude_config_dir {
        for dir in split_claude_config_dirs(raw) {
            push_unique(dir.join("projects"));
        }
    }

    dirs
}

#[derive(Deserialize)]
struct ClaudeLine {
    #[serde(rename = "type")]
    line_type: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    #[serde(rename = "isApiErrorMessage")]
    is_api_error_message: Option<bool>,
    message: Option<ClaudeMessage>,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    model: Option<String>,
    id: Option<String>,
    usage: Option<ClaudeUsage>,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation: Option<ClaudeCacheCreation>,
}

#[derive(Deserialize)]
struct ClaudeCacheCreation {
    ephemeral_5m_input_tokens: Option<u64>,
    ephemeral_1h_input_tokens: Option<u64>,
}

enum ParsedClaudeLine {
    Skip,
    Malformed,
    Record(Record),
}

fn parse_claude_line(line: &str, session_id: Option<&str>) -> ParsedClaudeLine {
    if !line.contains("\"assistant\"") {
        return ParsedClaudeLine::Skip;
    }

    let Ok(parsed) = serde_json::from_str::<ClaudeLine>(line) else {
        return ParsedClaudeLine::Malformed;
    };

    if parsed.line_type.as_deref() != Some("assistant") || parsed.is_api_error_message == Some(true)
    {
        return ParsedClaudeLine::Skip;
    }
    let Some(message) = parsed.message else {
        return ParsedClaudeLine::Skip;
    };
    if message.model.as_deref() == Some("<synthetic>") {
        return ParsedClaudeLine::Skip;
    }
    let Some(usage) = message.usage else {
        return ParsedClaudeLine::Skip;
    };
    let Some(timestamp) = parsed
        .timestamp
        .as_deref()
        .and_then(timestamp::parse_timestamp)
    else {
        return ParsedClaudeLine::Skip;
    };

    let flat_cache_creation = usage.cache_creation_input_tokens.unwrap_or(0);
    let (cache_creation_tokens, cache_creation_1h_tokens) = match usage.cache_creation {
        Some(cc) => match (cc.ephemeral_5m_input_tokens, cc.ephemeral_1h_input_tokens) {
            (Some(m5), Some(m1h)) => {
                let sum = m5.saturating_add(m1h);
                let remainder = flat_cache_creation.saturating_sub(sum);
                (m5.saturating_add(remainder), m1h)
            }
            (Some(m5), None) => (m5, flat_cache_creation.saturating_sub(m5)),
            (None, Some(m1h)) => (flat_cache_creation.saturating_sub(m1h), m1h),
            (None, None) => (flat_cache_creation, 0),
        },
        None => (flat_cache_creation, 0),
    };

    // Detect Vertex AI from message ID prefix
    let model = match message.model {
        Some(m)
            if message
                .id
                .as_deref()
                .is_some_and(|id| id.starts_with("msg_vrtx_")) =>
        {
            Some(format!("vertexai.{m}"))
        }
        other => other,
    };

    ParsedClaudeLine::Record(Record {
        timestamp,
        provider: Cow::Borrowed("claude-code"),
        model,
        input_tokens: usage.input_tokens.unwrap_or(0),
        output_tokens: usage.output_tokens.unwrap_or(0),
        cache_read_tokens: usage.cache_read_input_tokens.unwrap_or(0),
        cache_creation_tokens,
        cache_creation_1h_tokens,
        thinking_tokens: 0,
        cost_usd: None,
        message_id: message.id,
        request_id: parsed.request_id,
        session_id: session_id.map(str::to_owned),
    })
}

impl super::Source for ClaudeCodeSource {
    fn name(&self) -> &'static str {
        "claude-code"
    }

    fn parser_version(&self) -> u32 {
        2
    }

    fn display_name(&self) -> &'static str {
        "Claude Code"
    }

    fn data_dir(&self) -> PathBuf {
        self.base_dirs
            .iter()
            .find(|dir| dir.exists())
            .cloned()
            .or_else(|| self.base_dirs.first().cloned())
            .unwrap_or_else(|| paths::home_dir().join(".claude/projects"))
    }

    fn watch_dirs(&self) -> Vec<PathBuf> {
        self.base_dirs.clone()
    }

    fn env_overrides(&self) -> &'static [&'static str] {
        &[ENV_CLAUDE_CONFIG_DIR]
    }

    fn discover_files(&self) -> Vec<PathBuf> {
        // Structure: projects/{project}/{uuid}.jsonl        (session transcripts)
        //            projects/{project}/{uuid}/subagents/agent-{id}.jsonl
        let mut files = Vec::new();
        let mut seen_canonical: HashSet<PathBuf> = HashSet::new();
        let mut push_unique = |path: PathBuf| {
            let key = canonical_or_original(&path);
            if seen_canonical.insert(key) {
                files.push(path);
            }
        };

        for base_dir in &self.base_dirs {
            let Ok(projects) = fs::read_dir(base_dir) else {
                continue;
            };
            for project in projects.filter_map(std::result::Result::ok) {
                let project_path = project.path();
                if !project_path.is_dir() {
                    continue;
                }
                let Ok(entries) = fs::read_dir(&project_path) else {
                    continue;
                };
                for entry in entries.filter_map(std::result::Result::ok) {
                    let path = entry.path();
                    if path.is_file() && path.extension().is_some_and(|e| e == "jsonl") {
                        push_unique(path);
                    } else if path.is_dir() {
                        // Check for subagents/ directory inside session UUID dirs
                        let subagents = path.join("subagents");
                        if subagents.is_dir() {
                            for sub_file in super::discover::collect_by_ext(&subagents, "jsonl") {
                                push_unique(sub_file);
                            }
                        }
                    }
                }
            }
        }
        files
    }

    fn parse_file(&self, path: &Path) -> Result<Vec<Record>> {
        let file = fs::File::open(path).map_err(TokemonError::Io)?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let session_id = timestamp::extract_session_id(path);

        let mut io_errors = 0u64;
        let mut json_errors = 0u64;
        let mut entries = Vec::new();
        let mut line = String::with_capacity(4096);

        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    if io_errors == 0 {
                        eprintln!(
                            "[tokemon] Warning: I/O error reading {}: {}",
                            path.display(),
                            e
                        );
                    }
                    io_errors += 1;
                    if e.kind() == std::io::ErrorKind::InvalidData {
                        continue;
                    }
                    break;
                }
            }

            match parse_claude_line(&line, session_id.as_deref()) {
                ParsedClaudeLine::Skip => {}
                ParsedClaudeLine::Malformed => json_errors += 1,
                ParsedClaudeLine::Record(rec) => entries.push(rec),
            }
        }

        if io_errors > 0 {
            eprintln!(
                "[tokemon] Warning: skipped {io_errors} lines in {} due to I/O errors",
                path.display()
            );
        }
        if json_errors > 0 {
            eprintln!(
                "[tokemon] Warning: skipped {json_errors} malformed JSON lines in {}",
                path.display()
            );
        }

        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    #[test]
    fn parser_version_is_2_and_resolves_all_config_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let custom_cfg = home.join("custom-claude");

        let resolved = resolve_base_dirs(Some(custom_cfg.as_os_str()), home);
        assert_eq!(
            resolved,
            vec![
                home.join(".claude/projects"),
                home.join(".config/claude/projects"),
                custom_cfg.join("projects"),
            ]
        );

        let src = ClaudeCodeSource {
            base_dirs: resolved.clone(),
        };
        assert_eq!(src.parser_version(), 2);
        assert_eq!(src.watch_dirs(), resolved);

        for sub in &resolved {
            let proj = sub.join("proj-a");
            fs::create_dir_all(&proj).unwrap();
            fs::write(proj.join("s1.jsonl"), "").unwrap();
        }
        assert_eq!(src.discover_files().len(), 3);
    }

    #[test]
    fn skips_api_error_messages_and_splits_5m_1h_cache_creation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sess.jsonl");
        fs::write(
            &path,
            concat!(
                r#"{"type":"assistant","timestamp":"2026-04-01T10:00:00Z","isApiErrorMessage":true,"requestId":"req_err","message":{"id":"msg_err","model":"claude-opus-4-6","usage":{"input_tokens":500,"output_tokens":10}}}"#,
                "\n",
                r#"{"type":"assistant","timestamp":"2026-04-01T10:01:00Z","requestId":"req_split","message":{"id":"msg_split","model":"claude-opus-4-6","usage":{"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":400,"cache_creation_input_tokens":1500,"cache_creation":{"ephemeral_5m_input_tokens":500,"ephemeral_1h_input_tokens":1000}}}}"#,
                "\n",
                r#"{"type":"assistant","timestamp":"2026-04-01T10:02:00Z","requestId":"req_flat","message":{"id":"msg_flat","model":"claude-opus-4-6","usage":{"input_tokens":20,"output_tokens":10,"cache_creation_input_tokens":300}}}"#,
                "\n"
            ),
        )
        .unwrap();

        let src = ClaudeCodeSource::new();
        let records = src.parse_file(&path).unwrap();
        assert_eq!(records.len(), 2);

        assert_eq!(records[0].request_id.as_deref(), Some("req_split"));
        assert_eq!(records[0].cache_creation_tokens, 500);
        assert_eq!(records[0].cache_creation_1h_tokens, 1000);
        assert_eq!(records[0].total_tokens(), 100 + 50 + 400 + 500 + 1000);

        assert_eq!(records[1].request_id.as_deref(), Some("req_flat"));
        assert_eq!(records[1].cache_creation_tokens, 300);
        assert_eq!(records[1].cache_creation_1h_tokens, 0);
    }

    #[test]
    fn cache_creation_split_handles_all_combinations_without_dropping_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache_combos.jsonl");
        fs::write(
            &path,
            concat!(
                // (Some(5m), None) -> remainder goes to 1h
                r#"{"type":"assistant","timestamp":"2026-04-01T10:00:00Z","requestId":"r1","message":{"id":"m1","model":"claude-opus-4-6","usage":{"input_tokens":10,"output_tokens":5,"cache_creation_input_tokens":1500,"cache_creation":{"ephemeral_5m_input_tokens":500}}}}"#,
                "\n",
                // (None, Some(1h)) -> remainder goes to 5m
                r#"{"type":"assistant","timestamp":"2026-04-01T10:01:00Z","requestId":"r2","message":{"id":"m2","model":"claude-opus-4-6","usage":{"input_tokens":10,"output_tokens":5,"cache_creation_input_tokens":1500,"cache_creation":{"ephemeral_1h_input_tokens":1000}}}}"#,
                "\n",
                // (Some(5m), Some(1h)) with positive remainder -> remainder folded into 5m
                r#"{"type":"assistant","timestamp":"2026-04-01T10:02:00Z","requestId":"r3","message":{"id":"m3","model":"claude-opus-4-6","usage":{"input_tokens":10,"output_tokens":5,"cache_creation_input_tokens":1800,"cache_creation":{"ephemeral_5m_input_tokens":500,"ephemeral_1h_input_tokens":1000}}}}"#,
                "\n",
                // (None, None) -> flat goes to 5m
                r#"{"type":"assistant","timestamp":"2026-04-01T10:03:00Z","requestId":"r4","message":{"id":"m4","model":"claude-opus-4-6","usage":{"input_tokens":10,"output_tokens":5,"cache_creation_input_tokens":750,"cache_creation":{}}}}"#,
                "\n"
            ),
        )
        .unwrap();

        let src = ClaudeCodeSource::new();
        let records = src.parse_file(&path).unwrap();
        assert_eq!(records.len(), 4);

        assert_eq!(records[0].cache_creation_tokens, 500);
        assert_eq!(records[0].cache_creation_1h_tokens, 1000);

        assert_eq!(records[1].cache_creation_tokens, 500);
        assert_eq!(records[1].cache_creation_1h_tokens, 1000);

        assert_eq!(records[2].cache_creation_tokens, 800);
        assert_eq!(records[2].cache_creation_1h_tokens, 1000);

        assert_eq!(records[3].cache_creation_tokens, 750);
        assert_eq!(records[3].cache_creation_1h_tokens, 0);
    }

    #[test]
    fn claude_config_dir_supports_comma_and_path_separator_lists() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let d1 = home.join("claude-a");
        let d2 = home.join("claude-b");
        let comma_raw = format!("{}, {}", d1.display(), d2.display());

        let resolved = resolve_base_dirs(Some(OsStr::new(&comma_raw)), home);
        assert!(resolved.contains(&d1.join("projects")));
        assert!(resolved.contains(&d2.join("projects")));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_config_dirs_and_files_are_deduplicated_canonically() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let real_claude = home.join(".claude");
        let proj = real_claude.join("projects/proj-a");
        fs::create_dir_all(&proj).unwrap();
        fs::write(proj.join("s1.jsonl"), "").unwrap();

        // Symlink ~/.config/claude -> ~/.claude
        let config_dir = home.join(".config");
        fs::create_dir_all(&config_dir).unwrap();
        std::os::unix::fs::symlink(&real_claude, config_dir.join("claude")).unwrap();

        let resolved = resolve_base_dirs(Some(real_claude.as_os_str()), home);
        assert_eq!(resolved.len(), 1);

        // Even if constructed manually with both symlinked base dirs, discover_files deduplicates
        let src = ClaudeCodeSource {
            base_dirs: vec![
                real_claude.join("projects"),
                config_dir.join("claude/projects"),
            ],
        };
        assert_eq!(src.discover_files().len(), 1);
    }
}
