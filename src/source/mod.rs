pub mod amp;
pub mod antigravity;
pub mod claude_code;
pub mod cline;
pub mod cline_format;
pub mod codex;
pub mod continue_dev;
pub mod copilot;
pub mod cursor;
pub mod custom;
pub mod discover;
pub mod droid;
pub mod gemini;
pub mod hermes;
pub mod json_session_source;
pub mod jsonl_source;
pub mod kilo_code;
pub mod kimi;
pub mod muse_code;
pub mod openclaw;
pub mod opencode;
pub mod pi_agent;
pub mod piebald;
pub mod qwen;
pub mod roo_code;
pub(super) mod sqlite;

use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::dedup;
use crate::error::Result;
use crate::types::Record;

pub trait Source: Send + Sync {
    /// Short identifier: "claude-code", "codex", "gemini"
    fn name(&self) -> &'static str;

    /// Human-readable: "Claude Code", "Codex CLI", "Gemini CLI"
    fn display_name(&self) -> &'static str;

    /// Get the absolute path to the base data directory
    fn data_dir(&self) -> PathBuf;

    /// Directories to watch for live file-change events.
    /// Multi-root sources override this to watch every configured root.
    fn watch_dirs(&self) -> Vec<PathBuf> {
        vec![self.data_dir()]
    }

    /// Environment variable names that override or extend this source's probed paths.
    fn env_overrides(&self) -> &'static [&'static str] {
        &[]
    }

    /// Return all data files for this provider on this machine
    fn discover_files(&self) -> Vec<PathBuf>;

    /// Parse one file into usage entries
    fn parse_file(&self, path: &Path) -> Result<Vec<Record>>;

    /// Version of this source's parsing logic.
    ///
    /// Cached records are only re-parsed when their source file changes. Bump
    /// this when a parser change alters its output for files that have not
    /// changed (for example, a newly extracted field), so records cached by an
    /// older release are rebuilt on the next run.
    fn parser_version(&self) -> u32 {
        1
    }

    /// Parse all files in parallel with dedup.
    ///
    /// Handles individual file errors by logging a warning and continuing.
    /// Returns a `Result` only for fatal, unrecoverable errors (none currently
    /// implemented by the default).
    fn parse_all(&self) -> Result<Vec<Record>> {
        let files = self.discover_files();
        let all: Vec<Record> = files
            .par_iter()
            .flat_map(|f| {
                self.parse_file(f).unwrap_or_else(|e| {
                    eprintln!("[tokemon] Warning: failed to parse {}: {}", f.display(), e);
                    Vec::new()
                })
            })
            .collect();
        Ok(dedup::deduplicate(all))
    }
}

pub struct SourceSet {
    providers: Vec<Box<dyn Source>>,
}

impl Default for SourceSet {
    fn default() -> Self {
        Self::new()
    }
}

impl SourceSet {
    pub fn new() -> Self {
        let mut providers: Vec<Box<dyn Source>> = vec![
            Box::new(claude_code::ClaudeCodeSource::new()),
            Box::new(codex::CodexSource::new()),
            Box::new(gemini::GeminiSource::new()),
            Box::new(antigravity::AntigravitySource::new()),
            Box::new(opencode::OpenCodeSource::new()),
            Box::new(amp::AmpSource::new()),
            Box::new(cline::ClineSource::new()),
            Box::new(roo_code::RooCodeSource::new()),
            Box::new(kilo_code::KiloCodeSource::new()),
            Box::new(copilot::CopilotSource::new()),
            Box::new(continue_dev::ContinueSource::new()),
            Box::new(pi_agent::PiAgentSource::new()),
            Box::new(kimi::KimiSource::new()),
            Box::new(droid::DroidSource::new()),
            Box::new(openclaw::OpenClawSource::new()),
            Box::new(qwen::QwenSource::new()),
            Box::new(piebald::PiebaldSource::new()),
            Box::new(cursor::CursorSource::new()),
            Box::new(hermes::HermesSource::new()),
            Box::new(muse_code::MuseCodeSource::new()),
        ];
        providers.extend(
            custom::CustomSource::load_configured()
                .into_iter()
                .map(|source| Box::new(source) as Box<dyn Source>),
        );
        Self { providers }
    }

    #[allow(dead_code)]
    pub fn available(&self) -> Vec<&dyn Source> {
        self.providers
            .iter()
            .filter(|p| !p.discover_files().is_empty())
            .map(std::convert::AsRef::as_ref)
            .collect()
    }

    /// Discover files for every registered provider in a single pass, returning
    /// only providers that have at least one discovered file.
    #[must_use]
    pub fn discover_all(&self) -> Vec<(&dyn Source, Vec<PathBuf>)> {
        self.providers
            .iter()
            .filter_map(|p| {
                let files = p.discover_files();
                (!files.is_empty()).then_some((p.as_ref(), files))
            })
            .collect()
    }

    pub fn all(&self) -> Vec<&dyn Source> {
        self.providers
            .iter()
            .map(std::convert::AsRef::as_ref)
            .collect()
    }

    pub fn get(&self, name: &str) -> Option<&dyn Source> {
        self.providers
            .iter()
            .find(|p| p.name() == name)
            .map(std::convert::AsRef::as_ref)
    }
}
