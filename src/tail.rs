//! Live read-only multi-agent turn stream (`tokemon tail`).
//!
//! Discovers enabled provider sources, watches source directories via
//! `notify_debouncer_mini` with bounded polling fallback for SQLite WAL/SHM
//! sidecars, tracks incremental turns and streaming token deltas in memory,
//! and never writes to `usage.db` or provider log files.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use chrono::{DateTime, Local, NaiveDate, Utc};
use notify_debouncer_mini::{new_debouncer, DebouncedEventKind};
use serde::Serialize;

use crate::cli::{Cli, TailArgs, TailFormat};
use crate::config::{Config, TimezoneMode};
use crate::cost::PricingEngine;
use crate::currency;
use crate::dedup;
use crate::display;
use crate::paths;
use crate::pipeline;
use crate::render::cost_color::{cost_rgb, CostScale};
use crate::render::helpers;
use crate::source::{Source, SourceSet};
use crate::timestamp;
use crate::types::Record;

const MIN_POLL_INTERVAL_MS: u64 = 100;
const DEBOUNCE_DURATION: Duration = Duration::from_millis(150);

/// Runtime options for [`run_with_options`] and [`run_with_options_and_stop`].
#[derive(Debug, Clone)]
pub struct TailOptions {
    pub providers: Vec<String>,
    pub model_filter: Option<String>,
    pub since: Option<NaiveDate>,
    pub until: Option<NaiveDate>,
    pub last: usize,
    pub interval_ms: u64,
    pub once: bool,
    pub format: TailFormat,
    pub no_cost: bool,
    pub offline: bool,
    pub timezone: TimezoneMode,
    pub color: bool,
}

impl TailOptions {
    /// Construct [`TailOptions`] by merging global CLI flags, subcommand args, and [`Config`].
    #[must_use]
    pub fn from_cli_config(cli: &Cli, config: &Config, args: &TailArgs) -> Self {
        let providers = if cli.providers.is_empty() {
            config.providers.clone()
        } else {
            cli.providers.clone()
        };
        let format = match args.format {
            Some(fmt) => fmt,
            None => {
                if cli.json {
                    TailFormat::Ndjson
                } else {
                    TailFormat::Pretty
                }
            }
        };
        let last = if args.no_backlog { 0 } else { args.last };
        let color =
            matches!(format, TailFormat::Pretty | TailFormat::Compact) && helpers::use_color();

        Self {
            providers,
            model_filter: args.model.clone(),
            since: cli.since,
            until: cli.until,
            last,
            interval_ms: args.interval.max(MIN_POLL_INTERVAL_MS),
            once: args.once,
            format,
            no_cost: cli.no_cost || config.no_cost,
            offline: cli.offline || config.offline,
            timezone: config.timezone,
            color,
        }
    }
}

/// Kind of emitted stream event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TailEventKind {
    Turn,
    Delta,
}

/// Canonical USD machine-readable (and display-formatted) stream event.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TailEvent {
    pub event: TailEventKind,
    pub timestamp: DateTime<Utc>,
    pub provider: String,
    pub client: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub thinking_tokens: u64,
    pub total_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    pub delta_input_tokens: u64,
    pub delta_output_tokens: u64,
    pub delta_cache_tokens: u64,
    pub delta_thinking_tokens: u64,
    pub delta_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta_cost_usd: Option<f64>,
}

/// Snapshot payload printed for `tokemon tail --once --format json`.
#[derive(Debug, Serialize)]
struct TailSnapshotJson {
    generated_at: DateTime<Utc>,
    count: usize,
    turns: Vec<TailEvent>,
}

/// High-resolution file timestamp and length stamp for change detection.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawStamp {
    mtime_nanos: u128,
    len: u64,
}

/// Composite stamp covering a primary log/DB file, SQLite WAL/SHM siblings, and optional companion DBs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileStamp {
    primary: RawStamp,
    wal: Option<RawStamp>,
    shm: Option<RawStamp>,
    companion: Option<Box<FileStamp>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TurnKey {
    MsgReq {
        provider: String,
        message_id: String,
        request_id: String,
    },
    MsgInFile {
        provider: String,
        file: PathBuf,
        message_id: String,
        occurrence: usize,
    },
    Positional {
        provider: String,
        file: PathBuf,
        index: usize,
        timestamp_nanos: i64,
    },
}

#[derive(Debug, Clone, Copy)]
struct TurnSnapshot {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    thinking_tokens: u64,
    total_tokens: u64,
    cost_usd: Option<f64>,
}

impl TurnSnapshot {
    fn from_record(rec: &Record, no_cost: bool) -> Self {
        Self {
            input_tokens: rec.input_tokens,
            output_tokens: rec.output_tokens,
            cache_read_tokens: rec.cache_read_tokens,
            cache_creation_tokens: rec
                .cache_creation_tokens
                .saturating_add(rec.cache_creation_1h_tokens),
            thinking_tokens: rec.thinking_tokens,
            total_tokens: rec.total_tokens(),
            cost_usd: if no_cost { None } else { rec.cost_usd },
        }
    }

    fn total_cache_tokens(self) -> u64 {
        self.cache_read_tokens
            .saturating_add(self.cache_creation_tokens)
    }

    fn merge_max(&mut self, other: Self) {
        self.input_tokens = self.input_tokens.max(other.input_tokens);
        self.output_tokens = self.output_tokens.max(other.output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.max(other.cache_read_tokens);
        self.cache_creation_tokens = self.cache_creation_tokens.max(other.cache_creation_tokens);
        self.thinking_tokens = self.thinking_tokens.max(other.thinking_tokens);
        self.total_tokens = self.total_tokens.max(other.total_tokens);
        match (self.cost_usd, other.cost_usd) {
            (Some(a), Some(b)) => self.cost_usd = Some(a.max(b)),
            (None, Some(b)) => self.cost_usd = Some(b),
            _ => {}
        }
    }
}

#[derive(Default)]
struct TurnTracker {
    seen: HashMap<TurnKey, TurnSnapshot>,
}

impl TurnTracker {
    fn register_initial(
        &mut self,
        file: &Path,
        index: usize,
        occ_counts: &mut HashMap<(String, String), usize>,
        rec: &Record,
        no_cost: bool,
    ) {
        let key = build_turn_key(file, index, occ_counts, rec);
        let snap = TurnSnapshot::from_record(rec, no_cost);
        match self.seen.get_mut(&key) {
            Some(existing) => existing.merge_max(snap),
            None => {
                self.seen.insert(key, snap);
            }
        }
    }

    fn diff_file_records(
        &mut self,
        file: &Path,
        records: &[Record],
        no_cost: bool,
    ) -> Vec<TailEvent> {
        let mut occ_counts: HashMap<(String, String), usize> = HashMap::new();
        let mut events = Vec::new();

        for (idx, rec) in records.iter().enumerate() {
            let key = build_turn_key(file, idx, &mut occ_counts, rec);
            let curr = TurnSnapshot::from_record(rec, no_cost);

            match self.seen.get_mut(&key) {
                None => {
                    self.seen.insert(key, curr);
                    events.push(build_turn_event(rec, no_cost));
                }
                Some(prev) => {
                    let d_in = curr.input_tokens.saturating_sub(prev.input_tokens);
                    let d_out = curr.output_tokens.saturating_sub(prev.output_tokens);
                    let d_cache = curr
                        .total_cache_tokens()
                        .saturating_sub(prev.total_cache_tokens());
                    let d_think = curr.thinking_tokens.saturating_sub(prev.thinking_tokens);
                    let d_total = curr.total_tokens.saturating_sub(prev.total_tokens);

                    if d_total > 0 || d_in > 0 || d_out > 0 || d_cache > 0 || d_think > 0 {
                        let d_cost = if no_cost {
                            None
                        } else {
                            match (curr.cost_usd, prev.cost_usd) {
                                (Some(c), Some(p)) => Some((c - p).max(0.0)),
                                (Some(c), None) => Some(c.max(0.0)),
                                _ => None,
                            }
                        };
                        prev.merge_max(curr);
                        events.push(build_delta_event(
                            rec, no_cost, d_in, d_out, d_cache, d_think, d_total, d_cost,
                        ));
                    }
                }
            }
        }

        events
    }
}

fn build_turn_key(
    file: &Path,
    index: usize,
    occ_counts: &mut HashMap<(String, String), usize>,
    rec: &Record,
) -> TurnKey {
    let provider = rec.provider.to_string();
    match (&rec.message_id, &rec.request_id) {
        (Some(msg), Some(req)) => TurnKey::MsgReq {
            provider,
            message_id: msg.clone(),
            request_id: req.clone(),
        },
        (Some(msg), None) => {
            let entry = occ_counts
                .entry((provider.clone(), msg.clone()))
                .or_insert(0);
            let occ = *entry;
            *entry += 1;
            TurnKey::MsgInFile {
                provider,
                file: file.to_path_buf(),
                message_id: msg.clone(),
                occurrence: occ,
            }
        }
        (None, _) => {
            let ts_nanos = rec
                .timestamp
                .timestamp_nanos_opt()
                .unwrap_or_else(|| rec.timestamp.timestamp_millis().saturating_mul(1_000_000));
            TurnKey::Positional {
                provider,
                file: file.to_path_buf(),
                index,
                timestamp_nanos: ts_nanos,
            }
        }
    }
}

#[must_use]
fn display_model_name(raw_model: Option<&str>) -> String {
    match raw_model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => display::display_model(m),
        None => "unknown".to_string(),
    }
}

#[must_use]
fn build_turn_event(rec: &Record, no_cost: bool) -> TailEvent {
    let cache_creation = rec
        .cache_creation_tokens
        .saturating_add(rec.cache_creation_1h_tokens);
    let total_cache = rec.cache_read_tokens.saturating_add(cache_creation);
    let total_tokens = rec.total_tokens();
    let cost_usd = if no_cost { None } else { rec.cost_usd };

    TailEvent {
        event: TailEventKind::Turn,
        timestamp: rec.timestamp,
        provider: rec.provider.to_string(),
        client: display::display_client(&rec.provider).into_owned(),
        model: display_model_name(rec.model.as_deref()),
        raw_model: rec.model.clone(),
        session_id: rec.session_id.clone(),
        input_tokens: rec.input_tokens,
        output_tokens: rec.output_tokens,
        cache_read_tokens: rec.cache_read_tokens,
        cache_creation_tokens: cache_creation,
        thinking_tokens: rec.thinking_tokens,
        total_tokens,
        cost_usd,
        delta_input_tokens: rec.input_tokens,
        delta_output_tokens: rec.output_tokens,
        delta_cache_tokens: total_cache,
        delta_thinking_tokens: rec.thinking_tokens,
        delta_tokens: total_tokens,
        delta_cost_usd: cost_usd,
    }
}

#[allow(clippy::too_many_arguments)]
#[must_use]
fn build_delta_event(
    rec: &Record,
    no_cost: bool,
    delta_input_tokens: u64,
    delta_output_tokens: u64,
    delta_cache_tokens: u64,
    delta_thinking_tokens: u64,
    delta_tokens: u64,
    delta_cost_usd: Option<f64>,
) -> TailEvent {
    let cache_creation = rec
        .cache_creation_tokens
        .saturating_add(rec.cache_creation_1h_tokens);
    let cost_usd = if no_cost { None } else { rec.cost_usd };

    TailEvent {
        event: TailEventKind::Delta,
        timestamp: rec.timestamp,
        provider: rec.provider.to_string(),
        client: display::display_client(&rec.provider).into_owned(),
        model: display_model_name(rec.model.as_deref()),
        raw_model: rec.model.clone(),
        session_id: rec.session_id.clone(),
        input_tokens: rec.input_tokens,
        output_tokens: rec.output_tokens,
        cache_read_tokens: rec.cache_read_tokens,
        cache_creation_tokens: cache_creation,
        thinking_tokens: rec.thinking_tokens,
        total_tokens: rec.total_tokens(),
        cost_usd,
        delta_input_tokens,
        delta_output_tokens,
        delta_cache_tokens,
        delta_thinking_tokens,
        delta_tokens,
        delta_cost_usd,
    }
}

#[must_use]
fn read_raw_stamp(path: &Path) -> Option<RawStamp> {
    let meta = fs::metadata(path).ok()?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(RawStamp {
        mtime_nanos,
        len: meta.len(),
    })
}

#[must_use]
fn is_sqlite_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("db")
                || ext.eq_ignore_ascii_case("vscdb")
                || ext.eq_ignore_ascii_case("sqlite")
                || ext.eq_ignore_ascii_case("sqlite3")
        })
}

#[must_use]
fn antigravity_companion_db(transcript_path: &Path) -> Option<PathBuf> {
    let logs = transcript_path.parent()?;
    if logs.file_name().and_then(|n| n.to_str()) != Some("logs") {
        return None;
    }
    let sys_gen = logs.parent()?;
    if sys_gen.file_name().and_then(|n| n.to_str()) != Some(".system_generated") {
        return None;
    }
    let conv_dir = sys_gen.parent()?;
    let conv_id = conv_dir.file_name()?;
    let brain_dir = conv_dir.parent()?;
    let root_dir = brain_dir.parent()?;
    let mut db_name = conv_id.to_os_string();
    db_name.push(".db");
    Some(root_dir.join("conversations").join(db_name))
}

#[must_use]
pub(crate) fn compute_file_stamp(provider_name: &str, path: &Path) -> Option<FileStamp> {
    let primary = read_raw_stamp(path)?;
    let (wal, shm) = if is_sqlite_path(path) {
        (
            read_raw_stamp(&paths::sqlite_sidecar_path(path, "-wal")),
            read_raw_stamp(&paths::sqlite_sidecar_path(path, "-shm")),
        )
    } else {
        (None, None)
    };
    let companion = if provider_name == "antigravity" {
        antigravity_companion_db(path)
            .and_then(|db_path| compute_file_stamp("sqlite", &db_path))
            .map(Box::new)
    } else {
        None
    };

    Some(FileStamp {
        primary,
        wal,
        shm,
        companion,
    })
}

#[must_use]
fn matches_filters(rec: &Record, opts: &TailOptions) -> bool {
    let d = timestamp::date_for(rec.timestamp, opts.timezone);
    if opts.since.is_some_and(|s| d < s) {
        return false;
    }
    if opts.until.is_some_and(|u| d > u) {
        return false;
    }

    if let Some(ref raw_filter) = opts.model_filter {
        let needle = raw_filter.trim().to_ascii_lowercase();
        if !needle.is_empty() {
            let raw = rec.model.as_deref().unwrap_or("unknown");
            let norm = display::normalize_model(raw);
            let disp = display::display_model(raw);
            let matched = raw.to_ascii_lowercase().contains(&needle)
                || norm.to_ascii_lowercase().contains(&needle)
                || disp.to_ascii_lowercase().contains(&needle);
            if !matched {
                return false;
            }
        }
    }

    true
}

#[must_use]
fn short_session_label(session_id: Option<&str>) -> Option<String> {
    let trimmed = session_id?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let short: String = trimmed.chars().take(10).collect();
    Some(short)
}

#[must_use]
fn format_ts(ts: DateTime<Utc>, tz: TimezoneMode, fmt: &str) -> String {
    match tz {
        TimezoneMode::Utc => ts.format(fmt).to_string(),
        TimezoneMode::Local => ts.with_timezone(&Local).format(fmt).to_string(),
        TimezoneMode::Iana(iana) => ts.with_timezone(&iana).format(fmt).to_string(),
    }
}

#[must_use]
fn format_event_cost(cost_usd: Option<f64>, color: bool) -> String {
    match cost_usd {
        Some(cost) => {
            let formatted = currency::format_cost_active(cost);
            if !color {
                return formatted;
            }
            match cost_rgb(cost, CostScale::Item) {
                Some((r, g, b)) => helpers::ansi_rgb(r, g, b, &formatted, true),
                None => helpers::dim(&formatted, true),
            }
        }
        None => helpers::dim("—", color),
    }
}

#[must_use]
pub(crate) fn format_tail_event(ev: &TailEvent, opts: &TailOptions) -> String {
    match opts.format {
        TailFormat::Pretty => format_pretty_event(ev, opts),
        TailFormat::Compact => format_compact_event(ev, opts),
        TailFormat::Json | TailFormat::Ndjson => {
            serde_json::to_string(ev).unwrap_or_else(|_| "{}".to_string())
        }
    }
}

#[must_use]
fn format_pretty_event(ev: &TailEvent, opts: &TailOptions) -> String {
    let ts_s = format_ts(ev.timestamp, opts.timezone, "%Y-%m-%d %H:%M:%S");
    let badge = helpers::cyan_bold(&format!("[{}]", ev.client), opts.color);
    let session = match short_session_label(ev.session_id.as_deref()) {
        Some(s) => format!(" ({s})"),
        None => String::new(),
    };

    let tokens_part = match ev.event {
        TailEventKind::Turn => {
            let cache_total = ev
                .cache_read_tokens
                .saturating_add(ev.cache_creation_tokens);
            let mut s = format!(
                "in:{} out:{} cache:{}",
                helpers::format_tokens_short(ev.input_tokens),
                helpers::format_tokens_short(ev.output_tokens),
                helpers::format_tokens_short(cache_total)
            );
            if ev.thinking_tokens > 0 {
                let _ = write!(
                    s,
                    " think:{}",
                    helpers::format_tokens_short(ev.thinking_tokens)
                );
            }
            s
        }
        TailEventKind::Delta => {
            let mut s = format!(
                "Δ +in:{} +out:{} +cache:{}",
                helpers::format_tokens_short(ev.delta_input_tokens),
                helpers::format_tokens_short(ev.delta_output_tokens),
                helpers::format_tokens_short(ev.delta_cache_tokens)
            );
            if ev.delta_thinking_tokens > 0 {
                let _ = write!(
                    s,
                    " +think:{}",
                    helpers::format_tokens_short(ev.delta_thinking_tokens)
                );
            }
            let _ = write!(
                s,
                " (tot:{})",
                helpers::format_tokens_short(ev.total_tokens)
            );
            s
        }
    };

    if opts.no_cost {
        format!("{ts_s}  {badge}  {}{session}  {tokens_part}", ev.model)
    } else {
        let cost_part = match ev.event {
            TailEventKind::Turn => format_event_cost(ev.cost_usd, opts.color),
            TailEventKind::Delta => match ev.delta_cost_usd {
                Some(dc) => {
                    let delta_str = format!("+{}", currency::format_cost_active(dc));
                    let styled_delta = if opts.color {
                        helpers::yellow(&delta_str, true)
                    } else {
                        delta_str
                    };
                    format!(
                        "{styled_delta} ({})",
                        format_event_cost(ev.cost_usd, opts.color)
                    )
                }
                None => helpers::dim("—", opts.color),
            },
        };
        format!(
            "{ts_s}  {badge}  {}{session}  {tokens_part}  {cost_part}",
            ev.model
        )
    }
}

#[must_use]
fn format_compact_event(ev: &TailEvent, opts: &TailOptions) -> String {
    let ts_s = format_ts(ev.timestamp, opts.timezone, "%H:%M:%S");
    let sess = short_session_label(ev.session_id.as_deref()).unwrap_or_else(|| "-".to_string());
    let tokens_part = match ev.event {
        TailEventKind::Turn => {
            let cache_total = ev
                .cache_read_tokens
                .saturating_add(ev.cache_creation_tokens);
            format!(
                "in={} out={} cache={}",
                helpers::format_tokens_short(ev.input_tokens),
                helpers::format_tokens_short(ev.output_tokens),
                helpers::format_tokens_short(cache_total)
            )
        }
        TailEventKind::Delta => format!(
            "Δ +in={} +out={} +cache={}",
            helpers::format_tokens_short(ev.delta_input_tokens),
            helpers::format_tokens_short(ev.delta_output_tokens),
            helpers::format_tokens_short(ev.delta_cache_tokens)
        ),
    };

    if opts.no_cost {
        format!("{ts_s} {} {} {sess} {tokens_part}", ev.provider, ev.model)
    } else {
        let cost_part = match ev.event {
            TailEventKind::Turn => format_event_cost(ev.cost_usd, opts.color),
            TailEventKind::Delta => match ev.delta_cost_usd {
                Some(dc) => format!("+{}", currency::format_cost_active(dc)),
                None => "—".to_string(),
            },
        };
        format!(
            "{ts_s} {} {} {sess} {tokens_part} {cost_part}",
            ev.provider, ev.model
        )
    }
}

fn write_line(out: &mut dyn Write, line: &str) -> anyhow::Result<bool> {
    if let Err(err) = writeln!(out, "{line}") {
        if err.kind() == ErrorKind::BrokenPipe {
            return Ok(false);
        }
        return Err(err.into());
    }
    if let Err(err) = out.flush() {
        if err.kind() == ErrorKind::BrokenPipe {
            return Ok(false);
        }
        return Err(err.into());
    }
    Ok(true)
}

fn emit_events(
    events: &[TailEvent],
    opts: &TailOptions,
    out: &mut dyn Write,
) -> anyhow::Result<bool> {
    for ev in events {
        let line = format_tail_event(ev, opts);
        if !write_line(out, &line)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn load_pricing_best_effort(opts: &TailOptions) -> Option<PricingEngine> {
    if opts.no_cost {
        return None;
    }
    match PricingEngine::load(opts.offline) {
        Ok(engine) => Some(engine),
        Err(err) => {
            eprintln!("[tokemon] Warning: pricing unavailable: {err}");
            None
        }
    }
}

fn parse_and_price_file(
    source: &dyn Source,
    path: &Path,
    pricing: Option<&PricingEngine>,
    no_cost: bool,
) -> Option<Vec<Record>> {
    match source.parse_file(path) {
        Ok(records) => {
            let mut deduped = dedup::deduplicate(records);
            if !no_cost {
                if let Some(engine) = pricing {
                    engine.apply_costs(&mut deduped);
                }
            }
            Some(deduped)
        }
        Err(err) => {
            eprintln!(
                "[tokemon] Warning: failed to parse {}: {err}",
                path.display()
            );
            None
        }
    }
}

struct InitialScanResult {
    file_stamps: HashMap<PathBuf, FileStamp>,
    tracker: TurnTracker,
    backlog: Vec<TailEvent>,
}

fn initial_scan(
    sources: &[&dyn Source],
    pricing: Option<&PricingEngine>,
    opts: &TailOptions,
) -> InitialScanResult {
    let mut file_stamps = HashMap::new();
    let mut tracker = TurnTracker::default();
    let mut all_matching_with_source: Vec<(PathBuf, usize, Record)> = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();

    for source in sources {
        for path in source.discover_files() {
            if !seen_paths.insert(path.clone()) {
                continue;
            }
            let Some(stamp) = compute_file_stamp(source.name(), &path) else {
                continue;
            };
            if let Some(records) = parse_and_price_file(*source, &path, pricing, opts.no_cost) {
                file_stamps.insert(path.clone(), stamp);
                let mut occ_counts: HashMap<(String, String), usize> = HashMap::new();
                for (idx, rec) in records.into_iter().enumerate() {
                    // Register ALL records in tracker so historical turns outside `--last`
                    // or `--model` are never misclassified as newly arriving turns later.
                    tracker.register_initial(&path, idx, &mut occ_counts, &rec, opts.no_cost);
                    if matches_filters(&rec, opts) {
                        all_matching_with_source.push((path.clone(), idx, rec));
                    }
                }
            }
        }
    }

    // Deduplicate across files on initial backlog snapshot while preserving chronological order.
    let mut filtered_records: Vec<Record> = all_matching_with_source
        .into_iter()
        .map(|(_, _, r)| r)
        .collect();
    filtered_records = dedup::deduplicate(filtered_records);
    filtered_records.sort_by(|a, b| {
        a.timestamp
            .cmp(&b.timestamp)
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    if opts.last == 0 {
        return InitialScanResult {
            file_stamps,
            tracker,
            backlog: Vec::new(),
        };
    }

    let start = filtered_records.len().saturating_sub(opts.last);
    let backlog = filtered_records[start..]
        .iter()
        .map(|rec| build_turn_event(rec, opts.no_cost))
        .collect();

    InitialScanResult {
        file_stamps,
        tracker,
        backlog,
    }
}

fn poll_changes(
    sources: &[&dyn Source],
    pricing: Option<&PricingEngine>,
    opts: &TailOptions,
    file_stamps: &mut HashMap<PathBuf, FileStamp>,
    tracker: &mut TurnTracker,
) -> Vec<TailEvent> {
    let mut current_files: HashSet<PathBuf> = HashSet::new();
    let mut emitted = Vec::new();

    for source in sources {
        for path in source.discover_files() {
            if !current_files.insert(path.clone()) {
                continue;
            }
            let Some(new_stamp) = compute_file_stamp(source.name(), &path) else {
                continue;
            };
            let changed = match file_stamps.get(&path) {
                Some(prev_stamp) => *prev_stamp != new_stamp,
                None => true,
            };
            if !changed {
                continue;
            }
            let Some(records) = parse_and_price_file(*source, &path, pricing, opts.no_cost) else {
                continue;
            };
            file_stamps.insert(path.clone(), new_stamp);
            let mut file_events = tracker.diff_file_records(&path, &records, opts.no_cost);
            file_events.retain(|ev| {
                let d = timestamp::date_for(ev.timestamp, opts.timezone);
                if opts.since.is_some_and(|s| d < s) {
                    return false;
                }
                if opts.until.is_some_and(|u| d > u) {
                    return false;
                }
                if let Some(ref raw_filter) = opts.model_filter {
                    let needle = raw_filter.trim().to_ascii_lowercase();
                    if !needle.is_empty() {
                        let raw = ev.raw_model.as_deref().unwrap_or("unknown");
                        let norm = display::normalize_model(raw);
                        let matched = raw.to_ascii_lowercase().contains(&needle)
                            || norm.to_ascii_lowercase().contains(&needle)
                            || ev.model.to_ascii_lowercase().contains(&needle);
                        if !matched {
                            return false;
                        }
                    }
                }
                true
            });
            emitted.extend(file_events);
        }
    }

    file_stamps.retain(|path, _| current_files.contains(path));
    emitted.sort_by(|a, b| a.timestamp.cmp(&b.timestamp));
    emitted
}

fn collect_existing_watch_dirs(sources: &[&dyn Source]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = sources
        .iter()
        .flat_map(|s| s.watch_dirs())
        .filter(|d| d.exists())
        .collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

fn sync_watch_dirs(
    sources: &[&dyn Source],
    debouncer: &mut Option<notify_debouncer_mini::Debouncer<notify::RecommendedWatcher>>,
    watched: &mut HashSet<PathBuf>,
) {
    let Some(deb) = debouncer.as_mut() else {
        return;
    };
    for dir in collect_existing_watch_dirs(sources) {
        if watched.insert(dir.clone()) {
            if let Err(err) = deb.watcher().watch(&dir, notify::RecursiveMode::Recursive) {
                eprintln!(
                    "[tokemon] Warning: could not watch {}: {err}",
                    dir.display()
                );
            }
        }
    }
}

/// Entry point for `tokemon tail`.
pub fn run(cli: &Cli, config: &Config, args: &TailArgs) -> anyhow::Result<()> {
    let opts = TailOptions::from_cli_config(cli, config, args);
    run_with_options(&opts)
}

/// Run the live turn stream with explicit [`TailOptions`] writing to stdout.
pub fn run_with_options(opts: &TailOptions) -> anyhow::Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let stdout = io::stdout();
    let mut out = stdout.lock();
    run_with_options_and_stop(opts, &stop, &mut out)
}

/// Run the live turn stream using an external stop signal and custom writer.
pub fn run_with_options_and_stop(
    opts: &TailOptions,
    stop: &Arc<AtomicBool>,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let registry = SourceSet::new();
    let sources = pipeline::resolve_source_refs(&registry, &opts.providers)?;
    let pricing = load_pricing_best_effort(opts);

    let InitialScanResult {
        mut file_stamps,
        mut tracker,
        backlog,
    } = initial_scan(&sources, pricing.as_ref(), opts);

    if opts.once {
        return emit_once_snapshot(backlog, opts, out);
    }

    if !emit_events(&backlog, opts, out)? {
        return Ok(());
    }

    run_live_watch_loop(
        &sources,
        pricing.as_ref(),
        opts,
        stop,
        out,
        &mut file_stamps,
        &mut tracker,
    )
}

fn emit_once_snapshot(
    backlog: Vec<TailEvent>,
    opts: &TailOptions,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    if opts.format == TailFormat::Json {
        let snapshot = TailSnapshotJson {
            generated_at: Utc::now(),
            count: backlog.len(),
            turns: backlog,
        };
        let encoded = serde_json::to_string_pretty(&snapshot)?;
        let _ = write_line(out, &encoded)?;
        return Ok(());
    }
    let _ = emit_events(&backlog, opts, out)?;
    Ok(())
}

fn run_live_watch_loop(
    sources: &[&dyn Source],
    pricing: Option<&PricingEngine>,
    opts: &TailOptions,
    stop: &Arc<AtomicBool>,
    out: &mut dyn Write,
    file_stamps: &mut HashMap<PathBuf, FileStamp>,
    tracker: &mut TurnTracker,
) -> anyhow::Result<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut debouncer = match new_debouncer(DEBOUNCE_DURATION, tx) {
        Ok(deb) => Some(deb),
        Err(err) => {
            eprintln!(
                "[tokemon] Warning: filesystem watcher unavailable ({err}); falling back to polling"
            );
            None
        }
    };
    let mut watched_dirs = HashSet::new();
    sync_watch_dirs(sources, &mut debouncer, &mut watched_dirs);

    let poll_interval = Duration::from_millis(opts.interval_ms.max(MIN_POLL_INTERVAL_MS));

    while !stop.load(Ordering::Acquire) {
        let should_poll = if debouncer.is_none() {
            std::thread::sleep(poll_interval);
            true
        } else {
            match rx.recv_timeout(poll_interval) {
                Ok(Ok(fs_events)) => fs_events
                    .iter()
                    .any(|e| matches!(e.kind, DebouncedEventKind::Any)),
                Ok(Err(err)) => {
                    eprintln!("[tokemon] Warning: watch error: {err}");
                    false
                }
                Err(RecvTimeoutError::Timeout) => true,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        };

        if stop.load(Ordering::Acquire) {
            break;
        }
        if should_poll {
            sync_watch_dirs(sources, &mut debouncer, &mut watched_dirs);
            let events = poll_changes(sources, pricing, opts, file_stamps, tracker);
            if !emit_events(&events, opts, out)? {
                break;
            }
        }
    }

    let _ = out.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    #[allow(clippy::too_many_arguments)]
    fn make_record(
        ts: &str,
        provider: &'static str,
        model: Option<&str>,
        input: u64,
        output: u64,
        msg_id: Option<&str>,
        req_id: Option<&str>,
        cost_usd: Option<f64>,
    ) -> Record {
        Record {
            timestamp: DateTime::parse_from_rfc3339(ts).unwrap().to_utc(),
            provider: Cow::Borrowed(provider),
            model: model.map(str::to_string),
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: 50,
            cache_creation_tokens: 10,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd,
            message_id: msg_id.map(str::to_string),
            request_id: req_id.map(str::to_string),
            session_id: Some("sess-1234567890".to_string()),
        }
    }

    #[test]
    fn tracker_emits_new_turns_and_streaming_deltas_without_duplicates() {
        let mut tracker = TurnTracker::default();
        let file = Path::new("/tmp/claude-session.jsonl");

        let r1 = make_record(
            "2026-04-01T12:00:00Z",
            "claude-code",
            Some("claude-opus-4-6"),
            100,
            20,
            Some("msg_1"),
            Some("req_1"),
            Some(0.05),
        );
        let first = tracker.diff_file_records(file, std::slice::from_ref(&r1), false);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].event, TailEventKind::Turn);
        assert_eq!(first[0].output_tokens, 20);
        assert_eq!(first[0].delta_output_tokens, 20);

        // Re-parsing unchanged records emits nothing
        let unchanged = tracker.diff_file_records(file, &[r1], false);
        assert!(unchanged.is_empty());

        // Streaming update on msg_1/req_1 grows output tokens and adds a new msg_2 turn
        let r1_updated = make_record(
            "2026-04-01T12:00:02Z",
            "claude-code",
            Some("claude-opus-4-6"),
            100,
            180,
            Some("msg_1"),
            Some("req_1"),
            Some(0.15),
        );
        let r2 = make_record(
            "2026-04-01T12:00:05Z",
            "claude-code",
            Some("claude-sonnet-4-6"),
            200,
            40,
            Some("msg_2"),
            Some("req_2"),
            Some(0.02),
        );
        let batch = tracker.diff_file_records(file, &[r1_updated.clone(), r2.clone()], false);
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].event, TailEventKind::Delta);
        assert_eq!(batch[0].output_tokens, 180);
        assert_eq!(batch[0].delta_output_tokens, 160);
        assert!((batch[0].delta_cost_usd.unwrap() - 0.10).abs() < 1e-9);
        assert_eq!(batch[1].event, TailEventKind::Turn);
        assert_eq!(batch[1].model, "sonnet-4-6");

        // Positional append without IDs (e.g., Codex / Antigravity)
        let codex_file = Path::new("/tmp/codex-rollout.jsonl");
        let c1 = make_record(
            "2026-04-01T12:01:00Z",
            "codex",
            Some("gpt-5-codex"),
            300,
            100,
            None,
            None,
            Some(0.04),
        );
        let c2 = make_record(
            "2026-04-01T12:02:00Z",
            "codex",
            Some("gpt-5-codex"),
            400,
            150,
            None,
            None,
            Some(0.06),
        );
        assert_eq!(
            tracker
                .diff_file_records(codex_file, std::slice::from_ref(&c1), false)
                .len(),
            1
        );
        let c2_only = tracker.diff_file_records(codex_file, &[c1, c2], false);
        assert_eq!(c2_only.len(), 1);
        assert_eq!(c2_only[0].event, TailEventKind::Turn);
        assert_eq!(c2_only[0].input_tokens, 400);
    }

    #[test]
    fn sqlite_wal_stamp_detects_uncheckpointed_wal_writes() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, val TEXT);")
            .unwrap();
        conn.execute("INSERT INTO t (val) VALUES ('one')", [])
            .unwrap();

        let stamp1 = compute_file_stamp("hermes", &db_path).expect("initial stamp");
        assert!(stamp1.wal.is_some());

        // Write more rows into WAL without checkpointing
        conn.execute(
            "INSERT INTO t (val) VALUES ('two-with-more-bytes-in-wal')",
            [],
        )
        .unwrap();
        let stamp2 = compute_file_stamp("hermes", &db_path).expect("updated stamp");
        assert_ne!(stamp1, stamp2);
    }

    #[test]
    fn antigravity_stamp_tracks_companion_conversation_db() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".gemini/antigravity");
        let logs = root.join("brain/conv-42/.system_generated/logs");
        let convs = root.join("conversations");
        fs::create_dir_all(&logs).unwrap();
        fs::create_dir_all(&convs).unwrap();

        let transcript = logs.join("transcript.jsonl");
        fs::write(&transcript, "{}\n").unwrap();
        let s1 = compute_file_stamp("antigravity", &transcript).unwrap();
        assert!(s1.companion.is_none());

        let db_path = convs.join("conv-42.db");
        fs::write(&db_path, b"sqlite-stub-1").unwrap();
        let s2 = compute_file_stamp("antigravity", &transcript).unwrap();
        assert!(s2.companion.is_some());
        assert_ne!(s1, s2);
    }

    #[test]
    fn filter_and_format_pretty_compact_and_canonical_usd_json() {
        let rec = make_record(
            "2026-04-01T12:00:00Z",
            "claude-code",
            Some("claude-opus-4-6"),
            1500,
            300,
            Some("m1"),
            Some("r1"),
            Some(1.0),
        );
        let opts = TailOptions {
            providers: vec!["claude-code".to_string()],
            model_filter: Some("OPUS".to_string()),
            since: NaiveDate::from_ymd_opt(2026, 4, 1),
            until: NaiveDate::from_ymd_opt(2026, 4, 1),
            last: 10,
            interval_ms: 500,
            once: true,
            format: TailFormat::Pretty,
            no_cost: false,
            offline: true,
            timezone: TimezoneMode::Utc,
            color: false,
        };
        assert!(matches_filters(&rec, &opts));

        let wrong_model = TailOptions {
            model_filter: Some("gpt-5".to_string()),
            ..opts.clone()
        };
        assert!(!matches_filters(&rec, &wrong_model));

        let ev = build_turn_event(&rec, false);
        let _eur = currency::TestCurrencyGuard::set(currency::CurrencySpec {
            code: "EUR".into(),
            symbol: "€".into(),
            decimals: 2,
            rate_per_usd: 0.9,
        });

        let pretty = format_tail_event(&ev, &opts);
        assert!(pretty.contains("[Claude Code]"), "{pretty}");
        assert!(pretty.contains("opus-4-6"), "{pretty}");
        assert!(pretty.contains("sess-12345"), "{pretty}");
        assert!(pretty.contains("€0.90"), "{pretty}");

        let compact_opts = TailOptions {
            format: TailFormat::Compact,
            ..opts.clone()
        };
        let compact = format_tail_event(&ev, &compact_opts);
        assert!(compact.contains("claude-code"), "{compact}");
        assert!(compact.contains("€0.90"), "{compact}");

        // NDJSON/JSON must remain canonical USD even while active display currency is EUR
        let ndjson_opts = TailOptions {
            format: TailFormat::Ndjson,
            ..opts
        };
        let ndjson = format_tail_event(&ev, &ndjson_opts);
        let parsed: serde_json::Value = serde_json::from_str(&ndjson).unwrap();
        assert_eq!(parsed["cost_usd"], serde_json::json!(1.0));
        assert_eq!(parsed["delta_cost_usd"], serde_json::json!(1.0));
        assert!(!ndjson.contains('€'));
    }

    #[test]
    fn broken_pipe_exits_cleanly_without_error() {
        struct BrokenPipeWriter;
        impl Write for BrokenPipeWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(ErrorKind::BrokenPipe, "pipe closed"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut w = BrokenPipeWriter;
        let wrote = write_line(&mut w, "hello").expect("broken pipe must be Ok(false)");
        assert!(!wrote);
    }

    struct TempJsonlAndDbSource {
        dir: PathBuf,
        jsonl: PathBuf,
        db: PathBuf,
    }

    impl Source for TempJsonlAndDbSource {
        fn name(&self) -> &'static str {
            "claude-code"
        }
        fn display_name(&self) -> &'static str {
            "Claude Code"
        }
        fn data_dir(&self) -> PathBuf {
            self.dir.clone()
        }
        fn discover_files(&self) -> Vec<PathBuf> {
            let mut files = Vec::new();
            if self.jsonl.exists() {
                files.push(self.jsonl.clone());
            }
            if self.db.exists() {
                files.push(self.db.clone());
            }
            files
        }
        fn parse_file(&self, path: &Path) -> crate::error::Result<Vec<Record>> {
            use std::io::BufRead;
            if path == self.jsonl {
                let file = fs::File::open(path)?;
                let mut out = Vec::new();
                for line in io::BufReader::new(file).lines().map_while(Result::ok) {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) {
                        out.push(make_record(
                            val["ts"].as_str().unwrap_or("2026-04-01T12:00:00Z"),
                            "claude-code",
                            Some("claude-opus-4-6"),
                            100,
                            val["out"].as_u64().unwrap_or(0),
                            val["msg"].as_str(),
                            val["req"].as_str(),
                            Some(0.05),
                        ));
                    }
                }
                return Ok(out);
            }
            if path == self.db {
                let conn = rusqlite::Connection::open_with_flags(
                    path,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                let mut stmt = conn.prepare("SELECT id, out_tok FROM turns ORDER BY rowid")?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
                    })?
                    .filter_map(Result::ok)
                    .map(|(id, out_tok)| {
                        make_record(
                            "2026-04-01T12:05:00Z",
                            "claude-code",
                            Some("claude-sonnet-4-6"),
                            200,
                            out_tok,
                            Some(&id),
                            None,
                            Some(0.02),
                        )
                    })
                    .collect();
                return Ok(rows);
            }
            Ok(Vec::new())
        }
    }

    #[test]
    fn initial_scan_backlog_and_poll_changes_handle_jsonl_and_wal_updates() {
        let dir = tempfile::tempdir().unwrap();
        let jsonl = dir.path().join("sess.jsonl");
        let db = dir.path().join("turns.db");

        fs::write(
            &jsonl,
            concat!(
                r#"{"ts":"2026-04-01T12:00:00Z","msg":"m1","req":"r1","out":10}"#,
                "\n",
                r#"{"ts":"2026-04-01T12:01:00Z","msg":"m2","req":"r2","out":20}"#,
                "\n"
            ),
        )
        .unwrap();

        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch("CREATE TABLE turns (id TEXT PRIMARY KEY, out_tok INTEGER);")
            .unwrap();
        conn.execute("INSERT INTO turns (id, out_tok) VALUES ('db1', 30)", [])
            .unwrap();

        let src = TempJsonlAndDbSource {
            dir: dir.path().to_path_buf(),
            jsonl: jsonl.clone(),
            db,
        };
        let sources: Vec<&dyn Source> = vec![&src];
        let opts = TailOptions {
            providers: Vec::new(),
            model_filter: None,
            since: None,
            until: None,
            last: 2,
            interval_ms: 100,
            once: false,
            format: TailFormat::Pretty,
            no_cost: false,
            offline: true,
            timezone: TimezoneMode::Utc,
            color: false,
        };

        let mut scan = initial_scan(&sources, None, &opts);
        assert_eq!(scan.backlog.len(), 2);
        assert_eq!(scan.backlog[0].output_tokens, 20);
        assert_eq!(scan.backlog[1].output_tokens, 30);

        let empty = poll_changes(
            &sources,
            None,
            &opts,
            &mut scan.file_stamps,
            &mut scan.tracker,
        );
        assert!(empty.is_empty());

        let mut file = fs::OpenOptions::new().append(true).open(&jsonl).unwrap();
        writeln!(
            file,
            r#"{{"ts":"2026-04-01T12:01:05Z","msg":"m2","req":"r2","out":95}}"#
        )
        .unwrap();
        drop(file);

        conn.execute("UPDATE turns SET out_tok = 75 WHERE id = 'db1'", [])
            .unwrap();

        let updates = poll_changes(
            &sources,
            None,
            &opts,
            &mut scan.file_stamps,
            &mut scan.tracker,
        );
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].event, TailEventKind::Delta);
        assert_eq!(updates[0].delta_output_tokens, 75);
        assert_eq!(updates[1].event, TailEventKind::Delta);
        assert_eq!(updates[1].delta_output_tokens, 45);
    }
}
