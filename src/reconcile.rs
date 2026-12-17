//! Reconcile local `tokemon` usage records against provider billing/usage CSV exports.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use tabled::builder::Builder;
use tabled::settings::object::Columns;
use tabled::settings::{Alignment, Modify, Style};

use crate::cli::OutputFormat;
use crate::config::TimezoneMode;
use crate::csv_util::{CsvHeader, CsvReader};
use crate::display;
use crate::pipeline::{self, PipelineOptions};
use crate::render::cost_color::CostScale;
use crate::render::helpers::{
    bold, bold_row, dim, format_cost, format_cost_styled_for, format_tokens, format_tokens_styled,
    green, red, style_header, use_color, yellow,
};
use crate::timestamp;
use crate::types::Record;

/// Supported provider billing CSV schemas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum CsvProvider {
    /// Auto-detect schema from CSV header columns
    Auto,
    /// Anthropic usage or cost export CSV
    Anthropic,
    /// OpenAI usage or cost export CSV
    Openai,
    /// Cursor usage export CSV
    Cursor,
    /// GitHub Copilot / metered billing CSV
    Github,
    /// Generic CSV with date/timestamp, model, token, or cost columns
    Generic,
}

impl CsvProvider {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
            Self::Cursor => "cursor",
            Self::Github => "github",
            Self::Generic => "generic",
        }
    }

    /// Parse a CLI provider keyword if it matches one of the CSV schema names.
    #[must_use]
    pub fn from_keyword(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "anthropic" => Some(Self::Anthropic),
            "openai" => Some(Self::Openai),
            "cursor" => Some(Self::Cursor),
            "github" => Some(Self::Github),
            "generic" => Some(Self::Generic),
            _ => None,
        }
    }
}

impl std::fmt::Display for CsvProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Options controlling billing CSV reconciliation.
#[derive(Debug, Clone)]
pub struct ReconcileOptions {
    pub csv_path: PathBuf,
    pub provider: CsvProvider,
    pub local_providers: Vec<String>,
    pub since: Option<NaiveDate>,
    pub until: Option<NaiveDate>,
    pub no_cost: bool,
    pub offline: bool,
    pub refresh: bool,
    pub reparse: bool,
    pub timezone: TimezoneMode,
}

/// Date window applied during reconciliation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcileWindow {
    pub since: NaiveDate,
    pub until: NaiveDate,
    pub csv_min_date: NaiveDate,
    pub csv_max_date: NaiveDate,
}

/// Per-date reconciliation metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DateReconciliation {
    pub date: NaiveDate,
    pub local_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billed_tokens: Option<u64>,
    pub local_cost_usd: f64,
    pub billed_cost_usd: f64,
    pub delta_cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_cost_pct: Option<f64>,
    pub local_requests: u64,
    pub billed_rows: u64,
}

/// Per-model reconciliation metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelReconciliation {
    pub model: String,
    pub local_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billed_tokens: Option<u64>,
    pub local_cost_usd: f64,
    pub billed_cost_usd: f64,
    pub delta_cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_cost_pct: Option<f64>,
    pub local_requests: u64,
    pub billed_rows: u64,
    pub in_local: bool,
    pub in_csv: bool,
}

/// Grand summary across the entire reconciliation window.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcileSummary {
    pub local_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billed_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_tokens_pct: Option<f64>,
    pub local_cost_usd: f64,
    pub billed_cost_usd: f64,
    pub delta_cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_cost_pct: Option<f64>,
    pub local_requests: u64,
    pub billed_rows: u64,
    pub csv_has_tokens: bool,
    pub csv_has_models: bool,
    pub pricing_available: bool,
}

/// Full structured report emitted by `tokemon reconcile`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub schema_version: u32,
    pub csv_path: String,
    pub requested_provider: String,
    pub detected_provider: String,
    pub local_providers: Vec<String>,
    pub window: ReconcileWindow,
    pub summary: ReconcileSummary,
    pub by_date: Vec<DateReconciliation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_model: Vec<ModelReconciliation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmatched_csv_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmatched_local_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_local_dates: Vec<NaiveDate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_billed_dates: Vec<NaiveDate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct BilledRow {
    pub date: NaiveDate,
    pub model: Option<String>,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub is_free_or_included: bool,
}

#[derive(Debug)]
pub(crate) struct ParsedBillingCsv {
    pub detected_provider: CsvProvider,
    pub rows: Vec<BilledRow>,
    pub min_date: NaiveDate,
    pub max_date: NaiveDate,
    pub has_tokens: bool,
    pub has_models: bool,
    pub skipped_malformed_rows: usize,
}

/// Run billing CSV reconciliation loading local records via `tokemon`'s pipeline.
pub fn run_reconcile(opts: &ReconcileOptions) -> anyhow::Result<ReconcileReport> {
    let parsed_csv = parse_billing_csv(&opts.csv_path, opts.provider, opts.timezone)?;
    let effective_since = opts.since.unwrap_or(parsed_csv.min_date);
    let effective_until = opts.until.unwrap_or(parsed_csv.max_date);
    if effective_since > effective_until {
        bail!(
            "invalid reconciliation window: --since ({effective_since}) is after --until ({effective_until})"
        );
    }

    let pipeline_opts = PipelineOptions {
        providers: opts.local_providers.clone(),
        since: Some(effective_since),
        until: Some(effective_until),
        timezone: opts.timezone,
        no_cost: opts.no_cost,
        offline: opts.offline,
        refresh: opts.refresh,
        reparse: opts.reparse,
        global_run: opts.local_providers.is_empty(),
    };
    let loaded = pipeline::load_and_price_with_status(&pipeline_opts, opts.offline)?;

    Ok(reconcile_parsed_csv(
        opts,
        &parsed_csv,
        &loaded.entries,
        loaded.pricing_available,
    ))
}

/// Reconcile a pre-parsed CSV against caller-supplied local `Record` slices (for testing).
#[cfg(test)]
pub(crate) fn reconcile_csv_str_with_records(
    csv_text: &str,
    opts: &ReconcileOptions,
    local_records: &[Record],
    pricing_available: bool,
) -> anyhow::Result<ReconcileReport> {
    let parsed = parse_billing_csv_reader(
        std::io::Cursor::new(csv_text.as_bytes()),
        opts.provider,
        opts.timezone,
    )?;
    Ok(reconcile_parsed_csv(
        opts,
        &parsed,
        local_records,
        pricing_available,
    ))
}

#[derive(Default)]
struct LocalAccumStats {
    total_tokens: u64,
    total_cost_usd: f64,
    total_requests: u64,
    unpriced_requests: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    models_seen: BTreeSet<String>,
}

#[derive(Default)]
struct BilledAccumStats {
    total_tokens: u64,
    total_cost_usd: f64,
    total_rows: u64,
    free_or_included_rows: u64,
}

fn accumulate_local_records(
    opts: &ReconcileOptions,
    local_records: &[Record],
    since: NaiveDate,
    until: NaiveDate,
    date_buckets: &mut BTreeMap<NaiveDate, DateBucket>,
    model_buckets: &mut BTreeMap<String, ModelBucket>,
) -> LocalAccumStats {
    let mut stats = LocalAccumStats::default();
    for rec in local_records {
        if !opts.local_providers.is_empty()
            && !opts
                .local_providers
                .iter()
                .any(|p| p == rec.provider.as_ref())
        {
            continue;
        }
        let date = timestamp::date_for(rec.timestamp, opts.timezone);
        if date < since || date > until {
            continue;
        }

        let tokens = rec.total_tokens();
        let cost = rec.cost_usd.unwrap_or(0.0);
        let unpriced = !opts.no_cost && rec.cost_usd.is_none();

        stats.total_tokens = stats.total_tokens.saturating_add(tokens);
        stats.total_cost_usd += cost;
        stats.total_requests += 1;
        if unpriced {
            stats.unpriced_requests += 1;
        }
        stats.cache_read_tokens = stats
            .cache_read_tokens
            .saturating_add(rec.cache_read_tokens);
        stats.cache_write_tokens = stats
            .cache_write_tokens
            .saturating_add(rec.cache_creation_tokens)
            .saturating_add(rec.cache_creation_1h_tokens);

        let d_entry = date_buckets.entry(date).or_default();
        d_entry.local_tokens = d_entry.local_tokens.saturating_add(tokens);
        d_entry.local_cost_usd += cost;
        d_entry.local_requests += 1;

        if let Some(ref raw_model) = rec.model {
            let trimmed = raw_model.trim();
            if !trimmed.is_empty() {
                let norm = display::normalize_model(trimmed);
                stats.models_seen.insert(norm.clone());
                let m_entry = model_buckets.entry(norm).or_default();
                m_entry.local_tokens = m_entry.local_tokens.saturating_add(tokens);
                m_entry.local_cost_usd += cost;
                m_entry.local_requests += 1;
                m_entry.in_local = true;
            }
        }
    }
    stats
}

fn accumulate_billed_rows(
    parsed: &ParsedBillingCsv,
    since: NaiveDate,
    until: NaiveDate,
    date_buckets: &mut BTreeMap<NaiveDate, DateBucket>,
    model_buckets: &mut BTreeMap<String, ModelBucket>,
) -> BilledAccumStats {
    let mut stats = BilledAccumStats::default();
    for row in &parsed.rows {
        if row.date < since || row.date > until {
            continue;
        }
        stats.total_tokens = stats.total_tokens.saturating_add(row.total_tokens);
        stats.total_cost_usd += row.cost_usd;
        stats.total_rows += 1;
        if row.is_free_or_included {
            stats.free_or_included_rows += 1;
        }

        let d_entry = date_buckets.entry(row.date).or_default();
        d_entry.billed_tokens = d_entry.billed_tokens.saturating_add(row.total_tokens);
        d_entry.billed_cost_usd += row.cost_usd;
        d_entry.billed_rows += 1;

        if parsed.has_models {
            let norm = match row.model {
                Some(ref m) if !m.trim().is_empty() => display::normalize_model(m.trim()),
                _ => "unknown".to_string(),
            };
            let m_entry = model_buckets.entry(norm).or_default();
            m_entry.billed_tokens = m_entry.billed_tokens.saturating_add(row.total_tokens);
            m_entry.billed_cost_usd += row.cost_usd;
            m_entry.billed_rows += 1;
            m_entry.in_csv = true;
        }
    }
    stats
}

fn build_date_rows(
    date_buckets: BTreeMap<NaiveDate, DateBucket>,
    has_tokens: bool,
) -> (Vec<DateReconciliation>, Vec<NaiveDate>, Vec<NaiveDate>) {
    let mut missing_local_dates = Vec::new();
    let mut missing_billed_dates = Vec::new();
    let by_date = date_buckets
        .into_iter()
        .map(|(date, b)| {
            if b.billed_rows > 0
                && b.local_requests == 0
                && (b.billed_cost_usd > 0.0 || b.billed_tokens > 0)
            {
                missing_local_dates.push(date);
            }
            if b.local_requests > 0 && b.billed_rows == 0 {
                missing_billed_dates.push(date);
            }
            let delta = b.billed_cost_usd - b.local_cost_usd;
            DateReconciliation {
                date,
                local_tokens: b.local_tokens,
                billed_tokens: has_tokens.then_some(b.billed_tokens),
                local_cost_usd: b.local_cost_usd,
                billed_cost_usd: b.billed_cost_usd,
                delta_cost_usd: delta,
                delta_cost_pct: pct_delta(delta, b.local_cost_usd),
                local_requests: b.local_requests,
                billed_rows: b.billed_rows,
            }
        })
        .collect();
    (by_date, missing_local_dates, missing_billed_dates)
}

fn build_model_rows(
    model_buckets: BTreeMap<String, ModelBucket>,
    has_models: bool,
    has_tokens: bool,
) -> (Vec<ModelReconciliation>, Vec<String>, Vec<String>) {
    let mut unmatched_csv_models = Vec::new();
    let mut unmatched_local_models = Vec::new();
    if !has_models {
        return (Vec::new(), unmatched_csv_models, unmatched_local_models);
    }

    let mut by_model: Vec<ModelReconciliation> = model_buckets
        .into_iter()
        .map(|(model, b)| {
            if b.in_csv && !b.in_local {
                unmatched_csv_models.push(model.clone());
            } else if b.in_local && !b.in_csv {
                unmatched_local_models.push(model.clone());
            }
            let delta = b.billed_cost_usd - b.local_cost_usd;
            ModelReconciliation {
                model,
                local_tokens: b.local_tokens,
                billed_tokens: has_tokens.then_some(b.billed_tokens),
                local_cost_usd: b.local_cost_usd,
                billed_cost_usd: b.billed_cost_usd,
                delta_cost_usd: delta,
                delta_cost_pct: pct_delta(delta, b.local_cost_usd),
                local_requests: b.local_requests,
                billed_rows: b.billed_rows,
                in_local: b.in_local,
                in_csv: b.in_csv,
            }
        })
        .collect();

    by_model.sort_by(|a, b| {
        b.delta_cost_usd
            .abs()
            .total_cmp(&a.delta_cost_usd.abs())
            .then_with(|| b.billed_cost_usd.total_cmp(&a.billed_cost_usd))
            .then_with(|| a.model.cmp(&b.model))
    });

    (by_model, unmatched_csv_models, unmatched_local_models)
}

fn reconcile_parsed_csv(
    opts: &ReconcileOptions,
    parsed: &ParsedBillingCsv,
    local_records: &[Record],
    pricing_available: bool,
) -> ReconcileReport {
    let since = opts.since.unwrap_or(parsed.min_date);
    let until = opts.until.unwrap_or(parsed.max_date);

    let mut date_buckets: BTreeMap<NaiveDate, DateBucket> = BTreeMap::new();
    let mut model_buckets: BTreeMap<String, ModelBucket> = BTreeMap::new();

    let local_stats = accumulate_local_records(
        opts,
        local_records,
        since,
        until,
        &mut date_buckets,
        &mut model_buckets,
    );
    let billed_stats =
        accumulate_billed_rows(parsed, since, until, &mut date_buckets, &mut model_buckets);

    let (by_date, missing_local_dates, missing_billed_dates) =
        build_date_rows(date_buckets, parsed.has_tokens);
    let (by_model, unmatched_csv_models, unmatched_local_models) =
        build_model_rows(model_buckets, parsed.has_models, parsed.has_tokens);

    let delta_cost_usd = billed_stats.total_cost_usd - local_stats.total_cost_usd;
    let delta_cost_pct = pct_delta(delta_cost_usd, local_stats.total_cost_usd);
    let (billed_tokens_opt, delta_tokens, delta_tokens_pct) = if parsed.has_tokens {
        let diff = i128::from(billed_stats.total_tokens) - i128::from(local_stats.total_tokens);
        let diff_i64 = i64::try_from(diff).unwrap_or(if diff < 0 { i64::MIN } else { i64::MAX });
        let tok_pct = if local_stats.total_tokens > 0 {
            Some(
                ((billed_stats.total_tokens as f64 - local_stats.total_tokens as f64)
                    / local_stats.total_tokens as f64)
                    * 100.0,
            )
        } else {
            None
        };
        (Some(billed_stats.total_tokens), Some(diff_i64), tok_pct)
    } else {
        (None, None, None)
    };

    let diagnostics = build_diagnostics(&DiagnosticInput {
        parsed,
        local_requests: local_stats.total_requests,
        local_unpriced_requests: local_stats.unpriced_requests,
        local_cache_read_tokens: local_stats.cache_read_tokens,
        local_cache_write_tokens: local_stats.cache_write_tokens,
        local_models_seen: &local_stats.models_seen,
        free_or_included_rows: billed_stats.free_or_included_rows,
        unmatched_csv_models: &unmatched_csv_models,
        unmatched_local_models: &unmatched_local_models,
        missing_local_dates: &missing_local_dates,
        missing_billed_dates: &missing_billed_dates,
        delta_cost_usd,
        delta_cost_pct,
        pricing_available,
        no_cost: opts.no_cost,
    });

    ReconcileReport {
        schema_version: 1,
        csv_path: opts.csv_path.display().to_string(),
        requested_provider: opts.provider.as_str().to_string(),
        detected_provider: parsed.detected_provider.as_str().to_string(),
        local_providers: opts.local_providers.clone(),
        window: ReconcileWindow {
            since,
            until,
            csv_min_date: parsed.min_date,
            csv_max_date: parsed.max_date,
        },
        summary: ReconcileSummary {
            local_tokens: local_stats.total_tokens,
            billed_tokens: billed_tokens_opt,
            delta_tokens,
            delta_tokens_pct,
            local_cost_usd: local_stats.total_cost_usd,
            billed_cost_usd: billed_stats.total_cost_usd,
            delta_cost_usd,
            delta_cost_pct,
            local_requests: local_stats.total_requests,
            billed_rows: billed_stats.total_rows,
            csv_has_tokens: parsed.has_tokens,
            csv_has_models: parsed.has_models,
            pricing_available,
        },
        by_date,
        by_model,
        unmatched_csv_models,
        unmatched_local_models,
        missing_local_dates,
        missing_billed_dates,
        diagnostics,
    }
}

#[derive(Default)]
struct DateBucket {
    local_tokens: u64,
    billed_tokens: u64,
    local_cost_usd: f64,
    billed_cost_usd: f64,
    local_requests: u64,
    billed_rows: u64,
}

#[derive(Default)]
struct ModelBucket {
    local_tokens: u64,
    billed_tokens: u64,
    local_cost_usd: f64,
    billed_cost_usd: f64,
    local_requests: u64,
    billed_rows: u64,
    in_local: bool,
    in_csv: bool,
}

struct DiagnosticInput<'a> {
    parsed: &'a ParsedBillingCsv,
    local_requests: u64,
    local_unpriced_requests: u64,
    local_cache_read_tokens: u64,
    local_cache_write_tokens: u64,
    local_models_seen: &'a BTreeSet<String>,
    free_or_included_rows: u64,
    unmatched_csv_models: &'a [String],
    unmatched_local_models: &'a [String],
    missing_local_dates: &'a [NaiveDate],
    missing_billed_dates: &'a [NaiveDate],
    delta_cost_usd: f64,
    delta_cost_pct: Option<f64>,
    pricing_available: bool,
    no_cost: bool,
}

fn build_diagnostics(d: &DiagnosticInput<'_>) -> Vec<String> {
    let mut notes = Vec::new();

    if d.parsed.skipped_malformed_rows > 0 {
        notes.push(format!(
            "Skipped {} malformed CSV row(s) that could not be parsed.",
            d.parsed.skipped_malformed_rows
        ));
    }
    if !d.parsed.has_tokens {
        notes.push(
            "Billing CSV reports spend/quantities without per-token columns; token columns show local-only totals."
                .to_string(),
        );
    }
    if !d.parsed.has_models && !d.local_models_seen.is_empty() {
        let local_list: Vec<&str> = d.local_models_seen.iter().map(String::as_str).collect();
        notes.push(format!(
            "Billing CSV has no model column; per-model breakdown omitted (local models in window: {}).",
            local_list.join(", ")
        ));
    }
    if !d.unmatched_csv_models.is_empty() {
        notes.push(format!(
            "Unmatched CSV model(s) not present in local logs: {} (may be from another machine, web UI, or deleted transcripts).",
            d.unmatched_csv_models.join(", ")
        ));
    }
    if !d.unmatched_local_models.is_empty() {
        notes.push(format!(
            "Unmatched local model(s) absent from billing CSV: {} (may belong to a different billing account or provider).",
            d.unmatched_local_models.join(", ")
        ));
    }
    if !d.missing_local_dates.is_empty() {
        let date_strs: Vec<String> = d
            .missing_local_dates
            .iter()
            .map(ToString::to_string)
            .collect();
        notes.push(format!(
            "Missing local logs on {} billed date(s): {}.",
            d.missing_local_dates.len(),
            date_strs.join(", ")
        ));
    }
    if !d.missing_billed_dates.is_empty() {
        let date_strs: Vec<String> = d
            .missing_billed_dates
            .iter()
            .map(ToString::to_string)
            .collect();
        notes.push(format!(
            "Local usage recorded on {} date(s) with no matching CSV rows: {}.",
            d.missing_billed_dates.len(),
            date_strs.join(", ")
        ));
    }
    if d.free_or_included_rows > 0 {
        notes.push(format!(
            "CSV contains {} zero-cost, included, or discounted row(s); local catalog pricing may still attribute standard API rates.",
            d.free_or_included_rows
        ));
    }
    if d.local_cache_read_tokens + d.local_cache_write_tokens > 0
        && (d.delta_cost_usd.abs() >= 0.01 || d.delta_cost_pct.is_some_and(|p| p.abs() >= 5.0))
    {
        notes.push(format!(
            "Cache-pricing variance may explain part of the cost delta: local logs record {} cache-read and {} cache-write tokens.",
            format_tokens(d.local_cache_read_tokens),
            format_tokens(d.local_cache_write_tokens)
        ));
    }
    if d.local_unpriced_requests > 0 {
        notes.push(format!(
            "{} of {} local request(s) were unpriced in the catalog, understating local cost.",
            d.local_unpriced_requests, d.local_requests
        ));
    }
    if !d.no_cost && !d.pricing_available && d.local_requests > 0 {
        notes.push(
            "Pricing catalog unavailable during reconciliation; local costs reflect only provider-reported records."
                .to_string(),
        );
    }

    notes
}

#[must_use]
fn pct_delta(delta: f64, baseline: f64) -> Option<f64> {
    if baseline > 0.0 {
        Some((delta / baseline) * 100.0)
    } else {
        None
    }
}

pub(crate) fn parse_billing_csv(
    path: &Path,
    requested: CsvProvider,
    tz: TimezoneMode,
) -> anyhow::Result<ParsedBillingCsv> {
    let file = File::open(path)
        .with_context(|| format!("failed to open billing CSV '{}'", path.display()))?;
    let reader = BufReader::with_capacity(64 * 1024, file);
    parse_billing_csv_reader(reader, requested, tz)
}

pub(crate) fn parse_billing_csv_reader<R: std::io::BufRead>(
    reader: R,
    requested: CsvProvider,
    tz: TimezoneMode,
) -> anyhow::Result<ParsedBillingCsv> {
    let mut csv = CsvReader::new(reader);
    let Some(header_row) = csv.next_record()? else {
        bail!("billing CSV is empty");
    };
    let header = CsvHeader::from_row(&header_row);
    if header.is_empty() || header.columns().iter().all(|c| c.trim().is_empty()) {
        bail!("billing CSV header is empty");
    }

    let detected_provider = match requested {
        CsvProvider::Auto => detect_csv_provider(&header)?,
        explicit => {
            validate_schema_basics(&header)?;
            explicit
        }
    };

    let mut rows = Vec::new();
    let mut skipped_malformed_rows = 0_usize;
    let mut has_tokens = false;
    let mut has_models = false;

    while let Some(raw_row) = csv.next_record()? {
        if raw_row.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        match parse_billing_row(detected_provider, &header, &raw_row, tz) {
            Some(parsed) => {
                if parsed.has_token_value {
                    has_tokens = true;
                }
                if parsed.row.model.is_some() {
                    has_models = true;
                }
                rows.push(parsed.row);
            }
            None => {
                skipped_malformed_rows += 1;
            }
        }
    }

    if rows.is_empty() {
        if skipped_malformed_rows > 0 {
            bail!(
                "no valid rows parsed from billing CSV ({skipped_malformed_rows} malformed row(s))"
            );
        }
        bail!("billing CSV contains header only and no data rows");
    }

    let mut min_date = rows[0].date;
    let mut max_date = rows[0].date;
    for r in &rows[1..] {
        min_date = min_date.min(r.date);
        max_date = max_date.max(r.date);
    }

    Ok(ParsedBillingCsv {
        detected_provider,
        rows,
        min_date,
        max_date,
        has_tokens,
        has_models,
        skipped_malformed_rows,
    })
}

const DATE_ALIASES: &[&str] = &[
    "usage_date_utc",
    "usage_date",
    "start_time_iso",
    "start_time",
    "billing_date",
    "timestamp",
    "date",
    "date_utc",
    "day",
    "created_at",
    "time",
    "ts",
    "period",
];

const MODEL_ALIASES: &[&str] = &[
    "model",
    "model_name",
    "model_id",
    "snapshot",
    "copilot_model",
    "deployment",
];

const COST_ALIASES_DEFAULT: &[&str] = &[
    "cost_usd",
    "amount_usd",
    "total_cost_usd",
    "line_item_cost",
    "cost",
    "amount",
    "total_cost",
    "net_amount",
    "gross_amount",
    "usd",
    "price",
];

const COST_ALIASES_GITHUB: &[&str] = &[
    "net_amount",
    "cost_usd",
    "cost",
    "amount_usd",
    "amount",
    "gross_amount",
    "total_cost_usd",
    "total_cost",
    "usd",
    "price",
];

const INPUT_ALIASES: &[&str] = &[
    "input_tokens",
    "uncached_input_tokens",
    "input_w_o_cache_write",
    "input_without_cache_write",
    "prompt_tokens",
    "n_context_tokens_total",
    "input",
];

const OUTPUT_ALIASES: &[&str] = &[
    "output_tokens",
    "completion_tokens",
    "n_generated_tokens_total",
    "output",
];

const CACHE_READ_ALIASES: &[&str] = &[
    "cache_read_input_tokens",
    "cache_read_tokens",
    "input_cached_tokens",
    "cached_tokens",
    "n_cached_context_tokens_total",
    "cache_read",
];

const CACHE_WRITE_ALIASES: &[&str] = &[
    "cache_creation_input_tokens",
    "cache_creation_tokens",
    "cache_write_tokens",
    "input_w_cache_write",
    "input_with_cache_write",
    "cache_write",
];

const THINKING_ALIASES: &[&str] = &["reasoning_tokens", "thinking_tokens"];

const TOTAL_TOKEN_ALIASES: &[&str] = &["total_tokens", "tokens", "token_count"];

fn validate_schema_basics(header: &CsvHeader) -> anyhow::Result<()> {
    if !header.has_any(DATE_ALIASES) {
        bail!(
            "unrecognized CSV schema: missing date/timestamp column (found: {})",
            header.columns().join(", ")
        );
    }
    let has_any_metric = header.has_any(COST_ALIASES_DEFAULT)
        || header.has_any(INPUT_ALIASES)
        || header.has_any(OUTPUT_ALIASES)
        || header.has_any(TOTAL_TOKEN_ALIASES)
        || header.has_any(&["quantity", "cache_read_input_tokens", "cache_read"]);
    if !has_any_metric {
        bail!(
            "unrecognized CSV schema: missing token or cost columns (found: {})",
            header.columns().join(", ")
        );
    }
    Ok(())
}

/// Detect the billing CSV provider schema from normalized header columns.
#[must_use]
pub fn detect_csv_provider_from_header(header: &CsvHeader) -> Option<CsvProvider> {
    if !header.has_any(DATE_ALIASES) {
        return None;
    }

    if header.has_any(&[
        "usage_date_utc",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
        "uncached_input_tokens",
        "cache_creation_5m_input_tokens",
        "cache_creation_1h_input_tokens",
    ]) || (header.has_any(&["token_type", "usage_type"])
        && header.has_any(&["workspace", "workspace_id", "api_key_id", "model"]))
    {
        return Some(CsvProvider::Anthropic);
    }

    if header.has_any(&[
        "n_context_tokens_total",
        "n_generated_tokens_total",
        "input_cached_tokens",
        "n_cached_context_tokens_total",
        "start_time",
        "start_time_iso",
        "line_item_cost",
    ]) || (header.has_any(&["prompt_tokens"]) && header.has_any(&["completion_tokens"]))
    {
        return Some(CsvProvider::Openai);
    }

    if header.has_any(&[
        "gross_amount",
        "net_amount",
        "discount_amount",
        "applied_cost_per_quantity",
        "cost_center_name",
    ]) || (header.has_any(&["product"]) && header.has_any(&["sku"]))
        || (header.has_any(&["sku"]) && header.has_any(&["unit_type"]))
    {
        return Some(CsvProvider::Github);
    }

    if header.has_any(&[
        "max_mode",
        "input_w_cache_write",
        "input_w_o_cache_write",
        "input_with_cache_write",
        "input_without_cache_write",
    ]) || (header.has_any(&["kind"])
        && header.has_any(&["cache_read", "requests", "user", "model"]))
    {
        return Some(CsvProvider::Cursor);
    }

    if validate_schema_basics(header).is_ok() {
        return Some(CsvProvider::Generic);
    }

    None
}

fn detect_csv_provider(header: &CsvHeader) -> anyhow::Result<CsvProvider> {
    validate_schema_basics(header)?;
    detect_csv_provider_from_header(header).ok_or_else(|| {
        anyhow::anyhow!(
            "unrecognized CSV schema (columns: {})",
            header.columns().join(", ")
        )
    })
}

struct ParsedRowOutcome {
    row: BilledRow,
    has_token_value: bool,
}

fn parse_billing_row(
    provider: CsvProvider,
    header: &CsvHeader,
    raw_row: &[String],
    tz: TimezoneMode,
) -> Option<ParsedRowOutcome> {
    let date_raw = header.get_any(raw_row, DATE_ALIASES)?;
    let date = parse_csv_date(date_raw, tz)?;

    let model = header
        .get_any(raw_row, MODEL_ALIASES)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string);

    let cost_aliases = if provider == CsvProvider::Github {
        COST_ALIASES_GITHUB
    } else {
        COST_ALIASES_DEFAULT
    };

    let mut cost_usd = 0.0_f64;
    let mut is_free_or_included = false;
    if let Some(raw_cost) = header.get_any(raw_row, cost_aliases) {
        let parsed = parse_cost_cell(raw_cost)?;
        cost_usd = parsed.amount;
        is_free_or_included = parsed.is_free_or_included;
    }

    if let Some(kind) = header.get_any(raw_row, &["kind"]) {
        let lower = kind.trim().to_ascii_lowercase();
        if lower.contains("included") || lower.contains("errored") || lower.contains("free") {
            is_free_or_included = true;
        }
    }
    if provider == CsvProvider::Github {
        if let (Some(gross_raw), Some(net_raw)) = (
            header.get(raw_row, "gross_amount"),
            header.get(raw_row, "net_amount"),
        ) {
            if let (Some(gross), Some(net)) = (parse_cost_cell(gross_raw), parse_cost_cell(net_raw))
            {
                if gross.amount > 0.0 && net.amount == 0.0 {
                    is_free_or_included = true;
                }
            }
        }
    }

    let (total_tokens, has_token_value) = extract_row_tokens(provider, header, raw_row)?;

    if cost_usd == 0.0 && total_tokens > 0 {
        is_free_or_included = true;
    }

    Some(ParsedRowOutcome {
        row: BilledRow {
            date,
            model,
            total_tokens,
            cost_usd,
            is_free_or_included,
        },
        has_token_value,
    })
}

fn extract_row_tokens(
    provider: CsvProvider,
    header: &CsvHeader,
    raw_row: &[String],
) -> Option<(u64, bool)> {
    let has_separate_io = header.has_any(INPUT_ALIASES) || header.has_any(OUTPUT_ALIASES);

    if provider == CsvProvider::Anthropic
        && !has_separate_io
        && header.has_any(&["token_type", "usage_type"])
        && header.has_any(TOTAL_TOKEN_ALIASES)
    {
        let raw_tok = header.get_any(raw_row, TOTAL_TOKEN_ALIASES)?;
        let tokens = parse_token_cell(raw_tok)?;
        return Some((tokens, true));
    }

    let total_col = match header.get_any(raw_row, TOTAL_TOKEN_ALIASES) {
        Some(s) if !s.trim().is_empty() => Some(parse_token_cell(s)?),
        _ => None,
    };

    let mut saw_any_token_col = total_col.is_some();
    let mut sum = 0_u64;

    for aliases in [
        INPUT_ALIASES,
        OUTPUT_ALIASES,
        CACHE_READ_ALIASES,
        CACHE_WRITE_ALIASES,
        THINKING_ALIASES,
    ] {
        if let Some(cell) = header.get_any(raw_row, aliases) {
            saw_any_token_col = true;
            if !cell.trim().is_empty() {
                let val = parse_token_cell(cell)?;
                sum = sum.saturating_add(val);
            }
        }
    }

    for extra_cw in [
        "cache_creation_5m_input_tokens",
        "cache_creation_1h_input_tokens",
    ] {
        if let Some(cell) = header.get(raw_row, extra_cw) {
            if !cell.trim().is_empty() {
                let val = parse_token_cell(cell)?;
                sum = sum.saturating_add(val);
                saw_any_token_col = true;
            }
        }
    }

    if let Some(total) = total_col {
        return Some((total, true));
    }
    if saw_any_token_col {
        return Some((sum, true));
    }

    if provider == CsvProvider::Github {
        if let Some(unit) = header.get_any(raw_row, &["unit_type"]) {
            if unit.trim().to_ascii_lowercase().contains("token") {
                if let Some(qty) = header.get_any(raw_row, &["quantity"]) {
                    let tokens = parse_token_cell(qty)?;
                    return Some((tokens, true));
                }
            }
        }
    }

    Some((0, false))
}

#[must_use]
fn parse_csv_date(raw: &str, tz: TimezoneMode) -> Option<NaiveDate> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(dt) = timestamp::parse_timestamp(trimmed) {
        return Some(timestamp::date_for(dt, tz));
    }

    if trimmed.len() == 10 {
        if let Ok(d) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
            return Some(d);
        }
        if let Ok(d) = NaiveDate::parse_from_str(trimmed, "%Y/%m/%d") {
            return Some(d);
        }
        if let Ok(d) = NaiveDate::parse_from_str(trimmed, "%m/%d/%Y") {
            return Some(d);
        }
    }

    let without_utc = trimmed
        .strip_suffix(" UTC")
        .or_else(|| trimmed.strip_suffix(" utc"))
        .unwrap_or(trimmed);
    let rfc_candidate = if without_utc.contains(' ') && !without_utc.contains('T') {
        format!("{}Z", without_utc.replacen(' ', "T", 1))
    } else if without_utc.contains('T') && !without_utc.ends_with('Z') && !without_utc.contains('+')
    {
        format!("{without_utc}Z")
    } else {
        without_utc.to_string()
    };

    if let Some(dt) = timestamp::parse_timestamp(&rfc_candidate) {
        return Some(timestamp::date_for(dt, tz));
    }

    if let Ok(ndt) = NaiveDateTime::parse_from_str(without_utc, "%Y-%m-%d %H:%M:%S") {
        return Some(timestamp::date_for(ndt.and_utc(), tz));
    }

    None
}

struct ParsedCost {
    amount: f64,
    is_free_or_included: bool,
}

#[must_use]
fn parse_cost_cell(raw: &str) -> Option<ParsedCost> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.is_empty() || matches!(lower.as_str(), "-" | "--" | "n/a" | "included" | "free") {
        return Some(ParsedCost {
            amount: 0.0,
            is_free_or_included: true,
        });
    }

    let cleaned = trimmed.trim_start_matches('$').trim().replace(',', "");
    let amount = cleaned.parse::<f64>().ok()?;
    if !amount.is_finite() {
        return None;
    }
    Some(ParsedCost {
        amount,
        is_free_or_included: amount == 0.0,
    })
}

#[must_use]
fn parse_token_cell(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "-" || trimmed == "--" {
        return Some(0);
    }
    let cleaned = trimmed.replace(',', "");
    if let Ok(n) = cleaned.parse::<u64>() {
        return Some(n);
    }
    if let Ok(f) = cleaned.parse::<f64>() {
        if f.is_finite() && f >= 0.0 && f.fract() == 0.0 {
            return Some(f as u64);
        }
    }
    None
}

/// Print a [`ReconcileReport`] in the requested output format.
pub fn print_reconcile(report: &ReconcileReport, format: OutputFormat) {
    match format {
        OutputFormat::Json => match serde_json::to_string_pretty(report) {
            Ok(json) => println!("{json}"),
            Err(err) => eprintln!("[tokemon] Error serializing reconciliation report: {err}"),
        },
        OutputFormat::Markdown => println!("{}", render_reconcile_markdown(report)),
        OutputFormat::Table | OutputFormat::Csv | OutputFormat::Toon => {
            println!("{}", render_reconcile_table(report, use_color()));
        }
    }
}

#[must_use]
fn format_opt_tokens(val: Option<u64>) -> String {
    match val {
        Some(n) => format_tokens(n),
        None => "—".to_string(),
    }
}

#[must_use]
fn format_opt_tokens_styled(val: Option<u64>, color: bool) -> String {
    match val {
        Some(n) => format_tokens_styled(n, color),
        None => dim("—", color),
    }
}

#[must_use]
fn format_signed_cost_delta(delta: f64) -> String {
    let rounded = (delta * 10_000.0).round() / 10_000.0;
    if rounded == 0.0 {
        "$0.00".to_string()
    } else if rounded > 0.0 {
        format!("+{}", format_cost(rounded))
    } else {
        format!("-{}", format_cost(-rounded))
    }
}

#[must_use]
fn format_signed_cost_delta_styled(delta: f64, color: bool) -> String {
    let s = format_signed_cost_delta(delta);
    if !color {
        return s;
    }
    let rounded = (delta * 10_000.0).round() / 10_000.0;
    if rounded == 0.0 {
        green(&s, true)
    } else if rounded.abs() > 1.0 {
        red(&s, true)
    } else {
        yellow(&s, true)
    }
}

#[must_use]
fn format_signed_pct(pct: Option<f64>) -> String {
    match pct {
        Some(p) if p.abs() < 0.05 => "0.0%".to_string(),
        Some(p) if p > 0.0 => format!("+{p:.1}%"),
        Some(p) => format!("{p:.1}%"),
        None => "—".to_string(),
    }
}

/// Render a [`ReconcileReport`] as styled terminal tables.
#[must_use]
pub fn render_reconcile_table(report: &ReconcileReport, color: bool) -> String {
    let mut sections = Vec::new();

    let scope_str = if report.local_providers.is_empty() {
        "all local sources".to_string()
    } else {
        report.local_providers.join(", ")
    };
    sections.push(format!(
        "Billing CSV: {} | Schema: {} | Window: {}..{} | Local: {}",
        report.csv_path,
        report.detected_provider,
        report.window.since,
        report.window.until,
        scope_str
    ));

    sections.push(render_date_table(report, color));

    if !report.by_model.is_empty() {
        sections.push(bold("Model Breakdown:", color));
        sections.push(render_model_table(report, color));
    }

    if !report.diagnostics.is_empty() {
        sections.push(bold("Diagnostics:", color));
        for note in &report.diagnostics {
            sections.push(format!("  - {note}"));
        }
    }

    sections.join("\n")
}

fn render_date_table(report: &ReconcileReport, color: bool) -> String {
    let mut header = vec![
        "Date".to_string(),
        "Local Tokens".to_string(),
        "Billed Tokens".to_string(),
        "Local Cost".to_string(),
        "Billed Cost".to_string(),
        "Delta ($)".to_string(),
        "Delta (%)".to_string(),
    ];
    style_header(&mut header, color);

    let mut builder = Builder::default();
    builder.push_record(header);

    for row in &report.by_date {
        builder.push_record([
            row.date.format("%Y-%m-%d").to_string(),
            format_tokens_styled(row.local_tokens, color),
            format_opt_tokens_styled(row.billed_tokens, color),
            format_cost_styled_for(row.local_cost_usd, CostScale::Daily { budget: None }, color),
            format_cost_styled_for(
                row.billed_cost_usd,
                CostScale::Daily { budget: None },
                color,
            ),
            format_signed_cost_delta_styled(row.delta_cost_usd, color),
            format_signed_pct(row.delta_cost_pct),
        ]);
    }

    let mut total_row = vec![
        "TOTAL".to_string(),
        format_tokens(report.summary.local_tokens),
        format_opt_tokens(report.summary.billed_tokens),
        format_cost(report.summary.local_cost_usd),
        format_cost(report.summary.billed_cost_usd),
        format_signed_cost_delta(report.summary.delta_cost_usd),
        format_signed_pct(report.summary.delta_cost_pct),
    ];
    bold_row(&mut total_row, color);
    builder.push_record(total_row);

    builder
        .build()
        .with(Style::rounded())
        .with(Modify::new(Columns::new(1..)).with(Alignment::right()))
        .to_string()
}

#[must_use]
fn format_model_reconcile_label(row: &ModelReconciliation) -> String {
    match (row.in_local, row.in_csv) {
        (false, true) => format!("{} (csv only)", row.model),
        (true, false) => format!("{} (local only)", row.model),
        (true, true) | (false, false) => row.model.clone(),
    }
}

fn render_model_table(report: &ReconcileReport, color: bool) -> String {
    let mut header = vec![
        "Model".to_string(),
        "Local Tokens".to_string(),
        "Billed Tokens".to_string(),
        "Local Cost".to_string(),
        "Billed Cost".to_string(),
        "Delta ($)".to_string(),
        "Delta (%)".to_string(),
    ];
    style_header(&mut header, color);

    let mut builder = Builder::default();
    builder.push_record(header);

    for row in &report.by_model {
        builder.push_record([
            format_model_reconcile_label(row),
            format_tokens_styled(row.local_tokens, color),
            format_opt_tokens_styled(row.billed_tokens, color),
            format_cost_styled_for(row.local_cost_usd, CostScale::Item, color),
            format_cost_styled_for(row.billed_cost_usd, CostScale::Item, color),
            format_signed_cost_delta_styled(row.delta_cost_usd, color),
            format_signed_pct(row.delta_cost_pct),
        ]);
    }

    builder
        .build()
        .with(Style::rounded())
        .with(Modify::new(Columns::new(1..)).with(Alignment::right()))
        .to_string()
}

/// Render a [`ReconcileReport`] as GitHub-flavored Markdown.
#[must_use]
pub fn render_reconcile_markdown(report: &ReconcileReport) -> String {
    let mut lines = Vec::new();
    lines.push("## Billing Reconciliation Report".to_string());
    lines.push(String::new());
    lines.push(format!(
        "- **CSV:** `{}` | **Schema:** `{}` | **Window:** `{}..{}`",
        report.csv_path, report.detected_provider, report.window.since, report.window.until
    ));
    lines.push(String::new());

    lines.push("### By Date".to_string());
    lines.push(String::new());
    lines.push(
        "| Date | Local Tokens | Billed Tokens | Local Cost | Billed Cost | Delta ($) | Delta (%) |"
            .to_string(),
    );
    lines.push("| :--- | ---: | ---: | ---: | ---: | ---: | ---: |".to_string());
    for row in &report.by_date {
        lines.push(format!(
            "| {} | {} | {} | {} | {} | {} | {} |",
            row.date.format("%Y-%m-%d"),
            format_tokens(row.local_tokens),
            format_opt_tokens(row.billed_tokens),
            format_cost(row.local_cost_usd),
            format_cost(row.billed_cost_usd),
            format_signed_cost_delta(row.delta_cost_usd),
            format_signed_pct(row.delta_cost_pct),
        ));
    }
    lines.push(format!(
        "| **TOTAL** | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** |",
        format_tokens(report.summary.local_tokens),
        format_opt_tokens(report.summary.billed_tokens),
        format_cost(report.summary.local_cost_usd),
        format_cost(report.summary.billed_cost_usd),
        format_signed_cost_delta(report.summary.delta_cost_usd),
        format_signed_pct(report.summary.delta_cost_pct),
    ));

    if !report.by_model.is_empty() {
        lines.push(String::new());
        lines.push("### By Model".to_string());
        lines.push(String::new());
        lines.push(
            "| Model | Local Tokens | Billed Tokens | Local Cost | Billed Cost | Delta ($) | Delta (%) |"
                .to_string(),
        );
        lines.push("| :--- | ---: | ---: | ---: | ---: | ---: | ---: |".to_string());
        for row in &report.by_model {
            lines.push(format!(
                "| {} | {} | {} | {} | {} | {} | {} |",
                format_model_reconcile_label(row).replace('|', "\\|"),
                format_tokens(row.local_tokens),
                format_opt_tokens(row.billed_tokens),
                format_cost(row.local_cost_usd),
                format_cost(row.billed_cost_usd),
                format_signed_cost_delta(row.delta_cost_usd),
                format_signed_pct(row.delta_cost_pct),
            ));
        }
    }

    if !report.diagnostics.is_empty() {
        lines.push(String::new());
        lines.push("### Diagnostics".to_string());
        lines.push(String::new());
        for note in &report.diagnostics {
            lines.push(format!("- {note}"));
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use std::borrow::Cow;

    fn make_record(
        ts: &str,
        provider: &'static str,
        model: &str,
        input: u64,
        output: u64,
        cache_read: u64,
        cost_usd: Option<f64>,
    ) -> Record {
        Record {
            timestamp: timestamp::parse_timestamp(ts).expect("valid ts"),
            provider: Cow::Borrowed(provider),
            model: Some(model.to_string()),
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd,
            message_id: None,
            request_id: None,
            session_id: None,
        }
    }

    fn base_opts(provider: CsvProvider) -> ReconcileOptions {
        ReconcileOptions {
            csv_path: PathBuf::from("billing.csv"),
            provider,
            local_providers: Vec::new(),
            since: None,
            until: None,
            no_cost: false,
            offline: true,
            refresh: false,
            reparse: false,
            timezone: TimezoneMode::Utc,
        }
    }

    #[test]
    fn reconciles_anthropic_cost_and_usage_csv_and_auto_detects() {
        let csv = "\
usage_date_utc,workspace,model,token_type,tokens,cost_usd\n\
2026-03-10,default,claude-sonnet-4-20250514,uncached_input_tokens,1000,0.003\n\
2026-03-10,default,claude-sonnet-4-20250514,output_tokens,500,0.0075\n\
2026-03-11,default,claude-opus-4-6,cache_read_input_tokens,2000,0.001\n";

        let local = vec![make_record(
            "2026-03-10T15:00:00Z",
            "claude-code",
            "claude-sonnet-4",
            1000,
            500,
            0,
            Some(0.0105),
        )];

        let report =
            reconcile_csv_str_with_records(csv, &base_opts(CsvProvider::Auto), &local, true)
                .expect("reconcile anthropic");

        assert_eq!(report.detected_provider, "anthropic");
        assert_eq!(report.summary.local_tokens, 1500);
        assert_eq!(report.summary.billed_tokens, Some(3500));
        assert!((report.summary.billed_cost_usd - 0.0115).abs() < 1e-9);
        assert!((report.summary.local_cost_usd - 0.0105).abs() < 1e-9);
        assert_eq!(report.unmatched_csv_models, vec!["claude-opus-4-6"]);
        assert_eq!(
            report.missing_local_dates,
            vec![NaiveDate::from_ymd_opt(2026, 3, 11).unwrap()]
        );
    }

    #[test]
    fn reconciles_openai_csv_with_unix_start_time() {
        // 2026-03-12T00:00:00Z = 1773273600
        let csv = "\
start_time,model,input_tokens,input_cached_tokens,output_tokens,cost_usd\n\
1773273600,gpt-4o-2024-08-06,800,200,300,0.012\n";

        let local = vec![make_record(
            "2026-03-12T10:00:00Z",
            "codex",
            "gpt-4o",
            800,
            300,
            200,
            Some(0.010),
        )];

        let report =
            reconcile_csv_str_with_records(csv, &base_opts(CsvProvider::Auto), &local, true)
                .expect("reconcile openai");

        assert_eq!(report.detected_provider, "openai");
        assert_eq!(report.by_date.len(), 1);
        assert_eq!(
            report.by_date[0].date,
            NaiveDate::from_ymd_opt(2026, 3, 12).unwrap()
        );
        assert_eq!(report.summary.local_tokens, 1300);
        assert_eq!(report.summary.billed_tokens, Some(1300));
        assert!((report.summary.delta_cost_usd - 0.002).abs() < 1e-9);
    }

    #[test]
    fn reconciles_cursor_dashboard_csv_including_free_rows() {
        let csv = "\
Date,User,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost\n\
\"2026-03-13T11:00:00Z\",u@ex.com,Included,claude-sonnet-4,No,500,1000,2000,400,3900,Included\n\
\"2026-03-13T12:00:00Z\",u@ex.com,On-Demand,claude-sonnet-4,No,0,1000,0,200,1200,$0.006\n";

        let local = vec![make_record(
            "2026-03-13T12:05:00Z",
            "cursor",
            "claude-sonnet-4",
            2000,
            600,
            2000,
            Some(0.020),
        )];

        let report =
            reconcile_csv_str_with_records(csv, &base_opts(CsvProvider::Auto), &local, true)
                .expect("reconcile cursor");

        assert_eq!(report.detected_provider, "cursor");
        assert_eq!(report.summary.billed_tokens, Some(5100));
        assert!((report.summary.billed_cost_usd - 0.006).abs() < 1e-9);
        assert!(report
            .diagnostics
            .iter()
            .any(|d| d.contains("zero-cost, included, or discounted")));
    }

    #[test]
    fn reconciles_github_copilot_billing_csv_without_tokens_or_models() {
        let csv = "\
date,product,sku,quantity,unit_type,applied_cost_per_quantity,gross_amount,discount_amount,net_amount\n\
2026-03-14,copilot,copilot_premium_request,50,requests,0.04,2.00,2.00,0.00\n\
2026-03-15,copilot,copilot_premium_request,100,requests,0.04,4.00,0.00,4.00\n";

        let local = vec![make_record(
            "2026-03-15T09:00:00Z",
            "copilot",
            "claude-sonnet-4",
            5000,
            1000,
            0,
            Some(0.03),
        )];

        let report =
            reconcile_csv_str_with_records(csv, &base_opts(CsvProvider::Auto), &local, true)
                .expect("reconcile github");

        assert_eq!(report.detected_provider, "github");
        assert!(!report.summary.csv_has_tokens);
        assert!(!report.summary.csv_has_models);
        assert_eq!(report.summary.billed_tokens, None);
        assert!(report.by_model.is_empty());
        assert!((report.summary.billed_cost_usd - 4.0).abs() < 1e-9);
        assert!(report
            .diagnostics
            .iter()
            .any(|d| d.contains("without per-token columns")));
        assert!(report
            .diagnostics
            .iter()
            .any(|d| d.contains("zero-cost, included, or discounted")));
    }

    #[test]
    fn reconciles_generic_csv_and_renders_outputs() {
        let csv = "\
Date,Model,Total Tokens,Amount (USD)\n\
2026-03-16,gemini-2.5-flash,10000,0.05\n";

        let local = vec![make_record(
            "2026-03-16T08:00:00Z",
            "gemini",
            "gemini-2.5-flash",
            8000,
            2000,
            0,
            Some(0.04),
        )];

        let report =
            reconcile_csv_str_with_records(csv, &base_opts(CsvProvider::Auto), &local, true)
                .expect("reconcile generic");

        assert_eq!(report.detected_provider, "generic");
        assert_eq!(report.summary.local_tokens, 10_000);
        assert_eq!(report.summary.billed_tokens, Some(10_000));
        assert!((report.summary.delta_cost_usd - 0.01).abs() < 1e-9);

        let table = render_reconcile_table(&report, false);
        assert!(table.contains("2026-03-16"));
        assert!(table.contains("+$0.01"));
        assert!(table.contains("gemini-2.5-flash"));

        let md = render_reconcile_markdown(&report);
        assert!(md.contains("| Date | Local Tokens |"));
        assert!(md.contains("| **TOTAL** |"));
        assert!(md.contains("### By Model"));
    }

    #[test]
    fn rejects_empty_header_only_and_malformed_csvs() {
        let opts = base_opts(CsvProvider::Auto);
        assert!(reconcile_csv_str_with_records("", &opts, &[], true).is_err());
        assert!(reconcile_csv_str_with_records("Date,Model,Cost\n", &opts, &[], true).is_err());
        assert!(reconcile_csv_str_with_records("Foo,Bar\n1,2\n", &opts, &[], true).is_err());
        assert!(reconcile_csv_str_with_records(
            "Date,Model,Cost\n\"unclosed,gpt-4o,1.00\n",
            &opts,
            &[],
            true
        )
        .is_err());
        assert!(reconcile_csv_str_with_records(
            "Date,Model,Cost\nnot-a-date,gpt-4o,not-a-cost\n",
            &opts,
            &[],
            true
        )
        .is_err());
    }

    #[test]
    fn format_signed_cost_delta_handles_negative_zero_and_positive() {
        assert_eq!(format_signed_cost_delta(0.0), "$0.00");
        assert_eq!(format_signed_cost_delta(-0.00001), "$0.00");
        assert_eq!(format_signed_cost_delta(1.25), "+$1.25");
        assert_eq!(format_signed_cost_delta(-1.25), "-$1.25");
        let _ = Utc::now();
    }
}
