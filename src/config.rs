use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::paths;

const CONFIG_FILENAME: &str = "config.toml";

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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimezoneMode {
    #[default]
    Utc,
    Local,
}

impl TimezoneMode {
    /// Cycle to the next value (used by the TUI settings editor).
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Utc => Self::Local,
            Self::Local => Self::Utc,
        }
    }
}

impl std::fmt::Display for TimezoneMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Utc => f.write_str("utc"),
            Self::Local => f.write_str("local"),
        }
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
}

impl std::fmt::Display for BreakdownMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Clients => f.write_str("clients"),
            Self::ApiProviders => f.write_str("api_providers"),
        }
    }
}

impl std::str::FromStr for BreakdownMode {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "clients" => Ok(Self::Clients),
            "api_providers" | "apis" | "api-providers" => Ok(Self::ApiProviders),
            _ => Err("expected clients or api_providers"),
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

/// Persisted TUI Bento dashboard layout & tile preferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BentoConfig {
    pub enabled: bool,
    pub inline_profile: InlineProfileMode,
    pub breakdown: BreakdownMode,
    pub velocity: VelocityMode,
    pub bottom_right: BottomRightMode,
}

impl Default for BentoConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            inline_profile: InlineProfileMode::Auto,
            breakdown: BreakdownMode::Clients,
            velocity: VelocityMode::Today,
            bottom_right: BottomRightMode::Sessions,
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
}

/// Budget limits for the pacemaker system (all in USD)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct BudgetConfig {
    /// Daily spending limit
    pub daily: Option<f64>,
    /// Weekly spending limit
    pub weekly: Option<f64>,
    /// Monthly spending limit
    pub monthly: Option<f64>,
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

        if !matches!(self.default_format.as_str(), "table" | "json") {
            eprintln!(
                "[tokemon] Warning: invalid default_format '{}'; using '{}'",
                self.default_format, defaults.default_format
            );
            self.default_format = defaults.default_format;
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
                .unwrap_or_else(|_| toml::Value::Table(toml::map::Map::new())),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                toml::Value::Table(toml::map::Map::new())
            }
            Err(error) => return Err(error.into()),
        };
        let updated = toml::Value::try_from(self)?;
        merge_toml_tables(&mut document, updated);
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
    pub fn save_bento(bento: BentoConfig) -> anyhow::Result<()> {
        save_bento_to_path(&Self::config_path(), bento)
    }

    pub fn config_path() -> PathBuf {
        paths::config_dir().join(CONFIG_FILENAME)
    }
}

fn load_or_default_toml_doc(path: &Path) -> anyhow::Result<toml::Value> {
    let mut document = match fs::read_to_string(path) {
        Ok(existing) => toml::from_str::<toml::Value>(&existing)
            .unwrap_or_else(|_| toml::Value::Table(toml::map::Map::new())),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            toml::Value::try_from(Config::default())?
        }
        Err(error) => return Err(error.into()),
    };
    if !document.is_table() {
        document = toml::Value::Table(toml::map::Map::new());
    }
    Ok(document)
}

fn save_theme_to_path(path: &Path, theme: TuiTheme) -> anyhow::Result<()> {
    let mut document = load_or_default_toml_doc(path)?;
    if let Some(table) = document.as_table_mut() {
        table.insert("theme".to_string(), toml::Value::String(theme.to_string()));
    }
    write_toml_atomic(path, &document)
}

fn save_bento_to_path(path: &Path, bento: BentoConfig) -> anyhow::Result<()> {
    let mut document = load_or_default_toml_doc(path)?;
    let bento_value = toml::Value::try_from(bento)?;
    if let Some(table) = document.as_table_mut() {
        table.insert("bento".to_string(), bento_value);
    }
    write_toml_atomic(path, &document)
}

fn write_toml_atomic(path: &Path, document: &toml::Value) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        paths::ensure_private_dir(parent)?;
    }
    let content = toml::to_string_pretty(document)?;
    let header = "# Tokemon configuration\n\
                  # Location: ~/.config/tokemon/config.toml\n\
                  #\n\
                  # Changes here affect default behavior.\n\
                  # CLI flags always override config values.\n\n";
    let temporary_path = path.with_extension(format!("toml.{}.tmp", std::process::id()));
    fs::write(&temporary_path, format!("{header}{content}"))?;
    let _ = paths::set_private_file_permissions(&temporary_path);
    match fs::rename(&temporary_path, path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            fs::remove_file(path)?;
            fs::rename(&temporary_path, path)?;
        }
        Err(error) => {
            let _ = fs::remove_file(&temporary_path);
            return Err(error.into());
        }
    }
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
        };
        save_bento_to_path(&path, bento).expect("save bento");

        let raw = fs::read_to_string(&path).expect("read saved config");
        let doc: toml::Value = toml::from_str(&raw).expect("valid toml");
        assert_eq!(doc["custom_tag"].as_integer(), Some(42));
        let decoded: Config = toml::from_str(&raw).expect("decode config");
        assert_eq!(decoded.providers, vec!["claude-code"]);
        assert_eq!(decoded.theme, TuiTheme::Dark);
        assert_eq!(decoded.bento, bento);
    }
}
