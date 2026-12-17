//! Preflight token and cost estimation before launching an agent session.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use tabled::builder::Builder;
use tabled::settings::object::Columns;
use tabled::settings::{Alignment, Modify, Style};

use crate::cli::OutputFormat;
use crate::cost::{CostStatus, PricingEngine, LONG_CONTEXT_THRESHOLD_TOKENS};
use crate::display;
use crate::render::cost_color::CostScale;
use crate::render::helpers::{
    bold, bold_row, dim, format_cost, format_cost_styled_for, format_tokens, format_tokens_styled,
    style_header, use_color, yellow,
};

const DEFAULT_FOLLOWUP_CACHED_RATIO: f64 = 0.80;
const MAX_SCAN_DEPTH: usize = 16;
const MAX_SCAN_FILES: usize = 10_000;
const MAX_INSTRUCTION_WALK_UP: usize = 4;

const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    "__pycache__",
    ".venv",
    "venv",
    ".tox",
    ".cache",
    ".idea",
    ".vscode",
    "vendor",
    ".cargo",
    "coverage",
    ".mypy_cache",
    ".pytest_cache",
];

const BINARY_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tiff", "pdf", "zip", "tar", "gz", "tgz",
    "bz2", "xz", "7z", "woff", "woff2", "ttf", "otf", "eot", "mp3", "mp4", "mov", "avi", "wav",
    "flac", "ogg", "exe", "dll", "so", "dylib", "a", "o", "rlib", "rmeta", "wasm", "pyc", "pyo",
    "class", "jar", "db", "sqlite", "sqlite3", "vscdb", "wal", "shm", "bin", "dat",
];

const INSTRUCTION_FILE_CANDIDATES: &[&str] = &[
    "CLAUDE.md",
    "CLAUDE.local.md",
    ".claude/CLAUDE.md",
    "AGENTS.md",
    "AGENTS.override.md",
    "GEMINI.md",
    ".cursorrules",
    ".github/copilot-instructions.md",
    "COPILOT.md",
    ".windsurfrules",
    ".clinerules",
];

/// Options controlling preflight token and cost estimation.
#[derive(Debug, Clone)]
pub struct EstimateOptions {
    pub paths: Vec<PathBuf>,
    pub prompt: Option<String>,
    pub stdin_text: Option<String>,
    pub model: Option<String>,
    pub turns: u32,
    pub output_tokens: u64,
    pub cached_ratio: Option<f64>,
    pub no_instructions: bool,
    pub no_cost: bool,
    pub offline: bool,
}

impl Default for EstimateOptions {
    fn default() -> Self {
        Self {
            paths: Vec::new(),
            prompt: None,
            stdin_text: None,
            model: None,
            turns: 1,
            output_tokens: 0,
            cached_ratio: None,
            no_instructions: false,
            no_cost: false,
            offline: false,
        }
    }
}

/// Token estimate for a single scanned file (payload or instruction file).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EstimatedFile {
    pub path: String,
    pub bytes: u64,
    pub tokens: u64,
}

/// Breakdown of input sources included in the estimate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EstimateInputBreakdown {
    pub prompt_tokens: u64,
    pub files_tokens: u64,
    pub payload_tokens: u64,
    pub instruction_tokens: u64,
    pub scanned_files: usize,
    pub skipped_binary_files: usize,
    pub truncated_scan: bool,
    pub instruction_files: Vec<EstimatedFile>,
    pub payload_files: Vec<EstimatedFile>,
}

/// Token totals broken down across single-turn, peak, and multi-turn accumulation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EstimateTokenBreakdown {
    pub single_turn_input_tokens: u64,
    pub peak_turn_input_tokens: u64,
    pub total_uncached_input_tokens: u64,
    pub total_cached_input_tokens: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_tokens: u64,
}

/// USD cost breakdown for the estimated workload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EstimateCostBreakdown {
    pub estimated_cost_usd: f64,
    pub uncached_input_cost_usd: f64,
    pub cached_input_cost_usd: f64,
    pub output_cost_usd: f64,
    pub tier1_baseline_cost_usd: f64,
    pub input_rate_per_1m_usd: f64,
    pub output_rate_per_1m_usd: f64,
    pub cache_read_rate_per_1m_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub above_200k_input_rate_per_1m_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub above_200k_output_rate_per_1m_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub above_200k_cache_read_rate_per_1m_usd: Option<f64>,
}

/// Assessment of whether context size crosses the 200k-token tier-2 pricing cliff.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TariffCliffAssessment {
    pub threshold_tokens: u64,
    pub single_turn_crosses: bool,
    pub peak_turn_crosses: bool,
    pub turns_above_threshold: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_turn_above_threshold: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headroom_tokens: Option<u64>,
    pub model_has_tier2_rates: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surcharge_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surcharge_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Structured output emitted by `tokemon estimate`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EstimateReport {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_pricing_key: Option<String>,
    pub pricing_status: String,
    pub turns: u32,
    pub output_tokens_per_turn: u64,
    pub cached_ratio: f64,
    pub instructions_enabled: bool,
    pub inputs: EstimateInputBreakdown,
    pub tokens: EstimateTokenBreakdown,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<EstimateCostBreakdown>,
    pub tariff_cliff: TariffCliffAssessment,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Estimate token count for UTF-8 text using character-class BPE density weights.
///
/// Accounts for code punctuation density and multi-byte UTF-8 (e.g., CJK/emoji)
/// rather than a naive `bytes / 4` division.
#[must_use]
pub fn estimate_tokens_text(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }

    let mut weighted = 0.0_f64;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            weighted += 0.25;
        } else if ch.is_ascii_whitespace() {
            weighted += 0.18;
        } else if ch.is_ascii() {
            weighted += 0.55;
        } else if ch.len_utf8() == 2 {
            weighted += 0.65;
        } else {
            weighted += 1.25;
        }
    }

    let estimated = weighted.ceil() as u64;
    estimated.max(1)
}

/// Estimate token count from raw bytes: uses UTF-8 text estimation when valid,
/// falling back to a `ceil(len / 4)` byte heuristic for non-UTF-8 text payloads.
#[must_use]
pub fn estimate_tokens_bytes(bytes: &[u8]) -> u64 {
    if bytes.is_empty() {
        return 0;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => estimate_tokens_text(text),
        Err(_) => (bytes.len() as u64).div_ceil(4).max(1),
    }
}

/// Compute an estimate report loading pricing from cache/network according to `opts`.
pub fn build_estimate(opts: &EstimateOptions) -> anyhow::Result<EstimateReport> {
    let pricing = if opts.no_cost || opts.model.is_none() {
        None
    } else {
        match PricingEngine::load(opts.offline) {
            Ok(engine) => Some(engine),
            Err(err) => {
                eprintln!("[tokemon] Warning: pricing unavailable: {err}");
                None
            }
        }
    };
    build_estimate_with_engine(opts, pricing.as_ref())
}

struct CollectedInputs {
    prompt_tokens: u64,
    instruction_files: Vec<EstimatedFile>,
    instruction_tokens: u64,
    scan: ScanSummary,
}

fn collect_estimate_inputs(opts: &EstimateOptions) -> anyhow::Result<CollectedInputs> {
    let mut prompt_text_parts = Vec::new();
    if let Some(ref p) = opts.prompt {
        if p != "-" {
            prompt_text_parts.push(p.as_str());
        }
    }
    if let Some(ref stdin_text) = opts.stdin_text {
        prompt_text_parts.push(stdin_text.as_str());
    }
    let combined_prompt = prompt_text_parts.join("\n");
    let prompt_tokens = estimate_tokens_text(&combined_prompt);

    let file_paths_to_scan: Vec<&PathBuf> = opts
        .paths
        .iter()
        .filter(|p| p.as_os_str() != "-" || p.exists())
        .collect();

    if file_paths_to_scan.is_empty() && prompt_text_parts.is_empty() {
        bail!("no input provided: pass file or directory paths, --prompt <TEXT>, or pipe stdin");
    }

    let instruction_paths = if opts.no_instructions {
        BTreeSet::new()
    } else {
        discover_instruction_files(&file_paths_to_scan)
    };

    let mut instruction_files = Vec::new();
    let mut instruction_tokens = 0_u64;
    for path in &instruction_paths {
        if let Some(est) = estimate_single_file(path)? {
            instruction_tokens = instruction_tokens.saturating_add(est.tokens);
            instruction_files.push(est);
        }
    }

    let mut scan = ScanSummary::default();
    let mut visited_files: BTreeSet<PathBuf> = BTreeSet::new();
    for path in &file_paths_to_scan {
        scan_target_path(path, &instruction_paths, &mut visited_files, &mut scan)?;
    }
    scan.payload_files.sort_by(|a, b| a.path.cmp(&b.path));

    Ok(CollectedInputs {
        prompt_tokens,
        instruction_files,
        instruction_tokens,
        scan,
    })
}

/// Compute an estimate report using an optional caller-supplied [`PricingEngine`].
pub fn build_estimate_with_engine(
    opts: &EstimateOptions,
    engine: Option<&PricingEngine>,
) -> anyhow::Result<EstimateReport> {
    validate_options(opts)?;
    let collected = collect_estimate_inputs(opts)?;

    let payload_tokens = collected
        .prompt_tokens
        .saturating_add(collected.scan.files_tokens);
    let base_input_tokens = payload_tokens.saturating_add(collected.instruction_tokens);

    let effective_cached_ratio = match opts.cached_ratio {
        Some(ratio) => ratio,
        None if opts.turns > 1 => DEFAULT_FOLLOWUP_CACHED_RATIO,
        None => 0.0,
    };

    let turn_inputs = simulate_turns(
        base_input_tokens,
        opts.turns,
        opts.output_tokens,
        effective_cached_ratio,
        opts.cached_ratio.is_some(),
    );

    let single_turn_input_tokens = base_input_tokens;
    let peak_turn_input_tokens = turn_inputs
        .iter()
        .map(|t| t.total_input())
        .max()
        .unwrap_or(0);
    let total_uncached_input_tokens: u64 = turn_inputs.iter().map(|t| t.uncached_input).sum();
    let total_cached_input_tokens: u64 = turn_inputs.iter().map(|t| t.cached_input).sum();
    let total_input_tokens = total_uncached_input_tokens.saturating_add(total_cached_input_tokens);
    let total_output_tokens = u64::from(opts.turns).saturating_mul(opts.output_tokens);
    let total_tokens = total_input_tokens.saturating_add(total_output_tokens);

    let mut warnings = Vec::new();
    if collected.scan.truncated {
        warnings.push(format!(
            "Directory scan reached the {MAX_SCAN_FILES}-file safety limit; remaining files were omitted."
        ));
    }
    if collected.scan.skipped_binary_files > 0 {
        warnings.push(format!(
            "Skipped {} binary or unreadable non-UTF-8 file(s).",
            collected.scan.skipped_binary_files
        ));
    }

    let normalized_model = opts.model.as_deref().map(display::normalize_model);
    let (pricing_status, matched_pricing_key, cost, mut tariff_cliff) = evaluate_pricing_and_cliff(
        opts,
        engine,
        &turn_inputs,
        single_turn_input_tokens,
        peak_turn_input_tokens,
        &mut warnings,
    );

    if let Some(ref cliff_warning) = tariff_cliff.warning {
        warnings.push(cliff_warning.clone());
    } else if tariff_cliff.peak_turn_crosses {
        let msg = format!(
            "Context crosses {}-token threshold (peak {} tokens across {}/{} turn(s)); verify tier-2 pricing.",
            LONG_CONTEXT_THRESHOLD_TOKENS,
            format_tokens(peak_turn_input_tokens),
            tariff_cliff.turns_above_threshold,
            opts.turns
        );
        tariff_cliff.warning = Some(msg.clone());
        warnings.push(msg);
    }

    Ok(EstimateReport {
        schema_version: 1,
        model: opts.model.clone(),
        normalized_model,
        matched_pricing_key,
        pricing_status,
        turns: opts.turns,
        output_tokens_per_turn: opts.output_tokens,
        cached_ratio: effective_cached_ratio,
        instructions_enabled: !opts.no_instructions,
        inputs: EstimateInputBreakdown {
            prompt_tokens: collected.prompt_tokens,
            files_tokens: collected.scan.files_tokens,
            payload_tokens,
            instruction_tokens: collected.instruction_tokens,
            scanned_files: collected.scan.scanned_files,
            skipped_binary_files: collected.scan.skipped_binary_files,
            truncated_scan: collected.scan.truncated,
            instruction_files: collected.instruction_files,
            payload_files: collected.scan.payload_files,
        },
        tokens: EstimateTokenBreakdown {
            single_turn_input_tokens,
            peak_turn_input_tokens,
            total_uncached_input_tokens,
            total_cached_input_tokens,
            total_input_tokens,
            total_output_tokens,
            total_tokens,
        },
        cost,
        tariff_cliff,
        warnings,
    })
}

fn validate_options(opts: &EstimateOptions) -> anyhow::Result<()> {
    if opts.turns == 0 {
        bail!("--turns must be at least 1");
    }
    if let Some(ratio) = opts.cached_ratio {
        if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
            bail!("--cached-ratio must be a finite number between 0.0 and 1.0 (got {ratio})");
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct TurnTokens {
    turn_index: u32,
    uncached_input: u64,
    cached_input: u64,
    output: u64,
}

impl TurnTokens {
    const fn total_input(self) -> u64 {
        self.uncached_input.saturating_add(self.cached_input)
    }
}

fn simulate_turns(
    base_input_tokens: u64,
    turns: u32,
    output_per_turn: u64,
    cached_ratio: f64,
    explicit_ratio: bool,
) -> Vec<TurnTokens> {
    let mut out = Vec::with_capacity(turns as usize);
    for idx in 1..=turns {
        let prior_outputs = u64::from(idx - 1).saturating_mul(output_per_turn);
        let turn_input = base_input_tokens.saturating_add(prior_outputs);
        let apply_ratio = if idx == 1 {
            if turns == 1 && explicit_ratio {
                cached_ratio
            } else {
                0.0
            }
        } else {
            cached_ratio
        };
        let cached_input = ((turn_input as f64) * apply_ratio)
            .round()
            .clamp(0.0, turn_input as f64) as u64;
        let uncached_input = turn_input.saturating_sub(cached_input);
        out.push(TurnTokens {
            turn_index: idx,
            uncached_input,
            cached_input,
            output: output_per_turn,
        });
    }
    out
}

fn evaluate_pricing_and_cliff(
    opts: &EstimateOptions,
    engine: Option<&PricingEngine>,
    turns: &[TurnTokens],
    single_turn_input: u64,
    peak_turn_input: u64,
    warnings: &mut Vec<String>,
) -> (
    String,
    Option<String>,
    Option<EstimateCostBreakdown>,
    TariffCliffAssessment,
) {
    let single_turn_crosses = single_turn_input > LONG_CONTEXT_THRESHOLD_TOKENS;
    let peak_turn_crosses = peak_turn_input > LONG_CONTEXT_THRESHOLD_TOKENS;
    let turns_above_threshold = turns
        .iter()
        .filter(|t| t.total_input() > LONG_CONTEXT_THRESHOLD_TOKENS)
        .count() as u32;
    let first_turn_above_threshold = turns
        .iter()
        .find(|t| t.total_input() > LONG_CONTEXT_THRESHOLD_TOKENS)
        .map(|t| t.turn_index);
    let headroom_tokens =
        (!peak_turn_crosses).then(|| LONG_CONTEXT_THRESHOLD_TOKENS - peak_turn_input);

    let mut cliff = TariffCliffAssessment {
        threshold_tokens: LONG_CONTEXT_THRESHOLD_TOKENS,
        single_turn_crosses,
        peak_turn_crosses,
        turns_above_threshold,
        first_turn_above_threshold,
        headroom_tokens,
        model_has_tier2_rates: false,
        surcharge_usd: None,
        surcharge_pct: None,
        warning: None,
    };

    if opts.no_cost {
        return ("skipped".to_string(), None, None, cliff);
    }
    let Some(ref model_name) = opts.model else {
        return ("no_model".to_string(), None, None, cliff);
    };
    let Some(engine) = engine else {
        warnings.push(
            "Pricing catalog could not be loaded; token counts shown without USD cost.".to_string(),
        );
        return ("pricing_unavailable".to_string(), None, None, cliff);
    };

    let (status, provenance) = engine.explain_pricing(model_name);
    let Some(pricing) = engine.resolve_model_pricing(model_name) else {
        let msg = if !engine.has_prices() && opts.offline {
            format!(
                "No cached pricing catalog available in --offline mode for '{model_name}'; token estimate shown without USD cost."
            )
        } else {
            format!(
                "Model '{model_name}' is unpriced in the catalog; token estimate shown without USD cost (configure pricing_override.json to add rates)."
            )
        };
        warnings.push(msg);
        return ("unpriced".to_string(), None, None, cliff);
    };

    let status_label = match status {
        CostStatus::Reported => "reported",
        CostStatus::CatalogPriced => "catalog_priced",
        CostStatus::OverridePriced => "override_priced",
        CostStatus::SelfHostedFree => "self_hosted_free",
        CostStatus::Unpriced => "unpriced",
    }
    .to_string();

    let cost_breakdown =
        compute_cost_and_cliff_impact(pricing, turns, opts.turns, peak_turn_input, &mut cliff);

    (
        status_label,
        provenance.matched_key,
        Some(cost_breakdown),
        cliff,
    )
}

fn compute_cost_and_cliff_impact(
    pricing: &crate::cost::ModelPricing,
    turns: &[TurnTokens],
    total_turns: u32,
    peak_turn_input: u64,
    cliff: &mut TariffCliffAssessment,
) -> EstimateCostBreakdown {
    let tier1 = pricing.tier_rates(false);
    let tier2 = pricing.tier_rates(true);
    let has_tier2 = pricing.has_above_200k_tier();
    cliff.model_has_tier2_rates = has_tier2;

    let mut uncached_cost = 0.0_f64;
    let mut cached_cost = 0.0_f64;
    let mut output_cost = 0.0_f64;
    let mut tier1_baseline = 0.0_f64;

    for turn in turns {
        let above = turn.total_input() > LONG_CONTEXT_THRESHOLD_TOKENS;
        let active = if above { tier2 } else { tier1 };
        uncached_cost += (turn.uncached_input as f64) * active.input;
        cached_cost += (turn.cached_input as f64) * active.cache_read;
        output_cost += (turn.output as f64) * active.output;

        tier1_baseline += (turn.uncached_input as f64) * tier1.input
            + (turn.cached_input as f64) * tier1.cache_read
            + (turn.output as f64) * tier1.output;
    }

    let estimated_cost = uncached_cost + cached_cost + output_cost;
    if cliff.peak_turn_crosses && has_tier2 {
        let surcharge = (estimated_cost - tier1_baseline).max(0.0);
        let pct = if tier1_baseline > 0.0 {
            Some((surcharge / tier1_baseline) * 100.0)
        } else {
            None
        };
        cliff.surcharge_usd = Some(surcharge);
        cliff.surcharge_pct = pct;
        let pct_str = match pct {
            Some(p) => format!(" (+{p:.1}% vs tier-1 rates)"),
            None => String::new(),
        };
        cliff.warning = Some(format!(
            "200k tariff cliff triggered on {}/{} turn(s) (peak {} tokens > {}): tier-2 pricing adds {}{}. Rates jump from ${:.2}/${:.2} to ${:.2}/${:.2} per 1M in/out tokens.",
            cliff.turns_above_threshold,
            total_turns,
            format_tokens(peak_turn_input),
            format_tokens(LONG_CONTEXT_THRESHOLD_TOKENS),
            format_cost(surcharge),
            pct_str,
            tier1.input * 1_000_000.0,
            tier1.output * 1_000_000.0,
            tier2.input * 1_000_000.0,
            tier2.output * 1_000_000.0,
        ));
    }

    EstimateCostBreakdown {
        estimated_cost_usd: estimated_cost,
        uncached_input_cost_usd: uncached_cost,
        cached_input_cost_usd: cached_cost,
        output_cost_usd: output_cost,
        tier1_baseline_cost_usd: tier1_baseline,
        input_rate_per_1m_usd: tier1.input * 1_000_000.0,
        output_rate_per_1m_usd: tier1.output * 1_000_000.0,
        cache_read_rate_per_1m_usd: tier1.cache_read * 1_000_000.0,
        above_200k_input_rate_per_1m_usd: pricing
            .input_cost_per_token_above_200k
            .map(|r| r * 1_000_000.0),
        above_200k_output_rate_per_1m_usd: pricing
            .output_cost_per_token_above_200k
            .map(|r| r * 1_000_000.0),
        above_200k_cache_read_rate_per_1m_usd: pricing
            .cache_read_cost_above_200k
            .map(|r| r * 1_000_000.0),
    }
}

#[derive(Default)]
struct ScanSummary {
    files_tokens: u64,
    scanned_files: usize,
    skipped_binary_files: usize,
    truncated: bool,
    payload_files: Vec<EstimatedFile>,
}

fn scan_target_path(
    target: &Path,
    instruction_paths: &BTreeSet<PathBuf>,
    visited: &mut BTreeSet<PathBuf>,
    summary: &mut ScanSummary,
) -> anyhow::Result<()> {
    let meta = fs::symlink_metadata(target)
        .with_context(|| format!("failed to inspect path '{}'", target.display()))?;
    if meta.is_file() {
        process_file(target, instruction_paths, visited, summary)?;
        return Ok(());
    }
    if meta.is_dir() {
        walk_dir_bounded(target, 0, instruction_paths, visited, summary)?;
        return Ok(());
    }
    Ok(())
}

fn walk_dir_bounded(
    dir: &Path,
    depth: usize,
    instruction_paths: &BTreeSet<PathBuf>,
    visited: &mut BTreeSet<PathBuf>,
    summary: &mut ScanSummary,
) -> anyhow::Result<()> {
    if depth >= MAX_SCAN_DEPTH || summary.truncated {
        return Ok(());
    }

    let Ok(read_dir) = fs::read_dir(dir) else {
        return Ok(());
    };

    let mut entries: Vec<_> = read_dir.filter_map(std::result::Result::ok).collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);

    for entry in entries {
        if summary.scanned_files >= MAX_SCAN_FILES {
            summary.truncated = true;
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_dir() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if IGNORED_DIRS.iter().any(|ignored| *ignored == name_str) {
                continue;
            }
            walk_dir_bounded(&path, depth + 1, instruction_paths, visited, summary)?;
        } else if ft.is_file() {
            process_file(&path, instruction_paths, visited, summary)?;
        }
    }

    Ok(())
}

fn process_file(
    path: &Path,
    instruction_paths: &BTreeSet<PathBuf>,
    visited: &mut BTreeSet<PathBuf>,
    summary: &mut ScanSummary,
) -> anyhow::Result<()> {
    if summary.scanned_files >= MAX_SCAN_FILES {
        summary.truncated = true;
        return Ok(());
    }
    let key = normalize_path_key(path);
    if instruction_paths.contains(&key) || !visited.insert(key) {
        return Ok(());
    }
    match estimate_single_file(path)? {
        Some(est) => {
            summary.scanned_files += 1;
            summary.files_tokens = summary.files_tokens.saturating_add(est.tokens);
            summary.payload_files.push(est);
        }
        None => {
            summary.skipped_binary_files += 1;
        }
    }
    Ok(())
}

fn estimate_single_file(path: &Path) -> anyhow::Result<Option<EstimatedFile>> {
    if has_binary_extension(path) {
        return Ok(None);
    }
    let file =
        File::open(path).with_context(|| format!("failed to open file '{}'", path.display()))?;
    let meta_len = file.metadata().map_or(0, |m| m.len());
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut bytes = Vec::with_capacity(meta_len.min(1024 * 1024) as usize);
    reader
        .read_to_end(&mut bytes)
        .with_context(|| format!("failed to read file '{}'", path.display()))?;

    let probe_len = bytes.len().min(8192);
    if bytes[..probe_len].contains(&0) {
        return Ok(None);
    }

    let tokens = estimate_tokens_bytes(&bytes);
    Ok(Some(EstimatedFile {
        path: path.display().to_string(),
        bytes: bytes.len() as u64,
        tokens,
    }))
}

#[must_use]
fn has_binary_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    BINARY_EXTENSIONS
        .iter()
        .any(|bin| bin.eq_ignore_ascii_case(ext))
}

#[must_use]
fn normalize_path_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn discover_instruction_files(targets: &[&PathBuf]) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut search_roots = Vec::new();
    let temp_root = normalize_path_key(&std::env::temp_dir());

    if targets.is_empty() {
        if let Ok(cwd) = std::env::current_dir() {
            collect_search_roots(&cwd, &temp_root, &mut search_roots);
        }
    } else {
        for target in targets {
            let start = if target.is_dir() {
                target.as_path()
            } else {
                match target.parent() {
                    Some(p) if !p.as_os_str().is_empty() => p,
                    _ => Path::new("."),
                }
            };
            collect_search_roots(start, &temp_root, &mut search_roots);
        }
    }

    let mut seen_roots = BTreeSet::new();
    for root in search_roots {
        let norm_root = normalize_path_key(&root);
        if !seen_roots.insert(norm_root) {
            continue;
        }
        for rel in INSTRUCTION_FILE_CANDIDATES {
            let candidate = root.join(rel);
            if candidate.is_file() {
                found.insert(normalize_path_key(&candidate));
            }
        }
        let cursor_rules_dir = root.join(".cursor/rules");
        if cursor_rules_dir.is_dir() {
            if let Ok(entries) = fs::read_dir(cursor_rules_dir) {
                for entry in entries.filter_map(std::result::Result::ok) {
                    let p = entry.path();
                    if p.is_file()
                        && p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                            e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("mdc")
                        })
                    {
                        found.insert(normalize_path_key(&p));
                    }
                }
            }
        }
    }

    found
}

fn collect_search_roots(start: &Path, temp_root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(abs_start) = fs::canonicalize(start) else {
        if start.is_dir() {
            out.push(start.to_path_buf());
        }
        return;
    };

    let mut current: Option<&Path> = Some(abs_start.as_path());
    for _ in 0..MAX_INSTRUCTION_WALK_UP {
        let Some(dir) = current else {
            break;
        };
        if dir == temp_root
            || dir == Path::new("/tmp")
            || dir == Path::new("/private/tmp")
            || dir.parent().is_none()
        {
            break;
        }
        out.push(dir.to_path_buf());
        if dir.join(".git").exists() {
            break;
        }
        current = dir.parent();
    }
}

/// Print an [`EstimateReport`] in the requested output format.
pub fn print_estimate(report: &EstimateReport, format: OutputFormat) {
    match format {
        OutputFormat::Json => match serde_json::to_string_pretty(report) {
            Ok(json) => println!("{json}"),
            Err(err) => eprintln!("[tokemon] Error serializing estimate: {err}"),
        },
        OutputFormat::Markdown => println!("{}", render_estimate_markdown(report)),
        OutputFormat::Table | OutputFormat::Csv | OutputFormat::Toon => {
            println!("{}", render_estimate_table(report, use_color()));
        }
    }
}

/// Render an [`EstimateReport`] as a styled terminal table.
#[must_use]
pub fn render_estimate_table(report: &EstimateReport, color: bool) -> String {
    let mut lines = Vec::new();
    let model_label = match (&report.model, &report.matched_pricing_key) {
        (Some(m), Some(k)) if k != m => format!("{m} (matched: {k})"),
        (Some(m), _) => m.clone(),
        (None, _) => "none (token estimate only)".to_string(),
    };
    lines.push(format!(
        "Model: {model_label} | Turns: {} | Output/turn: {} | Cache hit: {:.0}%",
        report.turns,
        format_tokens(report.output_tokens_per_turn),
        report.cached_ratio * 100.0
    ));
    lines.push(render_estimate_table_body(report, color));
    append_estimate_footer(report, color, &mut lines);
    lines.join("\n")
}

fn render_estimate_table_body(report: &EstimateReport, color: bool) -> String {
    let mut header = vec![
        "Component".to_string(),
        "Tokens".to_string(),
        "Est. Cost".to_string(),
    ];
    style_header(&mut header, color);

    let mut builder = Builder::default();
    builder.push_record(header);

    let (uncached_cost_str, cached_cost_str, output_cost_str, total_cost_str) =
        if let Some(c) = &report.cost {
            (
                format_cost_styled_for(c.uncached_input_cost_usd, CostScale::Item, color),
                format_cost_styled_for(c.cached_input_cost_usd, CostScale::Item, color),
                format_cost_styled_for(c.output_cost_usd, CostScale::Item, color),
                format_cost_styled_for(c.estimated_cost_usd, CostScale::Item, color),
            )
        } else {
            let dash = dim("—", color);
            (dash.clone(), dash.clone(), dash.clone(), dash)
        };

    builder.push_record([
        "Prompt / stdin payload".to_string(),
        format_tokens_styled(report.inputs.prompt_tokens, color),
        dim("—", color),
    ]);
    builder.push_record([
        format!("Scanned files ({})", report.inputs.scanned_files),
        format_tokens_styled(report.inputs.files_tokens, color),
        dim("—", color),
    ]);
    let instr_label = if report.instructions_enabled {
        format!(
            "Instruction files ({})",
            report.inputs.instruction_files.len()
        )
    } else {
        "Instruction files (disabled)".to_string()
    };
    builder.push_record([
        instr_label,
        format_tokens_styled(report.inputs.instruction_tokens, color),
        dim("—", color),
    ]);
    builder.push_record([
        "Single-turn input context".to_string(),
        format_tokens_styled(report.tokens.single_turn_input_tokens, color),
        dim("—", color),
    ]);
    if report.turns > 1 {
        builder.push_record([
            format!("Peak turn input (turn {})", report.turns),
            format_tokens_styled(report.tokens.peak_turn_input_tokens, color),
            dim("—", color),
        ]);
    }
    builder.push_record([
        "Accumulated uncached input".to_string(),
        format_tokens_styled(report.tokens.total_uncached_input_tokens, color),
        uncached_cost_str,
    ]);
    builder.push_record([
        "Accumulated cached input".to_string(),
        format_tokens_styled(report.tokens.total_cached_input_tokens, color),
        cached_cost_str,
    ]);
    builder.push_record([
        "Estimated output".to_string(),
        format_tokens_styled(report.tokens.total_output_tokens, color),
        output_cost_str,
    ]);

    let mut total_row = vec![
        "TOTAL".to_string(),
        format_tokens(report.tokens.total_tokens),
        total_cost_str,
    ];
    bold_row(&mut total_row, color);
    builder.push_record(total_row);

    builder
        .build()
        .with(Style::rounded())
        .with(Modify::new(Columns::new(1..)).with(Alignment::right()))
        .to_string()
}

fn append_estimate_footer(report: &EstimateReport, color: bool, lines: &mut Vec<String>) {
    if let Some(ref c) = report.cost {
        lines.push(format!(
            "Tier-1 rates: ${:.2} / 1M in | ${:.2} / 1M cached | ${:.2} / 1M out",
            c.input_rate_per_1m_usd, c.cache_read_rate_per_1m_usd, c.output_rate_per_1m_usd
        ));
        if let (Some(in2), Some(out2)) = (
            c.above_200k_input_rate_per_1m_usd,
            c.above_200k_output_rate_per_1m_usd,
        ) {
            lines.push(format!(
                "Tier-2 (>200k) rates: ${in2:.2} / 1M in | ${out2:.2} / 1M out"
            ));
        }
    }

    if let Some(ref warning) = report.tariff_cliff.warning {
        lines.push(yellow(&format!("WARNING: {warning}"), color));
    } else if let Some(headroom) = report.tariff_cliff.headroom_tokens {
        lines.push(dim(
            &format!(
                "200k tariff cliff: clear ({} tokens below 200,000 threshold)",
                format_tokens(headroom)
            ),
            color,
        ));
    }

    for warning in &report.warnings {
        if report.tariff_cliff.warning.as_ref() != Some(warning) {
            lines.push(format!("Note: {warning}"));
        }
    }

    if !report.inputs.instruction_files.is_empty() {
        lines.push(bold("Discovered instruction files:", color));
        for file in &report.inputs.instruction_files {
            lines.push(format!(
                "  {} ({} tokens)",
                file.path,
                format_tokens(file.tokens)
            ));
        }
    }
}

/// Render an [`EstimateReport`] as GitHub-flavored Markdown.
#[must_use]
pub fn render_estimate_markdown(report: &EstimateReport) -> String {
    let mut lines = Vec::new();
    lines.push("## Preflight Token & Cost Estimate".to_string());
    lines.push(String::new());

    let model_label = match &report.model {
        Some(m) => m.as_str(),
        None => "none",
    };
    lines.push(format!(
        "- **Model:** `{model_label}` (status: `{}`)",
        report.pricing_status
    ));
    lines.push(format!(
        "- **Turns:** {} | **Output/turn:** {} | **Cache hit:** {:.0}%",
        report.turns,
        format_tokens(report.output_tokens_per_turn),
        report.cached_ratio * 100.0
    ));
    lines.push(String::new());

    lines.push("| Component | Tokens | Est. Cost |".to_string());
    lines.push("| :--- | ---: | ---: |".to_string());

    let (uncached_cost, cached_cost, output_cost, total_cost) = match &report.cost {
        Some(c) => (
            format_cost(c.uncached_input_cost_usd),
            format_cost(c.cached_input_cost_usd),
            format_cost(c.output_cost_usd),
            format_cost(c.estimated_cost_usd),
        ),
        None => (
            "—".to_string(),
            "—".to_string(),
            "—".to_string(),
            "—".to_string(),
        ),
    };

    lines.push(format!(
        "| Prompt / stdin payload | {} | — |",
        format_tokens(report.inputs.prompt_tokens)
    ));
    lines.push(format!(
        "| Scanned files ({}) | {} | — |",
        report.inputs.scanned_files,
        format_tokens(report.inputs.files_tokens)
    ));
    lines.push(format!(
        "| Instruction files ({}) | {} | — |",
        report.inputs.instruction_files.len(),
        format_tokens(report.inputs.instruction_tokens)
    ));
    lines.push(format!(
        "| Single-turn input context | {} | — |",
        format_tokens(report.tokens.single_turn_input_tokens)
    ));
    if report.turns > 1 {
        lines.push(format!(
            "| Peak turn input (turn {}) | {} | — |",
            report.turns,
            format_tokens(report.tokens.peak_turn_input_tokens)
        ));
    }
    lines.push(format!(
        "| Accumulated uncached input | {} | {uncached_cost} |",
        format_tokens(report.tokens.total_uncached_input_tokens)
    ));
    lines.push(format!(
        "| Accumulated cached input | {} | {cached_cost} |",
        format_tokens(report.tokens.total_cached_input_tokens)
    ));
    lines.push(format!(
        "| Estimated output | {} | {output_cost} |",
        format_tokens(report.tokens.total_output_tokens)
    ));
    lines.push(format!(
        "| **TOTAL** | **{}** | **{total_cost}** |",
        format_tokens(report.tokens.total_tokens)
    ));

    if let Some(ref warning) = report.tariff_cliff.warning {
        lines.push(String::new());
        lines.push(format!("> **Warning (200k Tariff Cliff):** {warning}"));
    }

    for warning in &report.warnings {
        if report.tariff_cliff.warning.as_ref() != Some(warning) {
            lines.push(String::new());
            lines.push(format!("Note: {warning}"));
        }
    }

    if !report.inputs.instruction_files.is_empty() {
        lines.push(String::new());
        lines.push("### Discovered Instruction Files".to_string());
        for file in &report.inputs.instruction_files {
            lines.push(format!(
                "- `{}` ({} tokens)",
                file.path,
                format_tokens(file.tokens)
            ));
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_engine() -> PricingEngine {
        PricingEngine::parse_pricing_for_test(
            r#"{
                "claude-sonnet-4-6": {
                    "input_cost_per_token": 0.000003,
                    "output_cost_per_token": 0.000015,
                    "cache_read_input_token_cost": 0.0000003,
                    "input_cost_per_token_above_200k_tokens": 0.000006,
                    "output_cost_per_token_above_200k_tokens": 0.0000225,
                    "cache_read_input_token_cost_above_200k_tokens": 0.0000006
                },
                "gpt-4o-mini": {
                    "input_cost_per_token": 0.00000015,
                    "output_cost_per_token": 0.0000006
                }
            }"#,
        )
        .expect("parse pricing")
    }

    #[test]
    fn token_heuristic_handles_ascii_cjk_and_byte_fallback() {
        assert_eq!(estimate_tokens_text(""), 0);
        let ascii = estimate_tokens_text("Hello, world!");
        assert!((3..=5).contains(&ascii), "ascii={ascii}");

        let cjk = estimate_tokens_text("こんにちは世界");
        assert!(cjk >= 7, "cjk={cjk}");

        let invalid_utf8 = [0xff_u8, 0xfe, b'a', b'b', b'c', b'd', b'e', b'f'];
        assert_eq!(estimate_tokens_bytes(&invalid_utf8), 2);
    }

    #[test]
    fn discovers_instructions_skips_binaries_and_avoids_double_counting() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::write(root.join("CLAUDE.md"), "Always run tests before merging.\n").unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/main.rs"),
            "fn main() { println!(\"hello\"); }\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "ignored").unwrap();
        fs::write(root.join("logo.png"), [0x89, b'P', b'N', b'G', 0x00, 0x01]).unwrap();

        let opts = EstimateOptions {
            paths: vec![root.to_path_buf()],
            model: Some("claude-sonnet-4-6".to_string()),
            turns: 1,
            output_tokens: 500,
            ..EstimateOptions::default()
        };
        let engine = test_engine();
        let report = build_estimate_with_engine(&opts, Some(&engine)).expect("build estimate");

        assert_eq!(report.inputs.instruction_files.len(), 1);
        assert!(report.inputs.instruction_files[0]
            .path
            .ends_with("CLAUDE.md"));
        assert_eq!(report.inputs.scanned_files, 1);
        assert_eq!(report.inputs.payload_files.len(), 1);
        assert!(report.inputs.payload_files[0].path.ends_with("main.rs"));
        assert_eq!(report.inputs.skipped_binary_files, 1);
        assert!(report.inputs.instruction_tokens > 0);
        assert!(report.inputs.files_tokens > 0);
        assert_eq!(
            report.tokens.single_turn_input_tokens,
            report.inputs.payload_tokens + report.inputs.instruction_tokens
        );
        assert!(!report.tariff_cliff.single_turn_crosses);
        assert!(report.tariff_cliff.headroom_tokens.is_some());

        // --no-instructions treats CLAUDE.md as payload instead of instruction overhead
        let no_instr = EstimateOptions {
            no_instructions: true,
            ..opts
        };
        let report_no_instr =
            build_estimate_with_engine(&no_instr, Some(&engine)).expect("no instructions");
        assert!(report_no_instr.inputs.instruction_files.is_empty());
        assert_eq!(report_no_instr.inputs.instruction_tokens, 0);
        assert_eq!(report_no_instr.inputs.scanned_files, 2);
    }

    #[test]
    fn detects_200k_tariff_cliff_and_quantifies_surcharge() {
        let engine = test_engine();
        // ~194.7k input tokens on turn 1, growing by 10k output/turn across 2 turns => turn 2 hits ~204.7k!
        let large_prompt = "abcd ".repeat(165_000);
        let opts = EstimateOptions {
            prompt: Some(large_prompt),
            model: Some("claude-sonnet-4-6".to_string()),
            turns: 2,
            output_tokens: 10_000,
            cached_ratio: Some(0.5),
            no_instructions: true,
            ..EstimateOptions::default()
        };

        let report = build_estimate_with_engine(&opts, Some(&engine)).expect("estimate cliff");
        assert!(!report.tariff_cliff.single_turn_crosses);
        assert!(report.tariff_cliff.peak_turn_crosses);
        assert_eq!(report.tariff_cliff.turns_above_threshold, 1);
        assert_eq!(report.tariff_cliff.first_turn_above_threshold, Some(2));
        assert!(report.tariff_cliff.model_has_tier2_rates);
        let surcharge = report.tariff_cliff.surcharge_usd.expect("surcharge");
        assert!(surcharge > 0.0, "expected positive cliff surcharge");
        assert!(report.tariff_cliff.warning.is_some());

        let md = render_estimate_markdown(&report);
        assert!(md.contains("200k Tariff Cliff"));
        let tbl = render_estimate_table(&report, false);
        assert!(tbl.contains("WARNING: 200k tariff cliff"));
    }

    #[test]
    fn gracefully_handles_unpriced_and_missing_offline_models() {
        let empty_engine = PricingEngine::parse_pricing_for_test("{}").unwrap();
        let opts = EstimateOptions {
            prompt: Some("Hello world".to_string()),
            model: Some("future-custom-model".to_string()),
            no_instructions: true,
            offline: true,
            ..EstimateOptions::default()
        };

        let report = build_estimate_with_engine(&opts, Some(&empty_engine)).expect("graceful");
        assert_eq!(report.pricing_status, "unpriced");
        assert!(report.cost.is_none());
        assert!(!report.warnings.is_empty());
    }

    #[test]
    fn rejects_invalid_turns_and_cached_ratio() {
        let bad_turns = EstimateOptions {
            prompt: Some("hi".to_string()),
            turns: 0,
            ..EstimateOptions::default()
        };
        assert!(build_estimate_with_engine(&bad_turns, None).is_err());

        let bad_ratio = EstimateOptions {
            prompt: Some("hi".to_string()),
            cached_ratio: Some(1.5),
            ..EstimateOptions::default()
        };
        assert!(build_estimate_with_engine(&bad_ratio, None).is_err());
    }
}
