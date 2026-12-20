use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::paths;

const CONFIG_FILENAME: &str = "config.toml";

const fn default_true() -> bool {
    true
}

/// Default subcommand when none is specified on the CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefaultCommand {
    Daily,
    Weekly,
    Monthly,
}

impl DefaultCommand {
    /// Cycle to the next value (used by the TUI settings editor).
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Daily => Self::Weekly,
            Self::Weekly => Self::Monthly,
            Self::Monthly => Self::Daily,
        }
    }

    /// Cycle to the previous value (used by the TUI settings editor).
    #[must_use]
    pub fn prev(self) -> Self {
        match self {
            Self::Daily => Self::Monthly,
            Self::Weekly => Self::Daily,
            Self::Monthly => Self::Weekly,
        }
    }
}

impl std::fmt::Display for DefaultCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Daily => f.write_str("daily"),
            Self::Weekly => f.write_str("weekly"),
            Self::Monthly => f.write_str("monthly"),
        }
    }
}

/// Sort order for CLI table output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigSortOrder {
    Asc,
    Desc,
}

impl ConfigSortOrder {
    /// Cycle to the next value (used by the TUI settings editor).
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }
}

impl std::fmt::Display for ConfigSortOrder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Asc => f.write_str("asc"),
            Self::Desc => f.write_str("desc"),
        }
    }
}

/// Which metric to use for sparkline trendlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SparklineMetric {
    Tokens,
    Cost,
}

impl SparklineMetric {
    /// Cycle to the next value (used by the TUI settings editor).
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Tokens => Self::Cost,
            Self::Cost => Self::Tokens,
        }
    }
}

impl std::fmt::Display for SparklineMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tokens => f.write_str("tokens"),
            Self::Cost => f.write_str("cost"),
        }
    }
}

/// Timezone used for calendar-day, week, and month boundaries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TimezoneMode {
    #[default]
    Utc,
    Local,
    Iana(chrono_tz::Tz),
}

impl std::fmt::Display for TimezoneMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Utc => f.write_str("utc"),
            Self::Local => f.write_str("local"),
            Self::Iana(tz) => f.write_str(tz.name()),
        }
    }
}

impl std::str::FromStr for TimezoneMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("utc") {
            Ok(Self::Utc)
        } else if trimmed.eq_ignore_ascii_case("local") {
            Ok(Self::Local)
        } else {
            trimmed
                .parse::<chrono_tz::Tz>()
                .map(Self::Iana)
                .map_err(|_| {
                    format!(
                        "invalid timezone '{trimmed}'; expected 'utc', 'local', or a valid IANA zone such as 'America/New_York'"
                    )
                })
        }
    }
}

impl Serialize for TimezoneMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for TimezoneMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

/// Color theme preset for the TUI dashboard.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TuiTheme {
    #[default]
    Dark,
    Light,
    Colorblind,
}

impl TuiTheme {
    /// Cycle to the next theme preset.
    #[must_use]
    pub fn cycle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Colorblind,
            Self::Colorblind => Self::Dark,
        }
    }

    /// Cycle to the previous theme preset.
    #[must_use]
    pub fn prev(self) -> Self {
        match self {
            Self::Dark => Self::Colorblind,
            Self::Light => Self::Dark,
            Self::Colorblind => Self::Light,
        }
    }

    /// Human-readable label for the theme preset.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Colorblind => "Colorblind",
        }
    }
}

impl std::fmt::Display for TuiTheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dark => f.write_str("dark"),
            Self::Light => f.write_str("light"),
            Self::Colorblind => f.write_str("colorblind"),
        }
    }
}

/// Visibility preference for the toggleable inline 24×7 Activity Profile pane.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InlineProfileMode {
    /// Embed automatically whenever surplus vertical space is available.
    #[default]
    Auto,
    /// Explicitly pinned open whenever the window fits the inline profile pane.
    Shown,
    /// Explicitly hidden until toggled back on.
    Hidden,
}

impl std::fmt::Display for InlineProfileMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => f.write_str("auto"),
            Self::Shown => f.write_str("shown"),
            Self::Hidden => f.write_str("hidden"),
        }
    }
}

impl std::str::FromStr for InlineProfileMode {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "shown" | "show" | "on" => Ok(Self::Shown),
            "hidden" | "hide" | "off" => Ok(Self::Hidden),
            _ => Err("expected auto, shown, or hidden"),
        }
    }
}

/// Active mode for the right-sidebar breakdown tile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BreakdownMode {
    #[default]
    Clients,
    ApiProviders,
    /// Subscription quota (5-hour / weekly limits) for detected tools.
    Quota,
}

impl std::fmt::Display for BreakdownMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Clients => f.write_str("clients"),
            Self::ApiProviders => f.write_str("api_providers"),
            Self::Quota => f.write_str("quota"),
        }
    }
}

impl std::str::FromStr for BreakdownMode {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "clients" => Ok(Self::Clients),
            "api_providers" | "apis" | "api-providers" => Ok(Self::ApiProviders),
            "quota" | "limits" => Ok(Self::Quota),
            _ => Err("expected clients, api_providers, or quota"),
        }
    }
}

/// Active timeline mode for the bottom-left velocity chart tile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VelocityMode {
    #[default]
    Today,
    #[serde(rename = "daily_14d")]
    Daily14d,
}

impl std::fmt::Display for VelocityMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Today => f.write_str("today"),
            Self::Daily14d => f.write_str("daily_14d"),
        }
    }
}

impl std::str::FromStr for VelocityMode {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "today" => Ok(Self::Today),
            "daily_14d" | "daily-14d" | "14d" => Ok(Self::Daily14d),
            _ => Err("expected today or daily_14d"),
        }
    }
}

/// Active sub-view for the bottom-right Bento tile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BottomRightMode {
    #[default]
    Sessions,
    Heatmap,
    #[serde(rename = "rhythm_24x7")]
    Rhythm24x7,
}

impl std::fmt::Display for BottomRightMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sessions => f.write_str("sessions"),
            Self::Heatmap => f.write_str("heatmap"),
            Self::Rhythm24x7 => f.write_str("rhythm_24x7"),
        }
    }
}

impl std::str::FromStr for BottomRightMode {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sessions" => Ok(Self::Sessions),
            "heatmap" => Ok(Self::Heatmap),
            "rhythm_24x7" | "rhythm-24x7" | "24x7" => Ok(Self::Rhythm24x7),
            _ => Err("expected sessions, heatmap, or rhythm_24x7"),
        }
    }
}

/// Identifier for a configurable dashboard pane in the Bento layout engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BentoPane {
    UsageTable,
    CacheMix,
    Breakdown,
    Quota,
    Pace,
    Velocity,
    BottomRight,
    Profile,
}

impl BentoPane {
    pub const ALL: [Self; 8] = [
        Self::UsageTable,
        Self::CacheMix,
        Self::Breakdown,
        Self::Quota,
        Self::Pace,
        Self::Velocity,
        Self::BottomRight,
        Self::Profile,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UsageTable => "table",
            Self::CacheMix => "cache",
            Self::Breakdown => "breakdown",
            Self::Quota => "quota",
            Self::Pace => "pace",
            Self::Velocity => "velocity",
            Self::BottomRight => "sessions",
            Self::Profile => "profile",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::UsageTable => "Usage Table",
            Self::CacheMix => "Cache & Mix",
            Self::Breakdown => "Breakdown",
            Self::Quota => "Quota",
            Self::Pace => "Pace & Forecast",
            Self::Velocity => "Velocity",
            Self::BottomRight => "Sessions / Heatmap",
            Self::Profile => "24×7 Profile",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::UsageTable => "Models, history & sessions table",
            Self::CacheMix => "Token mix & cache hit ratio",
            Self::Breakdown => "Clients & APIs share bars",
            Self::Quota => "Rolling 5h & weekly limits",
            Self::Pace => "Budget pace & forecast",
            Self::Velocity => "Spend/token timeline chart",
            Self::BottomRight => "Top sessions, heatmap & rhythm",
            Self::Profile => "Inline 24×7 activity heatmap",
        }
    }
}

impl std::fmt::Display for BentoPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for BentoPane {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "table" | "usage_table" | "usage-table" | "models" | "history" => Ok(Self::UsageTable),
            "cache" | "cache_mix" | "cache-mix" | "mix" => Ok(Self::CacheMix),
            "breakdown" | "clients" | "apis" | "api_providers" => Ok(Self::Breakdown),
            "quota" | "limits" => Ok(Self::Quota),
            "pace" | "forecast" => Ok(Self::Pace),
            "velocity" | "chart" | "timeline" | "spikes" => Ok(Self::Velocity),
            "sessions" | "bottom_right" | "bottom-right" | "heatmap" | "rhythm" => {
                Ok(Self::BottomRight)
            }
            "profile" | "activity" => Ok(Self::Profile),
            _ => {
                Err("expected table, cache, breakdown, quota, pace, velocity, sessions, or profile")
            }
        }
    }
}

/// Width/stacking mode for a pane in a custom Bento layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneSpan {
    /// Pair side-by-side with an adjacent `Auto`/`Half` pane when the terminal is wide enough.
    #[default]
    Auto,
    /// Prefer half-width pairing side-by-side with an adjacent `Half`/`Auto` pane.
    Half,
    /// Always occupy the full terminal width (stack vertically even on wide terminals).
    Full,
}

impl PaneSpan {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Half => "Half",
            Self::Full => "Full",
        }
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Auto => Self::Half,
            Self::Half => Self::Full,
            Self::Full => Self::Auto,
        }
    }

    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::Auto => Self::Full,
            Self::Half => Self::Auto,
            Self::Full => Self::Half,
        }
    }
}

/// One ordered pane entry in a user-customized Bento layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BentoPaneSlot {
    pub pane: BentoPane,
    pub visible: bool,
    pub span: PaneSpan,
}

impl Default for BentoPaneSlot {
    fn default() -> Self {
        Self {
            pane: BentoPane::UsageTable,
            visible: true,
            span: PaneSpan::Auto,
        }
    }
}

/// Canonical starting order for the interactive Bento Layout Editor.
#[must_use]
pub fn default_bento_layout() -> Vec<BentoPaneSlot> {
    vec![
        BentoPaneSlot {
            pane: BentoPane::UsageTable,
            visible: true,
            span: PaneSpan::Full,
        },
        BentoPaneSlot {
            pane: BentoPane::CacheMix,
            visible: true,
            span: PaneSpan::Half,
        },
        BentoPaneSlot {
            pane: BentoPane::Breakdown,
            visible: true,
            span: PaneSpan::Half,
        },
        BentoPaneSlot {
            pane: BentoPane::Quota,
            visible: true,
            span: PaneSpan::Half,
        },
        BentoPaneSlot {
            pane: BentoPane::Pace,
            visible: true,
            span: PaneSpan::Half,
        },
        BentoPaneSlot {
            pane: BentoPane::Velocity,
            visible: true,
            span: PaneSpan::Half,
        },
        BentoPaneSlot {
            pane: BentoPane::BottomRight,
            visible: true,
            span: PaneSpan::Half,
        },
        BentoPaneSlot {
            pane: BentoPane::Profile,
            visible: false,
            span: PaneSpan::Full,
        },
    ]
}

/// Normalize a user-provided layout list so every [`BentoPane`] appears exactly once.
#[must_use]
pub fn normalized_bento_layout(slots: &[BentoPaneSlot]) -> Vec<BentoPaneSlot> {
    if slots.is_empty() {
        return default_bento_layout();
    }
    let mut out = Vec::with_capacity(BentoPane::ALL.len());
    for slot in slots {
        if !out.iter().any(|s: &BentoPaneSlot| s.pane == slot.pane) {
            out.push(slot.clone());
        }
    }
    for default_slot in default_bento_layout() {
        if !out.iter().any(|s| s.pane == default_slot.pane) {
            out.push(default_slot);
        }
    }
    out
}

/// Persisted TUI Bento dashboard layout & tile preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BentoConfig {
    pub enabled: bool,
    pub inline_profile: InlineProfileMode,
    pub breakdown: BreakdownMode,
    pub velocity: VelocityMode,
    pub bottom_right: BottomRightMode,
    /// Optional free-form pane order, visibility, and row-stacking rules.
    /// When empty, uses the built-in responsive wide/narrow dashboard layout.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layout: Vec<BentoPaneSlot>,
}

impl Default for BentoConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            inline_profile: InlineProfileMode::Auto,
            breakdown: BreakdownMode::Clients,
            velocity: VelocityMode::Today,
            bottom_right: BottomRightMode::Sessions,
            layout: Vec::new(),
        }
    }
}

/// User configuration for tokemon
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Default subcommand when none specified
    pub default_command: DefaultCommand,

    /// Default output format: "table" or "json"
    pub default_format: String,

    /// Whether to show per-model breakdown by default (like --breakdown)
    pub breakdown: bool,

    /// Skip cost calculation by default
    pub no_cost: bool,

    /// Use offline pricing by default
    pub offline: bool,

    /// Default providers to show (empty = all available)
    pub providers: Vec<String>,

    /// Column visibility settings
    pub columns: ColumnConfig,

    /// Sort order for CLI table output
    pub sort_order: ConfigSortOrder,

    /// Always re-discover files (ignore cache freshness)
    pub refresh: bool,

    /// Always re-parse all files from disk (ignore cached data)
    pub reparse: bool,

    /// Budget limits for pacemaker
    pub budget: BudgetConfig,

    /// Polling interval for `tokemon top` in seconds (0 = use default of 2s)
    pub tick_interval: u64,

    /// Calendar-day timezone for aggregation and date filtering ("utc" or "local")
    pub timezone: TimezoneMode,

    /// Show sparkline trendlines in summary cards
    pub show_sparklines: bool,

    /// Sparkline metric for trendlines
    pub sparkline_metric: SparklineMetric,

    /// Today sparkline bucket size in minutes (default: 10)
    pub today_bucket_mins: u64,

    /// This Week sparkline bucket size in hours (default: 4)
    pub week_bucket_hours: u64,

    /// This Month sparkline bucket size in days (default: 1)
    pub month_bucket_days: u64,

    /// Color theme preset for `tokemon top`
    #[serde(default)]
    pub theme: TuiTheme,

    /// Persisted multi-tile Bento dashboard & inline profile preferences
    #[serde(default)]
    pub bento: BentoConfig,

    /// Display currency ISO 4217 code (e.g. "USD", "EUR", "GBP", "JPY")
    pub display_currency: String,

    /// Optional custom FX multiplier relative to 1 USD (overrides cached/fetched rates)
    pub fx_rate: Option<f64>,

    /// Check GitHub Releases in the background when launching `tokemon top`
    #[serde(default = "default_true")]
    pub check_updates: bool,
}

/// Budget limits for the pacemaker system (all in USD)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct BudgetConfig {
    /// Daily spending limit
    pub daily: Option<f64>,
    /// Weekly spending limit
    pub weekly: Option<f64>,
    /// Monthly spending limit
    pub monthly: Option<f64>,
    /// Pace weekly and monthly budgets over Mon–Fri workdays only
    pub workdays_only: bool,
}

/// Which columns to display in table output
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnConfig {
    pub date: bool,
    pub model: bool,
    pub api_provider: bool,
    pub client: bool,
    pub input: bool,
    pub output: bool,
    pub cache_write: bool,
    pub cache_read: bool,
    pub cache_hit: bool,
    pub thinking: bool,
    pub requests: bool,
    pub total_tokens: bool,
    pub cost: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_command: DefaultCommand::Daily,
            default_format: "table".to_string(),
            breakdown: false,
            no_cost: false,
            offline: false,
            providers: Vec::new(),
            columns: ColumnConfig::default(),
            sort_order: ConfigSortOrder::Asc,
            refresh: false,
            reparse: false,
            budget: BudgetConfig::default(),
            tick_interval: 0,
            timezone: TimezoneMode::Utc,
            show_sparklines: true,
            sparkline_metric: SparklineMetric::Tokens,
            today_bucket_mins: 10,
            week_bucket_hours: 4,
            month_bucket_days: 1,
            theme: TuiTheme::Dark,
            bento: BentoConfig::default(),
            display_currency: "USD".to_string(),
            fx_rate: None,
            check_updates: true,
        }
    }
}

impl Default for ColumnConfig {
    fn default() -> Self {
        Self {
            date: true,
            model: true,
            api_provider: true,
            client: true,
            input: true,
            output: true,
            cache_write: true,
            cache_read: true,
            cache_hit: true,
            thinking: true,
            requests: true,
            total_tokens: true,
            cost: true,
        }
    }
}

impl Config {
    /// Load config from ~/.config/tokemon/config.toml, falling back to defaults
    pub fn load() -> Self {
        let path = Self::config_path();
        match fs::read_to_string(&path) {
            Ok(content) => match toml::from_str::<Config>(&content) {
                Ok(config) => config.validated(),
                Err(e) => {
                    eprintln!(
                        "[tokemon] Warning: failed to parse {}: {}; using defaults",
                        path.display(),
                        e
                    );
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    /// Validate config values, replacing invalid ones with defaults.
    ///
    /// `default_command`, `sort_order`, and `sparkline_metric` are enums
    /// with `#[serde(rename_all = "lowercase")]`, so invalid TOML values
    /// are caught at deserialization time and never reach this method.
    fn validated(mut self) -> Self {
        let defaults = Self::default();

        let normalized_fmt = self.default_format.trim().to_ascii_lowercase();
        if matches!(normalized_fmt.as_str(), "table" | "json") {
            self.default_format = normalized_fmt;
        } else {
            eprintln!(
                "[tokemon] Warning: invalid default_format '{}'; using '{}'",
                self.default_format, defaults.default_format
            );
            self.default_format = defaults.default_format;
        }

        for (label, slot) in [
            ("budget.daily", &mut self.budget.daily),
            ("budget.weekly", &mut self.budget.weekly),
            ("budget.monthly", &mut self.budget.monthly),
        ] {
            if let Some(limit) = *slot {
                if !limit.is_finite() || limit <= 0.0 {
                    eprintln!("[tokemon] Warning: invalid {label} ({limit}); ignoring limit");
                    *slot = None;
                }
            }
        }

        // Clamp bucket sizes to sensible ranges
        if self.today_bucket_mins == 0 || self.today_bucket_mins > 60 {
            self.today_bucket_mins = defaults.today_bucket_mins;
        }
        if self.week_bucket_hours == 0 || self.week_bucket_hours > 24 {
            self.week_bucket_hours = defaults.week_bucket_hours;
        }
        if self.month_bucket_days == 0 || self.month_bucket_days > 7 {
            self.month_bucket_days = defaults.month_bucket_days;
        }

        if self.tick_interval > 300 {
            eprintln!(
                "[tokemon] Warning: tick_interval {} exceeds maximum (300s); clamping",
                self.tick_interval
            );
            self.tick_interval = 300;
        }

        if let Some(code) = crate::currency::normalized_code(&self.display_currency) {
            self.display_currency = code;
        } else {
            eprintln!(
                "[tokemon] Warning: invalid display_currency '{}'; using '{}'",
                self.display_currency, defaults.display_currency
            );
            self.display_currency = defaults.display_currency;
        }

        if let Some(rate) = self.fx_rate {
            if !rate.is_finite() || rate <= 0.0 {
                eprintln!("[tokemon] Warning: invalid fx_rate ({rate}); ignoring override");
                self.fx_rate = None;
            }
        }

        self
    }

    /// Write the default config to disk (for `tokemon init`)
    pub fn write_default() -> anyhow::Result<PathBuf> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            paths::ensure_private_dir(parent)?;
        }
        let default = Self::default();
        let content = toml::to_string_pretty(&default)?;
        let header = "# Tokemon configuration\n\
                      # Location: ~/.config/tokemon/config.toml\n\
                      #\n\
                      # Changes here affect default behavior.\n\
                      # CLI flags always override config values.\n\n";
        fs::write(&path, format!("{header}{content}"))?;
        let _ = paths::set_private_file_permissions(&path);
        Ok(path)
    }

    /// Save the current config to disk.
    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::config_path();
        let mut document = match fs::read_to_string(&path) {
            Ok(existing) => toml::from_str::<toml::Value>(&existing)
                .map_err(|e| anyhow::anyhow!("failed to parse {}: {e}", path.display()))?,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                toml::Value::Table(toml::map::Map::new())
            }
            Err(error) => return Err(error.into()),
        };
        let updated = toml::Value::try_from(self)?;
        merge_toml_tables(&mut document, updated);
        if self.fx_rate.is_none() {
            if let Some(root_table) = document.as_table_mut() {
                root_table.remove("fx_rate");
            }
        }
        if let Some(budget_table) = document
            .as_table_mut()
            .and_then(|t| t.get_mut("budget"))
            .and_then(toml::Value::as_table_mut)
        {
            if self.budget.daily.is_none() {
                budget_table.remove("daily");
            }
            if self.budget.weekly.is_none() {
                budget_table.remove("weekly");
            }
            if self.budget.monthly.is_none() {
                budget_table.remove("monthly");
            }
        }
        write_toml_atomic(&path, &document)
    }

    /// Persist only the TUI theme preset to disk without overwriting other
    /// on-disk settings (or leaking ephemeral CLI flags such as `-p`,
    /// `--no-cost`, `--refresh`, or `--reparse`).
    pub fn save_theme(theme: TuiTheme) -> anyhow::Result<()> {
        save_theme_to_path(&Self::config_path(), theme)
    }

    /// Persist only the TUI Bento dashboard layout/mode preferences to disk
    /// without clobbering unrelated settings or ephemeral CLI flags.
    pub fn save_bento(bento: &BentoConfig) -> anyhow::Result<()> {
        save_bento_to_path(&Self::config_path(), bento)
    }

    pub fn config_path() -> PathBuf {
        paths::config_dir().join(CONFIG_FILENAME)
    }

    /// Return all known config keys and their effective values in display order.
    #[must_use]
    pub fn list_entries(&self) -> Vec<(&'static str, String)> {
        vec![
            ("default_command", self.default_command.to_string()),
            ("default_format", self.default_format.clone()),
            ("breakdown", self.breakdown.to_string()),
            ("no_cost", self.no_cost.to_string()),
            ("offline", self.offline.to_string()),
            ("providers", self.providers.join(",")),
            ("sort_order", self.sort_order.to_string()),
            ("refresh", self.refresh.to_string()),
            ("reparse", self.reparse.to_string()),
            ("tick_interval", self.tick_interval.to_string()),
            ("timezone", self.timezone.to_string()),
            ("show_sparklines", self.show_sparklines.to_string()),
            ("sparkline_metric", self.sparkline_metric.to_string()),
            ("today_bucket_mins", self.today_bucket_mins.to_string()),
            ("week_bucket_hours", self.week_bucket_hours.to_string()),
            ("month_bucket_days", self.month_bucket_days.to_string()),
            ("theme", self.theme.to_string()),
            ("display_currency", self.display_currency.clone()),
            ("fx_rate", opt_fx_display(self.fx_rate)),
            ("check_updates", self.check_updates.to_string()),
            ("budget.daily", opt_f64_display(self.budget.daily)),
            ("budget.weekly", opt_f64_display(self.budget.weekly)),
            ("budget.monthly", opt_f64_display(self.budget.monthly)),
            (
                "budget.workdays_only",
                self.budget.workdays_only.to_string(),
            ),
            ("bento.enabled", self.bento.enabled.to_string()),
            (
                "bento.inline_profile",
                self.bento.inline_profile.to_string(),
            ),
            ("bento.breakdown", self.bento.breakdown.to_string()),
            ("bento.velocity", self.bento.velocity.to_string()),
            ("bento.bottom_right", self.bento.bottom_right.to_string()),
            ("columns.date", self.columns.date.to_string()),
            ("columns.model", self.columns.model.to_string()),
            (
                "columns.api_provider",
                self.columns.api_provider.to_string(),
            ),
            ("columns.client", self.columns.client.to_string()),
            ("columns.input", self.columns.input.to_string()),
            ("columns.output", self.columns.output.to_string()),
            ("columns.cache_write", self.columns.cache_write.to_string()),
            ("columns.cache_read", self.columns.cache_read.to_string()),
            ("columns.cache_hit", self.columns.cache_hit.to_string()),
            ("columns.thinking", self.columns.thinking.to_string()),
            ("columns.requests", self.columns.requests.to_string()),
            (
                "columns.total_tokens",
                self.columns.total_tokens.to_string(),
            ),
            ("columns.cost", self.columns.cost.to_string()),
        ]
    }

    /// Look up the effective string representation of a single config key.
    pub fn get_key(&self, key: &str) -> anyhow::Result<String> {
        let normalized = key.trim();
        self.list_entries()
            .into_iter()
            .find(|(k, _)| *k == normalized)
            .map(|(_, v)| v)
            .ok_or_else(|| anyhow::anyhow!("Unknown config key '{normalized}'. Run `tokemon config list` to see available keys."))
    }

    /// Update a single config key in-memory and persist only that key to the config file.
    pub fn set_key(&mut self, key: &str, value: &str) -> anyhow::Result<String> {
        let path = Self::config_path();
        self.set_key_at_path(&path, key, value)
    }

    /// Update a single config key and atomically persist the change to `path`.
    pub fn set_key_at_path(
        &mut self,
        path: &Path,
        key: &str,
        value: &str,
    ) -> anyhow::Result<String> {
        let normalized = key.trim();
        let update = self.apply_key_value(normalized, value)?;
        let mut document = load_or_default_toml_doc(path)?;
        apply_toml_patch(&mut document, update);
        write_toml_atomic(path, &document)?;
        self.get_key(normalized)
    }

    fn apply_key_value(&mut self, key: &str, value: &str) -> anyhow::Result<TomlPatch> {
        if let Some((section, subkey)) = key.split_once('.') {
            return match section {
                "budget" => self.apply_budget_key(subkey, value),
                "bento" => self.apply_bento_key(subkey, value),
                "columns" => self.apply_columns_key(subkey, value),
                _ => anyhow::bail!("Unknown config key '{key}'."),
            };
        }
        self.apply_top_level_key(key, value)
    }

    fn apply_top_level_key(&mut self, key: &str, value: &str) -> anyhow::Result<TomlPatch> {
        let trimmed = value.trim();
        if matches!(key, "display_currency" | "fx_rate") {
            return self.apply_currency_key(key, trimmed);
        }
        let toml_val = match key {
            "default_command" => {
                self.default_command = parse_default_command(trimmed)?;
                toml::Value::String(self.default_command.to_string())
            }
            "default_format" => {
                let normalized = trimmed.to_ascii_lowercase();
                if !matches!(normalized.as_str(), "table" | "json") {
                    anyhow::bail!("default_format must be 'table' or 'json'");
                }
                self.default_format = normalized;
                toml::Value::String(self.default_format.clone())
            }
            "breakdown" => set_bool_field(&mut self.breakdown, trimmed)?,
            "no_cost" => set_bool_field(&mut self.no_cost, trimmed)?,
            "offline" => set_bool_field(&mut self.offline, trimmed)?,
            "refresh" => set_bool_field(&mut self.refresh, trimmed)?,
            "reparse" => set_bool_field(&mut self.reparse, trimmed)?,
            "check_updates" => set_bool_field(&mut self.check_updates, trimmed)?,
            "show_sparklines" => set_bool_field(&mut self.show_sparklines, trimmed)?,
            "providers" => {
                self.providers = value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
                toml::Value::Array(
                    self.providers
                        .iter()
                        .cloned()
                        .map(toml::Value::String)
                        .collect(),
                )
            }
            "sort_order" => {
                self.sort_order = match trimmed.to_ascii_lowercase().as_str() {
                    "asc" => ConfigSortOrder::Asc,
                    "desc" => ConfigSortOrder::Desc,
                    _ => anyhow::bail!("sort_order must be 'asc' or 'desc'"),
                };
                toml::Value::String(self.sort_order.to_string())
            }
            "tick_interval" => {
                let v = parse_bounded_u64(trimmed, 0, 300, "tick_interval")?;
                self.tick_interval = v;
                toml::Value::Integer(i64::try_from(v)?)
            }
            "timezone" => {
                let tz: TimezoneMode = trimmed.parse().map_err(anyhow::Error::msg)?;
                self.timezone = tz;
                toml::Value::String(tz.to_string())
            }
            "sparkline_metric" => {
                self.sparkline_metric = match trimmed.to_ascii_lowercase().as_str() {
                    "tokens" => SparklineMetric::Tokens,
                    "cost" => SparklineMetric::Cost,
                    _ => anyhow::bail!("sparkline_metric must be 'tokens' or 'cost'"),
                };
                toml::Value::String(self.sparkline_metric.to_string())
            }
            "today_bucket_mins" => {
                let v = parse_bounded_u64(trimmed, 1, 60, "today_bucket_mins")?;
                self.today_bucket_mins = v;
                toml::Value::Integer(i64::try_from(v)?)
            }
            "week_bucket_hours" => {
                let v = parse_bounded_u64(trimmed, 1, 24, "week_bucket_hours")?;
                self.week_bucket_hours = v;
                toml::Value::Integer(i64::try_from(v)?)
            }
            "month_bucket_days" => {
                let v = parse_bounded_u64(trimmed, 1, 7, "month_bucket_days")?;
                self.month_bucket_days = v;
                toml::Value::Integer(i64::try_from(v)?)
            }
            "theme" => {
                self.theme = match trimmed.to_ascii_lowercase().as_str() {
                    "dark" => TuiTheme::Dark,
                    "light" => TuiTheme::Light,
                    "colorblind" => TuiTheme::Colorblind,
                    _ => anyhow::bail!("theme must be 'dark', 'light', or 'colorblind'"),
                };
                toml::Value::String(self.theme.to_string())
            }
            _ => anyhow::bail!("Unknown config key '{key}'."),
        };
        Ok(TomlPatch::Set {
            section: None,
            key: key.to_string(),
            value: toml_val,
        })
    }

    fn apply_currency_key(&mut self, key: &str, trimmed: &str) -> anyhow::Result<TomlPatch> {
        match key {
            "display_currency" => {
                let code = crate::currency::parse_currency_code(trimmed)?;
                self.display_currency.clone_from(&code);
                Ok(TomlPatch::Set {
                    section: None,
                    key: key.to_string(),
                    value: toml::Value::String(code),
                })
            }
            "fx_rate" => {
                let parsed = parse_optional_positive_f64(trimmed, "fx_rate")?;
                self.fx_rate = parsed;
                Ok(match parsed {
                    Some(v) => TomlPatch::Set {
                        section: None,
                        key: key.to_string(),
                        value: toml::Value::Float(v),
                    },
                    None => TomlPatch::Remove {
                        section: None,
                        key: key.to_string(),
                    },
                })
            }
            _ => anyhow::bail!("Unknown config key '{key}'."),
        }
    }

    fn apply_budget_key(&mut self, subkey: &str, value: &str) -> anyhow::Result<TomlPatch> {
        let trimmed = value.trim();
        match subkey {
            "daily" | "weekly" | "monthly" => {
                let parsed = parse_optional_budget(trimmed)?;
                let slot = match subkey {
                    "daily" => &mut self.budget.daily,
                    "weekly" => &mut self.budget.weekly,
                    _ => &mut self.budget.monthly,
                };
                *slot = parsed;
                Ok(match parsed {
                    Some(v) => TomlPatch::Set {
                        section: Some("budget"),
                        key: subkey.to_string(),
                        value: toml::Value::Float(v),
                    },
                    None => TomlPatch::Remove {
                        section: Some("budget"),
                        key: subkey.to_string(),
                    },
                })
            }
            "workdays_only" => {
                let toml_val = set_bool_field(&mut self.budget.workdays_only, trimmed)?;
                Ok(TomlPatch::Set {
                    section: Some("budget"),
                    key: subkey.to_string(),
                    value: toml_val,
                })
            }
            _ => anyhow::bail!("Unknown config key 'budget.{subkey}'."),
        }
    }

    fn apply_bento_key(&mut self, subkey: &str, value: &str) -> anyhow::Result<TomlPatch> {
        let trimmed = value.trim();
        let toml_val = match subkey {
            "enabled" => set_bool_field(&mut self.bento.enabled, trimmed)?,
            "inline_profile" => {
                let mode: InlineProfileMode = trimmed.parse().map_err(anyhow::Error::msg)?;
                self.bento.inline_profile = mode;
                toml::Value::String(mode.to_string())
            }
            "breakdown" => {
                let mode: BreakdownMode = trimmed.parse().map_err(anyhow::Error::msg)?;
                self.bento.breakdown = mode;
                toml::Value::String(mode.to_string())
            }
            "velocity" => {
                let mode: VelocityMode = trimmed.parse().map_err(anyhow::Error::msg)?;
                self.bento.velocity = mode;
                toml::Value::String(mode.to_string())
            }
            "bottom_right" => {
                let mode: BottomRightMode = trimmed.parse().map_err(anyhow::Error::msg)?;
                self.bento.bottom_right = mode;
                toml::Value::String(mode.to_string())
            }
            _ => anyhow::bail!("Unknown config key 'bento.{subkey}'."),
        };
        Ok(TomlPatch::Set {
            section: Some("bento"),
            key: subkey.to_string(),
            value: toml_val,
        })
    }

    fn apply_columns_key(&mut self, subkey: &str, value: &str) -> anyhow::Result<TomlPatch> {
        let slot = match subkey {
            "date" => &mut self.columns.date,
            "model" => &mut self.columns.model,
            "api_provider" => &mut self.columns.api_provider,
            "client" => &mut self.columns.client,
            "input" => &mut self.columns.input,
            "output" => &mut self.columns.output,
            "cache_write" => &mut self.columns.cache_write,
            "cache_read" => &mut self.columns.cache_read,
            "cache_hit" => &mut self.columns.cache_hit,
            "thinking" => &mut self.columns.thinking,
            "requests" => &mut self.columns.requests,
            "total_tokens" => &mut self.columns.total_tokens,
            "cost" => &mut self.columns.cost,
            _ => anyhow::bail!("Unknown config key 'columns.{subkey}'."),
        };
        let toml_val = set_bool_field(slot, value.trim())?;
        Ok(TomlPatch::Set {
            section: Some("columns"),
            key: subkey.to_string(),
            value: toml_val,
        })
    }
}

enum TomlPatch {
    Set {
        section: Option<&'static str>,
        key: String,
        value: toml::Value,
    },
    Remove {
        section: Option<&'static str>,
        key: String,
    },
}

fn apply_toml_patch(document: &mut toml::Value, patch: TomlPatch) {
    let Some(root) = document.as_table_mut() else {
        return;
    };
    match patch {
        TomlPatch::Set {
            section: None,
            key,
            value,
        } => {
            root.insert(key, value);
        }
        TomlPatch::Set {
            section: Some(sec),
            key,
            value,
        } => {
            let entry = root
                .entry(sec.to_string())
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            if !entry.is_table() {
                *entry = toml::Value::Table(toml::map::Map::new());
            }
            if let Some(subtable) = entry.as_table_mut() {
                subtable.insert(key, value);
            }
        }
        TomlPatch::Remove { section: None, key } => {
            root.remove(&key);
        }
        TomlPatch::Remove {
            section: Some(sec),
            key,
        } => {
            if let Some(subtable) = root.get_mut(sec).and_then(toml::Value::as_table_mut) {
                subtable.remove(&key);
            }
        }
    }
}

fn opt_f64_display(val: Option<f64>) -> String {
    val.map_or_else(|| "unset".to_string(), |v| format!("{v:.2}"))
}

fn opt_fx_display(val: Option<f64>) -> String {
    val.map_or_else(|| "unset".to_string(), |v| v.to_string())
}

fn set_bool_field(target: &mut bool, raw: &str) -> anyhow::Result<toml::Value> {
    let parsed = match raw.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => true,
        "false" | "no" | "off" | "0" => false,
        _ => anyhow::bail!("invalid boolean '{raw}'; expected true/false"),
    };
    *target = parsed;
    Ok(toml::Value::Boolean(parsed))
}

fn parse_default_command(raw: &str) -> anyhow::Result<DefaultCommand> {
    match raw.to_ascii_lowercase().as_str() {
        "daily" => Ok(DefaultCommand::Daily),
        "weekly" => Ok(DefaultCommand::Weekly),
        "monthly" => Ok(DefaultCommand::Monthly),
        _ => anyhow::bail!("default_command must be 'daily', 'weekly', or 'monthly'"),
    }
}

fn parse_bounded_u64(raw: &str, min: u64, max: u64, name: &str) -> anyhow::Result<u64> {
    let v: u64 = raw
        .parse()
        .map_err(|_| anyhow::anyhow!("{name} must be an integer between {min} and {max}"))?;
    if !(min..=max).contains(&v) {
        anyhow::bail!("{name} must be between {min} and {max}");
    }
    Ok(v)
}

fn parse_optional_positive_f64(raw: &str, label: &str) -> anyhow::Result<Option<f64>> {
    if raw.is_empty()
        || raw.eq_ignore_ascii_case("none")
        || raw.eq_ignore_ascii_case("unset")
        || raw.eq_ignore_ascii_case("null")
    {
        return Ok(None);
    }
    let v: f64 = raw
        .parse()
        .map_err(|_| anyhow::anyhow!("{label} must be a positive number or 'unset'"))?;
    if v > 0.0 && v.is_finite() {
        Ok(Some(v))
    } else {
        anyhow::bail!("{label} must be a positive finite number");
    }
}

fn parse_optional_budget(raw: &str) -> anyhow::Result<Option<f64>> {
    parse_optional_positive_f64(raw, "budget limit")
}

fn load_or_default_toml_doc(path: &Path) -> anyhow::Result<toml::Value> {
    let document = match fs::read_to_string(path) {
        Ok(existing) => {
            let parsed = toml::from_str::<toml::Value>(&existing)
                .map_err(|e| anyhow::anyhow!("failed to parse {}: {e}", path.display()))?;
            if !parsed.is_table() {
                anyhow::bail!("expected top-level TOML table in {}", path.display());
            }
            parsed
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            toml::Value::try_from(Config::default())?
        }
        Err(error) => return Err(error.into()),
    };
    Ok(document)
}

fn save_theme_to_path(path: &Path, theme: TuiTheme) -> anyhow::Result<()> {
    let mut document = load_or_default_toml_doc(path)?;
    if let Some(table) = document.as_table_mut() {
        table.insert("theme".to_string(), toml::Value::String(theme.to_string()));
    }
    write_toml_atomic(path, &document)
}

fn save_bento_to_path(path: &Path, bento: &BentoConfig) -> anyhow::Result<()> {
    let mut document = load_or_default_toml_doc(path)?;
    let bento_value = toml::Value::try_from(bento.clone())?;
    if let Some(table) = document.as_table_mut() {
        table.insert("bento".to_string(), bento_value);
    }
    write_toml_atomic(path, &document)
}

fn write_toml_atomic(path: &Path, document: &toml::Value) -> anyhow::Result<()> {
    let content = toml::to_string_pretty(document)?;
    let header = "# Tokemon configuration\n\
                  # Location: ~/.config/tokemon/config.toml\n\
                  #\n\
                  # Changes here affect default behavior.\n\
                  # CLI flags always override config values.\n\n";
    let payload = format!("{header}{content}");
    paths::write_file_atomic_private(path, payload.as_bytes(), true)?;
    Ok(())
}

fn merge_toml_tables(existing: &mut toml::Value, updated: toml::Value) {
    match updated {
        toml::Value::Table(updated_table) => {
            if let toml::Value::Table(existing_table) = existing {
                for (key, value) in updated_table {
                    if let Some(existing_value) = existing_table.get_mut(&key) {
                        merge_toml_tables(existing_value, value);
                    } else {
                        existing_table.insert(key, value);
                    }
                }
            } else {
                *existing = toml::Value::Table(updated_table);
            }
        }
        updated => *existing = updated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_default() {
        let config = Config::default();
        assert_eq!(config.default_command, DefaultCommand::Daily);
        assert_eq!(config.default_format, "table");
        assert!(!config.breakdown);
        assert!(!config.no_cost);
        assert!(!config.offline);
        assert!(config.providers.is_empty());
        assert_eq!(config.sort_order, ConfigSortOrder::Asc);
        assert!(!config.refresh);
        assert!(!config.reparse);
        assert_eq!(config.tick_interval, 0);
        assert!(config.show_sparklines);
        assert_eq!(config.sparkline_metric, SparklineMetric::Tokens);
        assert_eq!(config.today_bucket_mins, 10);
        assert_eq!(config.week_bucket_hours, 4);
        assert_eq!(config.month_bucket_days, 1);
        assert_eq!(config.theme, TuiTheme::Dark);

        assert!(config.columns.date);
        assert!(config.columns.model);
        assert!(config.columns.api_provider);
        assert!(config.columns.client);
        assert!(config.columns.input);
        assert!(config.columns.output);
        assert!(config.columns.cache_write);
        assert!(config.columns.cache_read);
        assert!(config.columns.requests);
        assert!(config.columns.total_tokens);
        assert!(config.columns.cost);

        assert!(config.budget.daily.is_none());
        assert!(config.budget.weekly.is_none());
        assert!(config.budget.monthly.is_none());
    }

    #[test]
    fn existing_column_config_defaults_new_visibility_fields() {
        let config: Config = toml::from_str(
            r#"
            [columns]
            cost = false
            "#,
        )
        .expect("existing config should deserialize");

        assert!(config.columns.requests);
        assert!(config.columns.total_tokens);
        assert!(!config.columns.cost);
    }

    #[test]
    fn test_default_command_enum() {
        assert_eq!(DefaultCommand::Daily.next(), DefaultCommand::Weekly);
        assert_eq!(DefaultCommand::Weekly.next(), DefaultCommand::Monthly);
        assert_eq!(DefaultCommand::Monthly.next(), DefaultCommand::Daily);

        assert_eq!(DefaultCommand::Daily.to_string(), "daily");
        assert_eq!(DefaultCommand::Weekly.to_string(), "weekly");
        assert_eq!(DefaultCommand::Monthly.to_string(), "monthly");
    }

    #[test]
    fn test_config_sort_order_enum() {
        assert_eq!(ConfigSortOrder::Asc.next(), ConfigSortOrder::Desc);
        assert_eq!(ConfigSortOrder::Desc.next(), ConfigSortOrder::Asc);

        assert_eq!(ConfigSortOrder::Asc.to_string(), "asc");
        assert_eq!(ConfigSortOrder::Desc.to_string(), "desc");
    }

    #[test]
    fn test_sparkline_metric_enum() {
        assert_eq!(SparklineMetric::Tokens.next(), SparklineMetric::Cost);
        assert_eq!(SparklineMetric::Cost.next(), SparklineMetric::Tokens);

        assert_eq!(SparklineMetric::Tokens.to_string(), "tokens");
        assert_eq!(SparklineMetric::Cost.to_string(), "cost");
    }

    #[test]
    fn test_config_validated() {
        let mut config = Config::default();
        config.default_format = "invalid".to_string();
        config.today_bucket_mins = 0;
        config.week_bucket_hours = 25;
        config.month_bucket_days = 8;
        config.tick_interval = 400;

        let validated = config.validated();
        assert_eq!(validated.default_format, "table"); // Reset to default
        assert_eq!(validated.today_bucket_mins, 10);
        assert_eq!(validated.week_bucket_hours, 4);
        assert_eq!(validated.month_bucket_days, 1);
        assert_eq!(validated.tick_interval, 300); // Clamped to 300
    }

    #[test]
    fn merging_saved_values_preserves_unknown_keys() {
        let mut existing: toml::Value = toml::from_str(
            r#"
            custom_option = "keep"
            [columns]
            custom_column = true
            cost = false
            "#,
        )
        .expect("valid TOML");
        let updated: toml::Value = toml::from_str(
            r#"
            [columns]
            cost = true
            "#,
        )
        .expect("valid TOML");

        merge_toml_tables(&mut existing, updated);

        let table = existing.as_table().expect("root table");
        assert_eq!(table["custom_option"].as_str(), Some("keep"));
        assert_eq!(table["columns"]["custom_column"].as_bool(), Some(true));
        assert_eq!(table["columns"]["cost"].as_bool(), Some(true));
    }

    #[test]
    fn tui_theme_cycles_labels_and_roundtrips_toml() {
        assert_eq!(TuiTheme::Dark.cycle(), TuiTheme::Light);
        assert_eq!(TuiTheme::Light.cycle(), TuiTheme::Colorblind);
        assert_eq!(TuiTheme::Colorblind.cycle(), TuiTheme::Dark);

        assert_eq!(TuiTheme::Dark.label(), "Dark");
        assert_eq!(TuiTheme::Light.label(), "Light");
        assert_eq!(TuiTheme::Colorblind.label(), "Colorblind");
        assert_eq!(TuiTheme::Dark.to_string(), "dark");
        assert_eq!(TuiTheme::Light.to_string(), "light");
        assert_eq!(TuiTheme::Colorblind.to_string(), "colorblind");

        let omitted: Config = toml::from_str("").expect("empty TOML uses default theme");
        assert_eq!(omitted.theme, TuiTheme::Dark);

        for theme in [TuiTheme::Dark, TuiTheme::Light, TuiTheme::Colorblind] {
            let mut cfg = Config::default();
            cfg.theme = theme;
            let serialized = toml::to_string_pretty(&cfg).expect("serialize config");
            let decoded: Config = toml::from_str(&serialized).expect("deserialize config");
            assert_eq!(decoded.theme, theme);
        }
    }

    #[test]
    fn save_theme_preserves_existing_settings_and_unknown_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        fs::write(
            &path,
            r#"
            providers = ["codex"]
            no_cost = false
            reparse = false
            refresh = false
            custom_extra = "keep-me"
            "#,
        )
        .expect("write initial config");

        save_theme_to_path(&path, TuiTheme::Light).expect("save light theme");

        let raw = fs::read_to_string(&path).expect("read saved config");
        let doc: toml::Value = toml::from_str(&raw).expect("valid toml");
        assert_eq!(doc["theme"].as_str(), Some("light"));
        assert_eq!(doc["custom_extra"].as_str(), Some("keep-me"));

        let decoded: Config = toml::from_str(&raw).expect("decode config");
        assert_eq!(decoded.theme, TuiTheme::Light);
        assert_eq!(decoded.providers, vec!["codex"]);
        assert!(!decoded.no_cost);
        assert!(!decoded.reparse);
        assert!(!decoded.refresh);
    }

    #[test]
    fn save_theme_creates_default_config_when_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("config.toml");

        save_theme_to_path(&path, TuiTheme::Colorblind).expect("save colorblind theme");

        let raw = fs::read_to_string(&path).expect("read created config");
        let decoded: Config = toml::from_str(&raw).expect("decode config");
        assert_eq!(decoded.theme, TuiTheme::Colorblind);
        assert!(decoded.providers.is_empty());
        assert!(!decoded.no_cost);
    }

    #[test]
    fn save_bento_persists_tile_preferences_without_clobbering_other_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        fs::write(
            &path,
            r#"
            providers = ["claude-code"]
            theme = "dark"
            custom_tag = 42
            "#,
        )
        .expect("write initial config");

        let bento = BentoConfig {
            enabled: false,
            inline_profile: InlineProfileMode::Shown,
            breakdown: BreakdownMode::ApiProviders,
            velocity: VelocityMode::Daily14d,
            bottom_right: BottomRightMode::Heatmap,
            layout: vec![BentoPaneSlot {
                pane: BentoPane::Quota,
                visible: true,
                span: PaneSpan::Full,
            }],
        };
        save_bento_to_path(&path, &bento).expect("save bento");

        let raw = fs::read_to_string(&path).expect("read saved config");
        let doc: toml::Value = toml::from_str(&raw).expect("valid toml");
        assert_eq!(doc["custom_tag"].as_integer(), Some(42));
        let decoded: Config = toml::from_str(&raw).expect("decode config");
        assert_eq!(decoded.providers, vec!["claude-code"]);
        assert_eq!(decoded.theme, TuiTheme::Dark);
        assert_eq!(decoded.bento, bento);
    }

    #[test]
    fn timezone_iana_roundtrips_toml_and_rejects_invalid_zone() {
        let mut cfg = Config::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        let val = cfg
            .set_key_at_path(&path, "timezone", "America/New_York")
            .expect("set IANA timezone");
        assert_eq!(val, "America/New_York");
        assert_eq!(
            cfg.timezone,
            TimezoneMode::Iana(chrono_tz::America::New_York)
        );

        let raw = fs::read_to_string(&path).expect("read config");
        let reparsed: Config = toml::from_str(&raw).expect("deserialize IANA tz");
        assert_eq!(
            reparsed.timezone,
            TimezoneMode::Iana(chrono_tz::America::New_York)
        );

        let err = cfg
            .set_key_at_path(&path, "timezone", "Mars/Olympus_Mons")
            .unwrap_err();
        assert!(err.to_string().contains("invalid timezone"), "{err}");
        assert!(toml::from_str::<Config>("timezone = \"Invalid/Zone\"").is_err());
    }

    #[test]
    fn config_get_set_list_preserves_unknown_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        fs::write(&path, "custom_tag = \"keep-me\"\ntheme = \"dark\"\n").unwrap();

        let mut cfg = Config::default();
        assert_eq!(
            cfg.set_key_at_path(&path, "budget.workdays_only", "true")
                .unwrap(),
            "true"
        );
        assert_eq!(
            cfg.set_key_at_path(&path, "budget.weekly", "125.5")
                .unwrap(),
            "125.50"
        );
        assert_eq!(cfg.get_key("budget.weekly").unwrap(), "125.50");
        assert!(cfg
            .list_entries()
            .iter()
            .any(|(k, v)| *k == "budget.workdays_only" && v == "true"));

        let raw = fs::read_to_string(&path).unwrap();
        let doc: toml::Value = toml::from_str(&raw).unwrap();
        assert_eq!(doc["custom_tag"].as_str(), Some("keep-me"));

        assert_eq!(
            cfg.set_key_at_path(&path, "budget.weekly", "unset")
                .unwrap(),
            "unset"
        );
        assert_eq!(cfg.budget.weekly, None);
        let raw_after_unset = fs::read_to_string(&path).unwrap();
        let doc_after_unset: toml::Value = toml::from_str(&raw_after_unset).unwrap();
        assert!(doc_after_unset
            .get("budget")
            .and_then(|b| b.get("weekly"))
            .is_none());
    }

    #[test]
    fn malformed_config_save_fails_without_clobbering_and_validated_sanitizes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bad_path = dir.path().join("bad_config.toml");
        let malformed = "theme = [\n# broken toml\n";
        fs::write(&bad_path, malformed).unwrap();

        let mut cfg = Config::default();
        assert!(cfg.set_key_at_path(&bad_path, "theme", "light").is_err());
        assert_eq!(fs::read_to_string(&bad_path).unwrap(), malformed);

        let mut dirty_cfg = Config {
            default_format: "  JSON ".to_string(),
            budget: BudgetConfig {
                daily: Some(-10.0),
                weekly: Some(f64::NAN),
                monthly: Some(0.0),
                workdays_only: true,
            },
            ..Config::default()
        }
        .validated();
        assert_eq!(dirty_cfg.default_format, "json");
        assert_eq!(dirty_cfg.budget.daily, None);
        assert_eq!(dirty_cfg.budget.weekly, None);
        assert_eq!(dirty_cfg.budget.monthly, None);
        assert!(dirty_cfg.budget.workdays_only);

        let valid_path = dir.path().join("valid.toml");
        assert_eq!(
            dirty_cfg
                .set_key_at_path(&valid_path, "default_format", "TABLE")
                .unwrap(),
            "table"
        );
    }

    #[test]
    fn currency_config_roundtrips_validates_and_unsets_fx_rate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        let mut cfg = Config::default();
        assert_eq!(cfg.display_currency, "USD");
        assert_eq!(cfg.fx_rate, None);

        assert_eq!(
            cfg.set_key_at_path(&path, "display_currency", "eur")
                .unwrap(),
            "EUR"
        );
        assert_eq!(
            cfg.set_key_at_path(&path, "fx_rate", "0.925").unwrap(),
            "0.925"
        );
        assert_eq!(cfg.get_key("display_currency").unwrap(), "EUR");
        assert_eq!(cfg.get_key("fx_rate").unwrap(), "0.925");

        let raw = fs::read_to_string(&path).unwrap();
        let reparsed: Config = toml::from_str(&raw).unwrap();
        assert_eq!(reparsed.display_currency, "EUR");
        assert_eq!(reparsed.fx_rate, Some(0.925));

        assert!(cfg
            .set_key_at_path(&path, "display_currency", "INVALID")
            .is_err());
        assert!(cfg.set_key_at_path(&path, "fx_rate", "-1").is_err());
        assert_eq!(
            cfg.set_key_at_path(&path, "fx_rate", "unset").unwrap(),
            "unset"
        );
        assert_eq!(cfg.fx_rate, None);

        let sanitized = Config {
            display_currency: "not_iso".to_string(),
            fx_rate: Some(0.0),
            ..Config::default()
        }
        .validated();
        assert_eq!(sanitized.display_currency, "USD");
        assert_eq!(sanitized.fx_rate, None);
    }

    #[test]
    fn check_updates_defaults_true_and_roundtrips_config_get_set() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        let partial: Config = toml::from_str("offline = false\n").expect("partial toml");
        assert!(partial.check_updates);

        let mut cfg = Config::default();
        assert!(cfg.check_updates);
        assert_eq!(cfg.get_key("check_updates").unwrap(), "true");

        assert_eq!(
            cfg.set_key_at_path(&path, "check_updates", "false")
                .unwrap(),
            "false"
        );
        assert!(!cfg.check_updates);
        assert_eq!(cfg.get_key("check_updates").unwrap(), "false");

        let reparsed: Config = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(!reparsed.check_updates);
        assert_eq!(
            cfg.set_key_at_path(&path, "check_updates", "true").unwrap(),
            "true"
        );
        assert!(cfg.check_updates);
    }
}
