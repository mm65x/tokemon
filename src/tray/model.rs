//! Cross-platform taskbar/system-tray state, analytics, menu specification,
//! budget-alert edge detector, and Waybar/tooltip/clipboard formatters.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Duration, NaiveDate, Timelike, Utc};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::display;
use crate::pacemaker;
use crate::paths;
use crate::render::{format_cost, format_tokens_short};
use crate::timestamp;
use crate::types::Record;

/// Sparkline bar glyphs from low to high.
const SPARK_CHARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Active session recency window in minutes (aligned with TUI header badge).
const ACTIVE_SESSION_WINDOW_MINUTES: i64 = 10;

/// Maximum top models shown in the tray menu and Waybar tooltip.
const MAX_TOP_MODELS: usize = 5;

/// Windows `NOTIFYICONDATAW.szTip` safe length cap (127 UTF-16 code units + NUL).
pub const WINDOWS_TOOLTIP_MAX_CHARS: usize = 127;

/// Selected reporting window for the taskbar tray UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum TrayScope {
    Today,
    Week,
    Month,
    #[value(name = "all")]
    AllTime,
}

impl TrayScope {
    pub const ALL: [Self; 4] = [Self::Today, Self::Week, Self::Month, Self::AllTime];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Week => "This Week",
            Self::Month => "This Month",
            Self::AllTime => "All Time",
        }
    }

    #[must_use]
    pub fn since_date(self, today: NaiveDate) -> Option<NaiveDate> {
        match self {
            Self::Today => Some(today),
            Self::Week => {
                let days_from_mon = i64::from(today.weekday().num_days_from_monday());
                Some(today - Duration::days(days_from_mon))
            }
            Self::Month => today.with_day(1),
            Self::AllTime => None,
        }
    }
}

/// Primary metric displayed in taskbar labels, model rankings, and sparklines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum TrayMetric {
    Both,
    Cost,
    Tokens,
}

impl TrayMetric {
    pub const ALL: [Self; 3] = [Self::Both, Self::Cost, Self::Tokens];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Both => "Both (Cost + Tokens)",
            Self::Cost => "Cost Only",
            Self::Tokens => "Tokens Only",
        }
    }
}

/// Visual style for the dynamically rendered taskbar/tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum TrayIconStyle {
    Color,
    Monochrome,
    TrafficLight,
}

impl TrayIconStyle {
    pub const ALL: [Self; 3] = [Self::Color, Self::Monochrome, Self::TrafficLight];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Color => "Color Badge",
            Self::Monochrome => "Monochrome",
            Self::TrafficLight => "Traffic Light",
        }
    }
}

/// Semantic budget utilization severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BudgetSeverity {
    Normal,
    Warning,
    Critical,
    Exceeded,
}

impl BudgetSeverity {
    #[must_use]
    pub fn from_percent(pct: f64) -> Self {
        if !pct.is_finite() || pct < 70.0 {
            Self::Normal
        } else if pct < 90.0 {
            Self::Warning
        } else if pct < 100.0 {
            Self::Critical
        } else {
            Self::Exceeded
        }
    }

    #[must_use]
    pub const fn css_class(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Warning => "warning",
            Self::Critical => "critical",
            Self::Exceeded => "exceeded",
        }
    }
}

/// Persisted preferences for `tokemon tray` stored at `~/.config/tokemon/tray.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrayPreferences {
    pub scope: TrayScope,
    pub metric: TrayMetric,
    pub icon_style: TrayIconStyle,
    pub refresh_interval_secs: u64,
    pub notifications_enabled: bool,
    pub disabled_providers: BTreeSet<String>,
}

impl Default for TrayPreferences {
    fn default() -> Self {
        Self {
            scope: TrayScope::Today,
            metric: TrayMetric::Both,
            icon_style: TrayIconStyle::Color,
            refresh_interval_secs: 60,
            notifications_enabled: true,
            disabled_providers: BTreeSet::new(),
        }
    }
}

impl TrayPreferences {
    #[must_use]
    pub fn default_path() -> PathBuf {
        paths::config_dir().join("tray.toml")
    }

    #[must_use]
    pub fn load() -> Self {
        Self::load_from(&Self::default_path())
    }

    #[must_use]
    pub fn load_from(path: &Path) -> Self {
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut prefs: Self = toml::from_str(&content).unwrap_or_default();
        prefs.refresh_interval_secs = prefs.refresh_interval_secs.clamp(5, 3600);
        prefs
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::default_path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let encoded = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, encoded)?;
        if let Err(err) = fs::rename(&tmp, path) {
            // Windows rejects rename onto existing file with AlreadyExists/PermissionDenied
            if path.exists() {
                let _ = fs::remove_file(path);
                fs::rename(&tmp, path)?;
            } else {
                let _ = fs::remove_file(&tmp);
                return Err(err);
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn provider_enabled(&self, provider: &str) -> bool {
        !self.disabled_providers.contains(provider)
    }
}

/// Active budget summary for the selected tray scope.
#[derive(Debug, Clone, PartialEq)]
pub struct TrayBudget {
    pub label: &'static str,
    pub spent: f64,
    pub limit: f64,
    pub percent: f64,
    pub severity: BudgetSeverity,
}

impl TrayBudget {
    /// Render a compact Unicode bar (`██████░░░░`).
    #[must_use]
    pub fn progress_bar(&self, width: usize) -> String {
        if width == 0 {
            return String::new();
        }
        let ratio = (self.percent.clamp(0.0, 100.0)) / 100.0;
        let filled = ((ratio * width as f64).round() as usize).min(width);
        let empty = width.saturating_sub(filled);
        format!("{}{}", "█".repeat(filled), "░".repeat(empty))
    }
}

/// One row in the Top 5 Models section.
#[derive(Debug, Clone, PartialEq)]
pub struct TrayModelRow {
    pub display_name: String,
    pub provider_display: String,
    pub show_provider_suffix: bool,
    pub cost_usd: f64,
    pub total_tokens: u64,
    pub request_count: u64,
    pub unpriced_requests: u64,
    pub share_pct: f64,
}

/// Discovered provider entry for the live toggle submenu.
#[derive(Debug, Clone, PartialEq)]
pub struct TrayProviderEntry {
    pub id: String,
    pub display_name: String,
    pub cost_usd: f64,
    pub total_tokens: u64,
}

/// Complete analytics snapshot driving the taskbar icon, tooltip, context menu, and Waybar output.
#[derive(Debug, Clone, PartialEq)]
pub struct TraySnapshot {
    pub scope: TrayScope,
    pub metric: TrayMetric,
    pub cost_available: bool,
    pub headline_cost: f64,
    pub headline_tokens: u64,
    pub headline_requests: u64,
    pub unpriced_requests: u64,
    pub burn_rate: pacemaker::BurnRate,
    pub active_sessions: usize,
    pub budget: Option<TrayBudget>,
    pub top_models: Vec<TrayModelRow>,
    pub trend_sparkline: String,
    pub providers: Vec<TrayProviderEntry>,
    pub updated_at: DateTime<Utc>,
}

impl TraySnapshot {
    #[must_use]
    pub fn severity(&self) -> BudgetSeverity {
        self.budget
            .as_ref()
            .map_or(BudgetSeverity::Normal, |b| b.severity)
    }

    #[must_use]
    pub fn use_cost_metric(&self) -> bool {
        self.cost_available && self.metric != TrayMetric::Tokens
    }

    #[must_use]
    pub fn format_cost_or_dash(&self, cost: f64, unpriced_requests: u64) -> String {
        if !self.cost_available || (unpriced_requests > 0 && cost == 0.0) {
            "—".to_string()
        } else {
            format_cost(cost)
        }
    }
}

/// Compute a complete [`TraySnapshot`] deterministically at `now`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn build_snapshot_at(
    records: &[Record],
    config: &Config,
    prefs: &TrayPreferences,
    cost_available: bool,
    now: DateTime<Utc>,
) -> TraySnapshot {
    let tz = config.timezone;
    let today = timestamp::date_for(now, tz);
    let since = prefs.scope.since_date(today);
    let effective_cost_available = cost_available && !config.no_cost;

    // 1. Collect all discovered providers across loaded records (before interactive denylist)
    let mut provider_totals: HashMap<String, (f64, u64)> = HashMap::new();
    for rec in records {
        let entry = provider_totals
            .entry(rec.provider.to_string())
            .or_insert((0.0, 0));
        entry.0 += rec.cost_usd.unwrap_or(0.0);
        entry.1 = entry.1.saturating_add(rec.total_tokens());
    }
    let mut providers: Vec<TrayProviderEntry> = provider_totals
        .into_iter()
        .map(|(id, (cost_usd, total_tokens))| TrayProviderEntry {
            display_name: display::display_client(&id).into_owned(),
            id,
            cost_usd,
            total_tokens,
        })
        .collect();
    providers.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            .then_with(|| a.display_name.cmp(&b.display_name))
    });

    // 2. Filter records by interactive provider denylist and active scope window
    let enabled_records: Vec<&Record> = records
        .iter()
        .filter(|r| prefs.provider_enabled(r.provider.as_ref()))
        .collect();

    let scoped_records: Vec<&Record> = enabled_records
        .iter()
        .copied()
        .filter(|r| since.is_none_or(|s| timestamp::date_for(r.timestamp, tz) >= s))
        .collect();

    let mut headline_cost = 0.0_f64;
    let mut headline_tokens = 0_u64;
    let mut headline_requests = 0_u64;
    let mut unpriced_requests = 0_u64;

    // Aggregate by (normalized_model, provider) for Top 5 Models
    let mut model_map: HashMap<(String, String), (f64, u64, u64, u64)> = HashMap::new();
    for rec in &scoped_records {
        let tok = rec.total_tokens();
        headline_tokens = headline_tokens.saturating_add(tok);
        headline_requests = headline_requests.saturating_add(1);
        let cost = if effective_cost_available {
            match rec.cost_usd {
                Some(c) if c.is_finite() => c.max(0.0),
                _ => {
                    unpriced_requests = unpriced_requests.saturating_add(1);
                    0.0
                }
            }
        } else {
            0.0
        };
        headline_cost += cost;

        let norm_model = display::normalize_model(rec.model.as_deref().unwrap_or("unknown"));
        let key = (norm_model, rec.provider.to_string());
        let acc = model_map.entry(key).or_insert((0.0, 0, 0, 0));
        acc.0 += cost;
        acc.1 = acc.1.saturating_add(tok);
        acc.2 = acc.2.saturating_add(1);
        if effective_cost_available && rec.cost_usd.is_none() {
            acc.3 = acc.3.saturating_add(1);
        }
    }

    let use_cost_metric = effective_cost_available && prefs.metric != TrayMetric::Tokens;
    let total_metric = if use_cost_metric {
        headline_cost
    } else {
        headline_tokens as f64
    };

    let mut top_models: Vec<TrayModelRow> = model_map
        .into_iter()
        .map(
            |((model, provider), (cost_usd, total_tokens, request_count, unpriced))| {
                let value = if use_cost_metric {
                    cost_usd
                } else {
                    total_tokens as f64
                };
                let share_pct = if total_metric > 0.0 {
                    (value / total_metric) * 100.0
                } else {
                    0.0
                };
                TrayModelRow {
                    display_name: display::display_model(&model),
                    provider_display: display::display_client(&provider).into_owned(),
                    show_provider_suffix: false,
                    cost_usd,
                    total_tokens,
                    request_count,
                    unpriced_requests: unpriced,
                    share_pct,
                }
            },
        )
        .collect();

    // Strict weak ordering: metric desc, tokens desc, lowercase display name asc, exact display asc, provider asc
    top_models.sort_by(|a, b| {
        let primary = if use_cost_metric {
            b.cost_usd.total_cmp(&a.cost_usd)
        } else {
            b.total_tokens.cmp(&a.total_tokens)
        };
        primary
            .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            .then_with(|| {
                a.display_name
                    .to_lowercase()
                    .cmp(&b.display_name.to_lowercase())
            })
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.provider_display.cmp(&b.provider_display))
    });
    top_models.truncate(MAX_TOP_MODELS);

    // Disambiguate duplicate display names with their client/provider label
    let mut name_counts: HashMap<String, usize> = HashMap::new();
    for row in &top_models {
        *name_counts.entry(row.display_name.clone()).or_insert(0) += 1;
    }
    for row in &mut top_models {
        if name_counts.get(&row.display_name).copied().unwrap_or(0) > 1 {
            row.show_provider_suffix = true;
        }
    }

    // 3. Burn rate and active sessions (within last 10m of `now`)
    let burn_rate = pacemaker::compute_burn_rate_refs_at(
        enabled_records.iter().copied(),
        now,
        Duration::minutes(pacemaker::BURN_RATE_WINDOW_MINUTES),
    );
    let active_sessions = count_active_sessions_at(enabled_records.iter().copied(), now);

    // 4. Per-scope budget (strictly suppressed on AllTime and under --no-cost)
    let budget = if effective_cost_available {
        resolve_tray_budget(config, prefs.scope, headline_cost)
    } else {
        None
    };

    // 5. Trend sparkline
    let trend_sparkline =
        build_trend_sparkline(&scoped_records, prefs.scope, today, tz, use_cost_metric);

    TraySnapshot {
        scope: prefs.scope,
        metric: prefs.metric,
        cost_available: effective_cost_available,
        headline_cost,
        headline_tokens,
        headline_requests,
        unpriced_requests,
        burn_rate,
        active_sessions,
        budget,
        top_models,
        trend_sparkline,
        providers,
        updated_at: now,
    }
}

fn resolve_tray_budget(config: &Config, scope: TrayScope, spent: f64) -> Option<TrayBudget> {
    let (label, limit) = match scope {
        TrayScope::Today => ("Daily budget", config.budget.daily?),
        TrayScope::Week => ("Weekly budget", config.budget.weekly?),
        TrayScope::Month => ("Monthly budget", config.budget.monthly?),
        TrayScope::AllTime => return None,
    };
    if !limit.is_finite() || limit <= 0.0 {
        return None;
    }
    let percent = (spent.max(0.0) / limit) * 100.0;
    Some(TrayBudget {
        label,
        spent: spent.max(0.0),
        limit,
        percent,
        severity: BudgetSeverity::from_percent(percent),
    })
}

fn count_active_sessions_at<'a, I>(records: I, now: DateTime<Utc>) -> usize
where
    I: IntoIterator<Item = &'a Record>,
{
    let start = now - Duration::minutes(ACTIVE_SESSION_WINDOW_MINUTES);
    let mut sessions = HashSet::new();
    for rec in records {
        if rec.timestamp >= start
            && rec.timestamp <= now
            && (rec.total_tokens() > 0 || rec.cost_usd.unwrap_or(0.0) > 0.0)
        {
            if let Some(sid) = rec
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                sessions.insert(sid);
            }
        }
    }
    sessions.len()
}

fn build_trend_sparkline(
    records: &[&Record],
    scope: TrayScope,
    today: NaiveDate,
    tz: crate::config::TimezoneMode,
    use_cost: bool,
) -> String {
    if records.is_empty() {
        return String::new();
    }

    let values: Vec<f64> = match scope {
        TrayScope::Today => {
            // 12 two-hour buckets across the calendar day
            let mut buckets = [0.0_f64; 12];
            for rec in records {
                let hour = match tz {
                    crate::config::TimezoneMode::Utc => rec.timestamp.hour(),
                    crate::config::TimezoneMode::Local => {
                        rec.timestamp.with_timezone(&chrono::Local).hour()
                    }
                    crate::config::TimezoneMode::Iana(iana) => {
                        rec.timestamp.with_timezone(&iana).hour()
                    }
                };
                let idx = ((hour / 2) as usize).min(11);
                buckets[idx] += if use_cost {
                    rec.cost_usd.unwrap_or(0.0).max(0.0)
                } else {
                    rec.total_tokens() as f64
                };
            }
            buckets.to_vec()
        }
        TrayScope::Week | TrayScope::Month | TrayScope::AllTime => {
            let mut by_day: BTreeMap<NaiveDate, f64> = BTreeMap::new();
            for rec in records {
                let day = timestamp::date_for(rec.timestamp, tz);
                let val = if use_cost {
                    rec.cost_usd.unwrap_or(0.0).max(0.0)
                } else {
                    rec.total_tokens() as f64
                };
                *by_day.entry(day).or_insert(0.0) += val;
            }
            let days_span = match scope {
                TrayScope::Week => 7_i64,
                TrayScope::Month | TrayScope::AllTime => 14_i64,
                TrayScope::Today => 1,
            };
            let start = scope.since_date(today).map_or_else(
                || today - Duration::days(days_span - 1),
                |s| s.max(today - Duration::days(days_span - 1)),
            );
            let mut out = Vec::new();
            let mut cursor = start;
            while cursor <= today {
                out.push(by_day.get(&cursor).copied().unwrap_or(0.0));
                match cursor.succ_opt() {
                    Some(next) => cursor = next,
                    None => break,
                }
            }
            out
        }
    };

    render_sparkline_values(&values)
}

#[must_use]
pub fn render_sparkline_values(values: &[f64]) -> String {
    let max_val = values
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .fold(0.0_f64, f64::max);
    if max_val <= 0.0 {
        return String::new();
    }
    values
        .iter()
        .map(|&v| {
            let clamped = if v.is_finite() && v > 0.0 { v } else { 0.0 };
            if clamped <= 0.0 {
                ' '
            } else {
                let norm = (clamped / max_val).clamp(0.0, 1.0);
                let idx = ((norm * 7.0).round() as usize).min(7);
                SPARK_CHARS[idx]
            }
        })
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Compact taskbar label string (e.g., `$12.40 · 2.1M` or `2.1M tok`).
#[must_use]
pub fn format_title(snapshot: &TraySnapshot) -> String {
    if snapshot.headline_requests == 0 {
        return "tokemon · idle".to_string();
    }
    let cost_s = snapshot.format_cost_or_dash(snapshot.headline_cost, snapshot.unpriced_requests);
    let tok_s = format_tokens_short(snapshot.headline_tokens);
    match (snapshot.metric, snapshot.cost_available) {
        (TrayMetric::Tokens, _) | (_, false) => format!("{tok_s} tok"),
        (TrayMetric::Cost, true) => cost_s,
        (TrayMetric::Both, true) => format!("{cost_s} · {tok_s}"),
    }
}

/// Short tooltip safely bounded to Windows `NOTIFYICONDATAW.szTip` (127 UTF-16 code units).
#[must_use]
pub fn format_tooltip_short(snapshot: &TraySnapshot) -> String {
    let mut parts = vec![format!(
        "Tokemon ({}): {}",
        snapshot.scope.label(),
        format_title(snapshot)
    )];
    if let Some(ref budget) = snapshot.budget {
        parts.push(format!(
            "{}: {:.0}% ({}/{})",
            budget.label,
            budget.percent,
            format_cost(budget.spent),
            format_cost(budget.limit)
        ));
    }
    if snapshot.burn_rate.is_active() {
        parts.push(pacemaker::format_burn_rate(&snapshot.burn_rate));
    }
    if let Some(top) = snapshot.top_models.first() {
        parts.push(format!("Top: {}", top.display_name));
    }
    truncate_utf16(&parts.join("\n"), WINDOWS_TOOLTIP_MAX_CHARS)
}

/// Rich multi-line tooltip for Linux StatusNotifierItem and Waybar custom modules.
#[must_use]
pub fn format_tooltip_rich(snapshot: &TraySnapshot) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Tokemon · {} — {}",
        snapshot.scope.label(),
        format_title(snapshot)
    ));
    if snapshot.burn_rate.is_active() || snapshot.active_sessions > 0 {
        let mut live = Vec::new();
        if snapshot.burn_rate.is_active() {
            live.push(pacemaker::format_burn_rate(&snapshot.burn_rate));
        }
        if snapshot.active_sessions > 0 {
            live.push(format!("{} active", snapshot.active_sessions));
        }
        lines.push(format!("Live: {}", live.join(" · ")));
    }
    if let Some(ref budget) = snapshot.budget {
        lines.push(format!(
            "{}: {} {:.0}% ({} / {})",
            budget.label,
            budget.progress_bar(10),
            budget.percent,
            format_cost(budget.spent),
            format_cost(budget.limit)
        ));
    }
    if !snapshot.trend_sparkline.is_empty() {
        lines.push(format!("Trend: {}", snapshot.trend_sparkline));
    }
    if !snapshot.top_models.is_empty() {
        lines.push(String::new());
        lines.push("Top Models:".to_string());
        for m in &snapshot.top_models {
            let label = if m.show_provider_suffix {
                format!("{} ({})", m.display_name, m.provider_display)
            } else {
                m.display_name.clone()
            };
            let val = if snapshot.use_cost_metric() {
                snapshot.format_cost_or_dash(m.cost_usd, m.unpriced_requests)
            } else {
                format_tokens_short(m.total_tokens)
            };
            lines.push(format!("  {label}  {val} ({:.0}%)", m.share_pct));
        }
    }
    lines.join("\n")
}

/// Shareable plain-text/Markdown summary copied by the `Copy Summary` menu item.
#[must_use]
pub fn format_copy_summary(snapshot: &TraySnapshot) -> String {
    let mut out = Vec::new();
    out.push(format!(
        "Tokemon {} Summary: {} ({} reqs)",
        snapshot.scope.label(),
        format_title(snapshot),
        snapshot.headline_requests
    ));
    if let Some(ref budget) = snapshot.budget {
        out.push(format!(
            "{}: {:.1}% ({} / {})",
            budget.label,
            budget.percent,
            format_cost(budget.spent),
            format_cost(budget.limit)
        ));
    }
    if snapshot.burn_rate.is_active() {
        out.push(format!(
            "Burn rate: {}",
            pacemaker::format_burn_rate(&snapshot.burn_rate)
        ));
    }
    if !snapshot.top_models.is_empty() {
        out.push("Top models:".to_string());
        for m in &snapshot.top_models {
            let name = if m.show_provider_suffix {
                format!("{} ({})", m.display_name, m.provider_display)
            } else {
                m.display_name.clone()
            };
            let cost_s = snapshot.format_cost_or_dash(m.cost_usd, m.unpriced_requests);
            out.push(format!(
                "- {name}: {cost_s} · {} tok ({:.1}%)",
                format_tokens_short(m.total_tokens),
                m.share_pct
            ));
        }
    }
    out.join("\n")
}

/// Waybar / Polybar / Hyprpanel JSON payload (`tokemon tray --waybar`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaybarPayload {
    pub text: String,
    pub alt: String,
    pub tooltip: String,
    pub class: String,
    pub percentage: u32,
}

#[must_use]
pub fn build_waybar_payload(snapshot: &TraySnapshot) -> WaybarPayload {
    let class = if snapshot.headline_requests == 0 {
        "empty".to_string()
    } else {
        snapshot.severity().css_class().to_string()
    };
    let percentage = snapshot
        .budget
        .as_ref()
        .map_or(0, |b| b.percent.clamp(0.0, 100.0).round() as u32);
    WaybarPayload {
        text: format_title(snapshot),
        alt: class.clone(),
        tooltip: escape_pango(&format_tooltip_rich(snapshot)),
        class,
        percentage,
    }
}

#[must_use]
pub fn format_waybar_json(snapshot: &TraySnapshot) -> String {
    serde_json::to_string(&build_waybar_payload(snapshot)).unwrap_or_else(|_| "{}".to_string())
}

fn escape_pango(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn truncate_utf16(s: &str, max_units: usize) -> String {
    let mut units = 0usize;
    let mut out = String::new();
    for ch in s.chars() {
        let len = ch.len_utf16();
        if units + len > max_units {
            // Trim last char and append ellipsis if space permits
            while units + 1 > max_units {
                if let Some(last) = out.pop() {
                    units = units.saturating_sub(last.len_utf16());
                } else {
                    break;
                }
            }
            if max_units >= 1 {
                out.push('…');
            }
            break;
        }
        out.push(ch);
        units += len;
    }
    out
}

/// Edge-triggered budget threshold notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetAlert {
    pub title: String,
    pub body: String,
    pub is_critical: bool,
}

/// Tracks which budget alert levels have already been emitted so desktop notifications
/// fire once per crossing per calendar day instead of spamming every refresh tick.
#[derive(Debug, Default, Clone)]
pub struct BudgetAlertTracker {
    last_day: Option<NaiveDate>,
    notified: HashMap<TrayScope, u8>, // 0 = none, 1 = warning (>=80%), 2 = exceeded (>=100%)
}

impl BudgetAlertTracker {
    #[must_use]
    pub fn check(&mut self, snapshot: &TraySnapshot, today: NaiveDate) -> Option<BudgetAlert> {
        if self.last_day != Some(today) {
            self.last_day = Some(today);
            self.notified.clear();
        }
        let budget = snapshot.budget.as_ref()?;
        let level = if budget.percent >= 100.0 {
            2_u8
        } else {
            u8::from(budget.percent >= 80.0)
        };
        if level == 0 {
            self.notified.insert(snapshot.scope, 0);
            return None;
        }
        let prev = self.notified.get(&snapshot.scope).copied().unwrap_or(0);
        if level <= prev {
            return None;
        }
        self.notified.insert(snapshot.scope, level);
        let (title, is_critical) = if level >= 2 {
            (format!("Tokemon: {} Exceeded", budget.label), true)
        } else {
            (format!("Tokemon: {} Warning", budget.label), false)
        };
        let body = format!(
            "{:.0}% used ({} / {})",
            budget.percent,
            format_cost(budget.spent),
            format_cost(budget.limit)
        );
        Some(BudgetAlert {
            title,
            body,
            is_critical,
        })
    }
}

/// Actions triggered by clicking a taskbar/system-tray menu entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayMenuAction {
    SetScope(TrayScope),
    SetMetric(TrayMetric),
    SetIconStyle(TrayIconStyle),
    ToggleProvider(String),
    EnableAllProviders,
    OpenDashboard,
    CopySummary,
    RefreshNow,
    ToggleNotifications,
    ToggleAutostart,
    Quit,
}

/// Platform-independent menu node rendered by Linux DBusMenu and Windows `CreatePopupMenu`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayMenuItem {
    Separator {
        id: i32,
    },
    Action {
        id: i32,
        label: String,
        enabled: bool,
        checked: Option<bool>,
        is_radio: bool,
        action: Option<TrayMenuAction>,
    },
    Submenu {
        id: i32,
        label: String,
        enabled: bool,
        children: Vec<TrayMenuItem>,
    },
}

/// Complete tray menu specification plus ID -> action lookup table.
#[derive(Debug, Clone)]
pub struct TrayMenuModel {
    pub items: Vec<TrayMenuItem>,
    actions: HashMap<i32, TrayMenuAction>,
}

impl TrayMenuModel {
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn build(
        snapshot: &TraySnapshot,
        prefs: &TrayPreferences,
        autostart_enabled: bool,
    ) -> Self {
        let mut next_id = 1_i32;
        let mut alloc = || {
            let id = next_id;
            next_id += 1;
            id
        };
        let mut actions = HashMap::new();
        let mut items = Vec::new();

        // 1. Live summary header rows
        items.push(TrayMenuItem::Action {
            id: alloc(),
            label: format!(
                "Tokemon · {}: {}",
                snapshot.scope.label(),
                format_title(snapshot)
            ),
            enabled: false,
            checked: None,
            is_radio: false,
            action: None,
        });

        if snapshot.burn_rate.is_active() || snapshot.active_sessions > 0 {
            let mut live_parts = Vec::new();
            if snapshot.burn_rate.is_active() {
                live_parts.push(pacemaker::format_burn_rate(&snapshot.burn_rate));
            }
            if snapshot.active_sessions > 0 {
                live_parts.push(format!("{} active", snapshot.active_sessions));
            }
            items.push(TrayMenuItem::Action {
                id: alloc(),
                label: format!("Live: {}", live_parts.join(" · ")),
                enabled: false,
                checked: None,
                is_radio: false,
                action: None,
            });
        }

        if let Some(ref budget) = snapshot.budget {
            items.push(TrayMenuItem::Action {
                id: alloc(),
                label: format!(
                    "{}: {} {:.0}% ({}/{})",
                    budget.label,
                    budget.progress_bar(8),
                    budget.percent,
                    format_cost(budget.spent),
                    format_cost(budget.limit)
                ),
                enabled: false,
                checked: None,
                is_radio: false,
                action: None,
            });
        }

        if !snapshot.trend_sparkline.is_empty() {
            items.push(TrayMenuItem::Action {
                id: alloc(),
                label: format!("Trend: {}", snapshot.trend_sparkline),
                enabled: false,
                checked: None,
                is_radio: false,
                action: None,
            });
        }

        items.push(TrayMenuItem::Separator { id: alloc() });

        // 2. Top Models submenu
        let model_children = if snapshot.top_models.is_empty() {
            vec![TrayMenuItem::Action {
                id: alloc(),
                label: "No usage recorded".to_string(),
                enabled: false,
                checked: None,
                is_radio: false,
                action: None,
            }]
        } else {
            snapshot
                .top_models
                .iter()
                .map(|m| {
                    let name = if m.show_provider_suffix {
                        format!("{} ({})", m.display_name, m.provider_display)
                    } else {
                        m.display_name.clone()
                    };
                    let val = if snapshot.use_cost_metric() {
                        snapshot.format_cost_or_dash(m.cost_usd, m.unpriced_requests)
                    } else {
                        format_tokens_short(m.total_tokens)
                    };
                    TrayMenuItem::Action {
                        id: alloc(),
                        label: format!("{name} — {val} ({:.0}%)", m.share_pct),
                        enabled: false,
                        checked: None,
                        is_radio: false,
                        action: None,
                    }
                })
                .collect()
        };
        items.push(TrayMenuItem::Submenu {
            id: alloc(),
            label: "Top Models".to_string(),
            enabled: true,
            children: model_children,
        });

        // 3. Scope radio submenu
        let scope_children = TrayScope::ALL
            .into_iter()
            .map(|scope| {
                let id = alloc();
                let action = TrayMenuAction::SetScope(scope);
                actions.insert(id, action.clone());
                TrayMenuItem::Action {
                    id,
                    label: scope.label().to_string(),
                    enabled: true,
                    checked: Some(prefs.scope == scope),
                    is_radio: true,
                    action: Some(action),
                }
            })
            .collect();
        items.push(TrayMenuItem::Submenu {
            id: alloc(),
            label: format!("Scope: {}", prefs.scope.label()),
            enabled: true,
            children: scope_children,
        });

        // 4. Metric radio submenu
        let metric_children = TrayMetric::ALL
            .into_iter()
            .map(|metric| {
                let id = alloc();
                let action = TrayMenuAction::SetMetric(metric);
                actions.insert(id, action.clone());
                TrayMenuItem::Action {
                    id,
                    label: metric.label().to_string(),
                    enabled: true,
                    checked: Some(prefs.metric == metric),
                    is_radio: true,
                    action: Some(action),
                }
            })
            .collect();
        items.push(TrayMenuItem::Submenu {
            id: alloc(),
            label: "Metric".to_string(),
            enabled: true,
            children: metric_children,
        });

        // 5. Icon Style radio submenu
        let style_children = TrayIconStyle::ALL
            .into_iter()
            .map(|style| {
                let id = alloc();
                let action = TrayMenuAction::SetIconStyle(style);
                actions.insert(id, action.clone());
                TrayMenuItem::Action {
                    id,
                    label: style.label().to_string(),
                    enabled: true,
                    checked: Some(prefs.icon_style == style),
                    is_radio: true,
                    action: Some(action),
                }
            })
            .collect();
        items.push(TrayMenuItem::Submenu {
            id: alloc(),
            label: "Icon Style".to_string(),
            enabled: true,
            children: style_children,
        });

        // 6. Providers filter submenu (when providers exist)
        if !snapshot.providers.is_empty() {
            let mut prov_children = Vec::new();
            for prov in &snapshot.providers {
                let id = alloc();
                let action = TrayMenuAction::ToggleProvider(prov.id.clone());
                actions.insert(id, action.clone());
                prov_children.push(TrayMenuItem::Action {
                    id,
                    label: prov.display_name.clone(),
                    enabled: true,
                    checked: Some(prefs.provider_enabled(&prov.id)),
                    is_radio: false,
                    action: Some(action),
                });
            }
            if !prefs.disabled_providers.is_empty() {
                prov_children.push(TrayMenuItem::Separator { id: alloc() });
                let id = alloc();
                actions.insert(id, TrayMenuAction::EnableAllProviders);
                prov_children.push(TrayMenuItem::Action {
                    id,
                    label: "Show All Providers".to_string(),
                    enabled: true,
                    checked: None,
                    is_radio: false,
                    action: Some(TrayMenuAction::EnableAllProviders),
                });
            }
            let enabled_count = snapshot
                .providers
                .iter()
                .filter(|p| prefs.provider_enabled(&p.id))
                .count();
            let prov_label = if prefs.disabled_providers.is_empty() {
                format!("Providers (all {})", snapshot.providers.len())
            } else {
                format!("Providers ({enabled_count}/{})", snapshot.providers.len())
            };
            items.push(TrayMenuItem::Submenu {
                id: alloc(),
                label: prov_label,
                enabled: true,
                children: prov_children,
            });
        }

        items.push(TrayMenuItem::Separator { id: alloc() });

        // 7. Quick actions
        let dash_id = alloc();
        actions.insert(dash_id, TrayMenuAction::OpenDashboard);
        items.push(TrayMenuItem::Action {
            id: dash_id,
            label: "Open Dashboard (tokemon top)".to_string(),
            enabled: true,
            checked: None,
            is_radio: false,
            action: Some(TrayMenuAction::OpenDashboard),
        });

        let copy_id = alloc();
        actions.insert(copy_id, TrayMenuAction::CopySummary);
        items.push(TrayMenuItem::Action {
            id: copy_id,
            label: "Copy Usage Summary".to_string(),
            enabled: true,
            checked: None,
            is_radio: false,
            action: Some(TrayMenuAction::CopySummary),
        });

        let refresh_id = alloc();
        actions.insert(refresh_id, TrayMenuAction::RefreshNow);
        items.push(TrayMenuItem::Action {
            id: refresh_id,
            label: "Refresh Now".to_string(),
            enabled: true,
            checked: None,
            is_radio: false,
            action: Some(TrayMenuAction::RefreshNow),
        });

        let notif_id = alloc();
        actions.insert(notif_id, TrayMenuAction::ToggleNotifications);
        items.push(TrayMenuItem::Action {
            id: notif_id,
            label: "Budget Alerts".to_string(),
            enabled: true,
            checked: Some(prefs.notifications_enabled),
            is_radio: false,
            action: Some(TrayMenuAction::ToggleNotifications),
        });

        let auto_id = alloc();
        actions.insert(auto_id, TrayMenuAction::ToggleAutostart);
        items.push(TrayMenuItem::Action {
            id: auto_id,
            label: "Start on Login".to_string(),
            enabled: true,
            checked: Some(autostart_enabled),
            is_radio: false,
            action: Some(TrayMenuAction::ToggleAutostart),
        });

        items.push(TrayMenuItem::Separator { id: alloc() });

        let quit_id = alloc();
        actions.insert(quit_id, TrayMenuAction::Quit);
        items.push(TrayMenuItem::Action {
            id: quit_id,
            label: "Quit Tokemon Tray".to_string(),
            enabled: true,
            checked: None,
            is_radio: false,
            action: Some(TrayMenuAction::Quit),
        });

        Self { items, actions }
    }

    #[must_use]
    pub fn action_for_id(&self, id: i32) -> Option<&TrayMenuAction> {
        self.actions.get(&id)
    }

    /// Find an item by numeric ID across the entire menu tree.
    #[must_use]
    pub fn find_item(&self, id: i32) -> Option<&TrayMenuItem> {
        fn walk(items: &[TrayMenuItem], target: i32) -> Option<&TrayMenuItem> {
            for item in items {
                match item {
                    TrayMenuItem::Separator { id } | TrayMenuItem::Action { id, .. } => {
                        if *id == target {
                            return Some(item);
                        }
                    }
                    TrayMenuItem::Submenu { id, children, .. } => {
                        if *id == target {
                            return Some(item);
                        }
                        if let Some(found) = walk(children, target) {
                            return Some(found);
                        }
                    }
                }
            }
            None
        }
        walk(&self.items, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::borrow::Cow;

    fn rec(
        ts: DateTime<Utc>,
        provider: &'static str,
        model: &str,
        tokens: u64,
        cost: Option<f64>,
        session: Option<&str>,
    ) -> Record {
        Record {
            timestamp: ts,
            provider: Cow::Borrowed(provider),
            model: Some(model.to_string()),
            input_tokens: tokens,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: cost,
            message_id: None,
            request_id: None,
            session_id: session.map(str::to_string),
        }
    }

    #[test]
    fn snapshot_ranks_models_respects_metric_and_disambiguates_duplicates() {
        let now = Utc.with_ymd_and_hms(2026, 7, 15, 14, 30, 0).unwrap();
        let records = vec![
            rec(
                now - Duration::minutes(2),
                "claude-code",
                "claude-sonnet-4-6",
                10_000,
                Some(3.0),
                Some("s1"),
            ),
            rec(
                now - Duration::minutes(3),
                "opencode",
                "claude-sonnet-4-6",
                50_000,
                Some(1.0),
                Some("s2"),
            ),
            rec(
                now - Duration::minutes(4),
                "codex",
                "gpt-5",
                100_000,
                Some(0.5),
                Some("s3"),
            ),
        ];
        let mut cfg = Config::default();
        cfg.budget.daily = Some(10.0);

        let prefs_cost = TrayPreferences::default();
        let snap_cost = build_snapshot_at(&records, &cfg, &prefs_cost, true, now);
        assert_eq!(snap_cost.active_sessions, 3);
        assert_eq!(snap_cost.top_models.len(), 3);
        assert_eq!(snap_cost.top_models[0].provider_display, "Claude Code");
        assert!(snap_cost.top_models[0].show_provider_suffix);
        assert!(snap_cost.top_models[1].show_provider_suffix);
        assert!(!snap_cost.top_models[2].show_provider_suffix);
        assert_eq!(
            snap_cost.budget.as_ref().map(|b| b.label),
            Some("Daily budget")
        );

        // Switching metric to Tokens flips top model to gpt-5 (100K tokens)
        let prefs_tok = TrayPreferences {
            metric: TrayMetric::Tokens,
            ..TrayPreferences::default()
        };
        let snap_tok = build_snapshot_at(&records, &cfg, &prefs_tok, true, now);
        assert!(!snap_tok.use_cost_metric());
        assert_eq!(snap_tok.top_models[0].display_name, "gpt-5");
    }

    #[test]
    fn budget_suppressed_on_all_time_and_no_cost() {
        let now = Utc.with_ymd_and_hms(2026, 7, 15, 14, 0, 0).unwrap();
        let records = vec![rec(
            now,
            "claude-code",
            "claude-opus-4-6",
            1_000,
            Some(15.0),
            None,
        )];
        let mut cfg = Config::default();
        cfg.budget.daily = Some(10.0);
        cfg.budget.monthly = Some(100.0);

        let all_prefs = TrayPreferences {
            scope: TrayScope::AllTime,
            ..TrayPreferences::default()
        };
        let snap_all = build_snapshot_at(&records, &cfg, &all_prefs, true, now);
        assert!(snap_all.budget.is_none());

        cfg.no_cost = true;
        let today_prefs = TrayPreferences::default();
        let snap_no_cost = build_snapshot_at(&records, &cfg, &today_prefs, true, now);
        assert!(snap_no_cost.budget.is_none());
        assert!(!snap_no_cost.cost_available);
    }

    #[test]
    fn tooltip_short_always_respects_windows_127_utf16_cap() {
        let now = Utc.with_ymd_and_hms(2026, 7, 15, 14, 0, 0).unwrap();
        let records = vec![rec(
            now,
            "claude-code",
            "extremely-long-custom-deployment-model-name-for-windows-tooltip-truncation-verification-1234567890",
            9_500_000,
            Some(123.45),
            Some("sess-1"),
        )];
        let mut cfg = Config::default();
        cfg.budget.daily = Some(100.0);
        let snap = build_snapshot_at(&records, &cfg, &TrayPreferences::default(), true, now);
        let tip = format_tooltip_short(&snap);
        let utf16_len: usize = tip.chars().map(char::len_utf16).sum();
        assert!(
            utf16_len <= WINDOWS_TOOLTIP_MAX_CHARS,
            "utf16_len={utf16_len}"
        );
    }

    #[test]
    fn waybar_json_escapes_pango_and_sets_severity_class() {
        let now = Utc.with_ymd_and_hms(2026, 7, 15, 14, 0, 0).unwrap();
        let records = vec![rec(now, "custom", "model<a&b>", 5_000, Some(12.0), None)];
        let mut cfg = Config::default();
        cfg.budget.daily = Some(10.0);
        let snap = build_snapshot_at(&records, &cfg, &TrayPreferences::default(), true, now);
        let payload = build_waybar_payload(&snap);
        assert_eq!(payload.class, "exceeded");
        assert_eq!(payload.percentage, 100);
        assert!(payload.tooltip.contains("model&lt;a&amp;b&gt;"));
        let parsed: serde_json::Value = serde_json::from_str(&format_waybar_json(&snap)).unwrap();
        assert_eq!(parsed["class"], "exceeded");
    }

    #[test]
    fn budget_alert_tracker_is_edge_triggered_and_resets_daily() {
        let day1 = Utc.with_ymd_and_hms(2026, 7, 15, 10, 0, 0).unwrap();
        let day2 = Utc.with_ymd_and_hms(2026, 7, 16, 10, 0, 0).unwrap();
        let mut cfg = Config::default();
        cfg.budget.daily = Some(10.0);
        let prefs = TrayPreferences::default();
        let mut tracker = BudgetAlertTracker::default();

        // 50% -> no alert
        let snap50 = build_snapshot_at(
            &[rec(day1, "codex", "gpt-5", 100, Some(5.0), None)],
            &cfg,
            &prefs,
            true,
            day1,
        );
        assert!(tracker.check(&snap50, day1.date_naive()).is_none());

        // 85% -> Warning fires once, second check suppressed
        let snap85 = build_snapshot_at(
            &[rec(day1, "codex", "gpt-5", 100, Some(8.5), None)],
            &cfg,
            &prefs,
            true,
            day1,
        );
        let alert1 = tracker
            .check(&snap85, day1.date_naive())
            .expect("warning alert");
        assert!(!alert1.is_critical);
        assert!(tracker.check(&snap85, day1.date_naive()).is_none());

        // 105% -> Exceeded fires once, second check suppressed
        let snap105 = build_snapshot_at(
            &[rec(day1, "codex", "gpt-5", 100, Some(10.5), None)],
            &cfg,
            &prefs,
            true,
            day1,
        );
        let alert2 = tracker
            .check(&snap105, day1.date_naive())
            .expect("exceeded alert");
        assert!(alert2.is_critical);
        assert!(tracker.check(&snap105, day1.date_naive()).is_none());

        // Next calendar day -> resets and fires again
        let snap_day2 = build_snapshot_at(
            &[rec(day2, "codex", "gpt-5", 100, Some(9.0), None)],
            &cfg,
            &prefs,
            true,
            day2,
        );
        assert!(tracker.check(&snap_day2, day2.date_naive()).is_some());
    }

    #[test]
    fn preferences_roundtrip_and_menu_actions_resolve() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("tray.toml");
        let mut prefs = TrayPreferences {
            scope: TrayScope::Week,
            metric: TrayMetric::Cost,
            icon_style: TrayIconStyle::TrafficLight,
            refresh_interval_secs: 30,
            notifications_enabled: false,
            disabled_providers: BTreeSet::from(["cursor".to_string()]),
        };
        prefs.save_to(&path).unwrap();
        let loaded = TrayPreferences::load_from(&path);
        assert_eq!(loaded, prefs);

        let now = Utc.with_ymd_and_hms(2026, 7, 15, 14, 0, 0).unwrap();
        let records = vec![
            rec(
                now,
                "claude-code",
                "claude-sonnet-4-6",
                1_000,
                Some(1.0),
                None,
            ),
            rec(now, "cursor", "gpt-5", 500, Some(0.5), None),
        ];
        let snap = build_snapshot_at(&records, &Config::default(), &prefs, true, now);
        let menu = TrayMenuModel::build(&snap, &prefs, true);
        // Provider denylist hides cursor from metrics while keeping it toggleable in menu
        assert_eq!(snap.providers.len(), 2);
        assert_eq!(snap.headline_requests, 1);
        let quit_exists = (1..100).any(|id| menu.action_for_id(id) == Some(&TrayMenuAction::Quit));
        assert!(quit_exists);
        prefs.disabled_providers.clear();
        assert!(prefs.provider_enabled("cursor"));
    }
}
