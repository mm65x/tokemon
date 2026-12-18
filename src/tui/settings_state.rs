use std::time::Instant;

use crate::config::Config;

// ── Settings state ────────────────────────────────────────────────────────

/// Which field is being displayed/edited in the settings view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingField {
    TickInterval,
    Timezone,
    Theme,
    DisplayCurrency,
    FxRate,
    DefaultCommand,
    DefaultFormat,
    Breakdown,
    NoCost,
    Offline,
    CheckUpdates,
    Refresh,
    Reparse,
    SortOrder,
    ShowSparklines,
    SparklineMetric,
    TodayBucketMins,
    WeekBucketHours,
    MonthBucketDays,
    BudgetDaily,
    BudgetWeekly,
    BudgetMonthly,
    BudgetWorkdaysOnly,
    Providers,
    ColDate,
    ColModel,
    ColApiProvider,
    ColClient,
    ColInput,
    ColOutput,
    ColCacheWrite,
    ColCacheRead,
    ColCacheHit,
    ColThinking,
    ColRequests,
    ColTotalTokens,
    ColCost,
}

impl SettingField {
    /// Total number of settings fields.
    pub const COUNT: usize = 37;

    /// All fields in display order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::TickInterval,
        Self::DefaultCommand,
        Self::DefaultFormat,
        Self::Breakdown,
        Self::NoCost,
        Self::Offline,
        Self::CheckUpdates,
        Self::Refresh,
        Self::Reparse,
        Self::SortOrder,
        Self::Timezone,
        Self::Theme,
        Self::DisplayCurrency,
        Self::FxRate,
        Self::ShowSparklines,
        Self::SparklineMetric,
        Self::TodayBucketMins,
        Self::WeekBucketHours,
        Self::MonthBucketDays,
        Self::BudgetDaily,
        Self::BudgetWeekly,
        Self::BudgetMonthly,
        Self::BudgetWorkdaysOnly,
        Self::Providers,
        Self::ColDate,
        Self::ColModel,
        Self::ColApiProvider,
        Self::ColClient,
        Self::ColInput,
        Self::ColOutput,
        Self::ColCacheWrite,
        Self::ColCacheRead,
        Self::ColCacheHit,
        Self::ColThinking,
        Self::ColRequests,
        Self::ColTotalTokens,
        Self::ColCost,
    ];

    /// Display label for this field.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::TickInterval => "Tick Interval (s) *",
            Self::Timezone => "Timezone",
            Self::Theme => "Theme",
            Self::DisplayCurrency => "Display Currency",
            Self::FxRate => "Custom FX Rate",
            Self::DefaultCommand => "Default Command",
            Self::DefaultFormat => "Default Format",
            Self::Breakdown => "Model Breakdown",
            Self::NoCost => "Disable Costs",
            Self::Offline => "Offline Pricing",
            Self::CheckUpdates => "Check for Updates",
            Self::Refresh => "Always Refresh",
            Self::Reparse => "Always Reparse",
            Self::SortOrder => "Sort Order",
            Self::ShowSparklines => "Show Sparklines",
            Self::SparklineMetric => "Sparkline Metric",
            Self::TodayBucketMins => "Today Bar (mins)",
            Self::WeekBucketHours => "Week Bar (hours)",
            Self::MonthBucketDays => "Month Bar (days)",
            Self::BudgetDaily => "Daily Budget (USD)",
            Self::BudgetWeekly => "Weekly Budget (USD)",
            Self::BudgetMonthly => "Monthly Budget (USD)",
            Self::BudgetWorkdaysOnly => "Workdays-Only Pacing",
            Self::Providers => "Providers (comma-separated)",
            Self::ColDate => "Date",
            Self::ColModel => "Model",
            Self::ColApiProvider => "API Provider",
            Self::ColClient => "Client",
            Self::ColInput => "Input Tokens",
            Self::ColOutput => "Output Tokens",
            Self::ColCacheWrite => "Cache Write",
            Self::ColCacheRead => "Cache Read",
            Self::ColCacheHit => "Cache Hit %",
            Self::ColThinking => "Thinking",
            Self::ColRequests => "Requests",
            Self::ColTotalTokens => "Total Tokens",
            Self::ColCost => "Cost",
        }
    }

    /// Short single-line help text pinned in the settings footer when this field is selected.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::TickInterval => "Live refresh interval in seconds (0 disables auto-reload)",
            Self::Timezone => "Display timezone: utc, local, or IANA name (e.g. America/New_York)",
            Self::Theme => "Color preset: Dark, Light, or Colorblind",
            Self::DisplayCurrency => "Currency code for rendered spend values",
            Self::FxRate => "Manual USD multiplier (blank = automatic daily rate)",
            Self::DefaultCommand => "Default view mode when launching tokemon without subcommand",
            Self::DefaultFormat => "Default structured output format for CLI reports",
            Self::Breakdown => "Show per-model breakdown rows by default",
            Self::NoCost => "Hide monetary costs across tables and cards",
            Self::Offline => "Use bundled pricing only without fetching updates",
            Self::CheckUpdates => "Check GitHub releases periodically in background",
            Self::Refresh => "Force full cache refresh on startup",
            Self::Reparse => "Force re-parsing source logs even if cached",
            Self::SortOrder => "Default row ordering in the main table",
            Self::ShowSparklines => "Render mini trend sparklines inside summary cards",
            Self::SparklineMetric => "Metric plotted inside summary-card sparklines",
            Self::TodayBucketMins => "Bucket width in minutes for Today's sparkline",
            Self::WeekBucketHours => "Bucket width in hours for This Week's sparkline",
            Self::MonthBucketDays => "Bucket width in days for This Month's sparkline",
            Self::BudgetDaily => "Daily spend alert target in USD (blank disables)",
            Self::BudgetWeekly => "Weekly spend alert target in USD (blank disables)",
            Self::BudgetMonthly => "Monthly spend alert target in USD (blank disables)",
            Self::BudgetWorkdaysOnly => "Project weekly/monthly budgets across weekdays only",
            Self::Providers => "Comma-separated client allowlist (blank = all detected)",
            Self::ColDate => "Show Date column in session/date tables",
            Self::ColModel => "Show Model identifier column",
            Self::ColApiProvider => "Show upstream API column",
            Self::ColClient => "Show local Client column",
            Self::ColInput => "Show uncached input token column",
            Self::ColOutput => "Show output token column",
            Self::ColCacheWrite => "Show cache write token column",
            Self::ColCacheRead => "Show cache read token column",
            Self::ColCacheHit => "Show cache hit ratio column",
            Self::ColThinking => "Show reasoning/thinking token column",
            Self::ColRequests => "Show request count column",
            Self::ColTotalTokens => "Show total token count column",
            Self::ColCost => "Show cost / $/req column",
        }
    }

    /// Section header for visual grouping (returns Some for the first item in each section).
    #[must_use]
    pub fn section_header(self) -> Option<&'static str> {
        match self {
            Self::TickInterval => Some("General"),
            Self::DefaultCommand => Some("Defaults"),
            Self::ShowSparklines => Some("Sparklines"),
            Self::BudgetDaily => Some("Budget Limits"),
            Self::Providers => Some("Sources"),
            Self::ColDate => Some("Columns"),
            _ => None,
        }
    }

    /// Whether this field is a boolean toggle.
    #[must_use]
    pub fn is_bool(self) -> bool {
        matches!(
            self,
            Self::Breakdown
                | Self::NoCost
                | Self::Offline
                | Self::CheckUpdates
                | Self::Refresh
                | Self::Reparse
                | Self::ShowSparklines
                | Self::BudgetWorkdaysOnly
                | Self::ColDate
                | Self::ColModel
                | Self::ColApiProvider
                | Self::ColClient
                | Self::ColInput
                | Self::ColOutput
                | Self::ColCacheWrite
                | Self::ColCacheRead
                | Self::ColCacheHit
                | Self::ColThinking
                | Self::ColRequests
                | Self::ColTotalTokens
                | Self::ColCost
        )
    }

    /// Whether this field is an enum that cycles through values.
    #[must_use]
    pub fn is_enum(self) -> bool {
        matches!(
            self,
            Self::Theme
                | Self::DisplayCurrency
                | Self::DefaultCommand
                | Self::DefaultFormat
                | Self::SortOrder
                | Self::SparklineMetric
        )
    }

    /// Whether this field accepts free-form text input.
    #[must_use]
    pub fn is_text(self) -> bool {
        matches!(self, Self::Providers | Self::Timezone)
    }

    /// Get the current value as a display string from a config.
    #[must_use]
    pub fn display_value(self, config: &Config) -> String {
        match self {
            Self::TickInterval => {
                let v = config.tick_interval;
                if v == 0 {
                    "2 (default)".to_string()
                } else {
                    v.to_string()
                }
            }
            Self::Timezone => config.timezone.to_string(),
            Self::Theme => config.theme.label().to_string(),
            Self::DisplayCurrency => config.display_currency.clone(),
            Self::FxRate => match config.fx_rate {
                Some(v) => format_fx_rate(v),
                None => "auto".to_string(),
            },
            Self::DefaultCommand => config.default_command.to_string(),
            Self::DefaultFormat => config.default_format.clone(),
            Self::Breakdown => bool_display(config.breakdown),
            Self::NoCost => bool_display(config.no_cost),
            Self::Offline => bool_display(config.offline),
            Self::CheckUpdates => bool_display(config.check_updates),
            Self::Refresh => bool_display(config.refresh),
            Self::Reparse => bool_display(config.reparse),
            Self::SortOrder => config.sort_order.to_string(),
            Self::ShowSparklines => if config.show_sparklines { "Yes" } else { "No" }.to_string(),
            Self::SparklineMetric => config.sparkline_metric.to_string(),
            Self::TodayBucketMins => config.today_bucket_mins.to_string(),
            Self::WeekBucketHours => config.week_bucket_hours.to_string(),
            Self::MonthBucketDays => config.month_bucket_days.to_string(),
            Self::BudgetDaily => config
                .budget
                .daily
                .map_or("--".to_string(), |v| format!("{v:.2}")),
            Self::BudgetWeekly => config
                .budget
                .weekly
                .map_or("--".to_string(), |v| format!("{v:.2}")),
            Self::BudgetMonthly => config
                .budget
                .monthly
                .map_or("--".to_string(), |v| format!("{v:.2}")),
            Self::BudgetWorkdaysOnly => bool_display(config.budget.workdays_only),
            Self::Providers => {
                if config.providers.is_empty() {
                    "(all)".to_string()
                } else {
                    config.providers.join(", ")
                }
            }
            Self::ColDate => bool_display(config.columns.date),
            Self::ColModel => bool_display(config.columns.model),
            Self::ColApiProvider => bool_display(config.columns.api_provider),
            Self::ColClient => bool_display(config.columns.client),
            Self::ColInput => bool_display(config.columns.input),
            Self::ColOutput => bool_display(config.columns.output),
            Self::ColCacheWrite => bool_display(config.columns.cache_write),
            Self::ColCacheRead => bool_display(config.columns.cache_read),
            Self::ColCacheHit => bool_display(config.columns.cache_hit),
            Self::ColThinking => bool_display(config.columns.thinking),
            Self::ColRequests => bool_display(config.columns.requests),
            Self::ColTotalTokens => bool_display(config.columns.total_tokens),
            Self::ColCost => bool_display(config.columns.cost),
        }
    }

    /// Toggle a boolean field on the given config. No-op for non-bool fields.
    pub fn toggle_bool(self, config: &mut Config) {
        match self {
            Self::Breakdown => config.breakdown = !config.breakdown,
            Self::NoCost => config.no_cost = !config.no_cost,
            Self::Offline => config.offline = !config.offline,
            Self::CheckUpdates => config.check_updates = !config.check_updates,
            Self::Refresh => config.refresh = !config.refresh,
            Self::Reparse => config.reparse = !config.reparse,
            Self::ShowSparklines => config.show_sparklines = !config.show_sparklines,
            Self::BudgetWorkdaysOnly => {
                config.budget.workdays_only = !config.budget.workdays_only;
            }
            Self::ColDate => config.columns.date = !config.columns.date,
            Self::ColModel => config.columns.model = !config.columns.model,
            Self::ColApiProvider => config.columns.api_provider = !config.columns.api_provider,
            Self::ColClient => config.columns.client = !config.columns.client,
            Self::ColInput => config.columns.input = !config.columns.input,
            Self::ColOutput => config.columns.output = !config.columns.output,
            Self::ColCacheWrite => config.columns.cache_write = !config.columns.cache_write,
            Self::ColCacheRead => config.columns.cache_read = !config.columns.cache_read,
            Self::ColCacheHit => config.columns.cache_hit = !config.columns.cache_hit,
            Self::ColThinking => config.columns.thinking = !config.columns.thinking,
            Self::ColRequests => config.columns.requests = !config.columns.requests,
            Self::ColTotalTokens => config.columns.total_tokens = !config.columns.total_tokens,
            Self::ColCost => config.columns.cost = !config.columns.cost,
            _ => {}
        }
    }

    /// Cycle an enum field to its next value. No-op for non-enum fields.
    pub fn cycle_enum(self, config: &mut Config) {
        match self {
            Self::Theme => {
                config.theme = config.theme.cycle();
            }
            Self::DisplayCurrency => {
                config.display_currency =
                    crate::currency::next_builtin_code(&config.display_currency).to_string();
                // Switching currencies resets any previous manual FX override back to auto.
                config.fx_rate = None;
            }
            Self::DefaultCommand => {
                config.default_command = config.default_command.next();
            }
            Self::DefaultFormat => {
                config.default_format = if config.default_format == "json" {
                    "table".to_string()
                } else {
                    "json".to_string()
                };
            }
            Self::SortOrder => {
                config.sort_order = config.sort_order.next();
            }
            Self::SparklineMetric => {
                config.sparkline_metric = config.sparkline_metric.next();
            }
            _ => {}
        }
    }

    /// Cycle an enum field to its previous value. No-op for non-enum fields.
    pub fn cycle_enum_prev(self, config: &mut Config) {
        match self {
            Self::Theme => {
                config.theme = config.theme.prev();
            }
            Self::DisplayCurrency => {
                config.display_currency =
                    crate::currency::prev_builtin_code(&config.display_currency).to_string();
                config.fx_rate = None;
            }
            Self::DefaultCommand => {
                config.default_command = config.default_command.prev();
            }
            Self::DefaultFormat | Self::SortOrder | Self::SparklineMetric => {
                // Two-variant enums cycle symmetrically.
                self.cycle_enum(config);
            }
            _ => {}
        }
    }

    /// Apply a string value from the edit buffer to the config.
    /// Returns an error when the value is outside the accepted range.
    pub fn apply_value(self, config: &mut Config, value: &str) -> Result<(), &'static str> {
        match self {
            Self::TickInterval => {
                let v = value
                    .parse::<u64>()
                    .map_err(|_| "Enter a whole number from 0 to 300")?;
                if v > 300 {
                    return Err("Tick interval must be between 0 and 300 seconds");
                }
                config.tick_interval = v;
                Ok(())
            }
            Self::TodayBucketMins => {
                let v = value
                    .parse::<u64>()
                    .map_err(|_| "Enter a whole number from 1 to 60")?;
                if !(1..=60).contains(&v) {
                    return Err("Today bucket must be between 1 and 60 minutes");
                }
                config.today_bucket_mins = v;
                Ok(())
            }
            Self::WeekBucketHours => {
                let v = value
                    .parse::<u64>()
                    .map_err(|_| "Enter a whole number from 1 to 24")?;
                if !(1..=24).contains(&v) {
                    return Err("Week bucket must be between 1 and 24 hours");
                }
                config.week_bucket_hours = v;
                Ok(())
            }
            Self::MonthBucketDays => {
                let v = value
                    .parse::<u64>()
                    .map_err(|_| "Enter a whole number from 1 to 7")?;
                if !(1..=7).contains(&v) {
                    return Err("Month bucket must be between 1 and 7 days");
                }
                config.month_bucket_days = v;
                Ok(())
            }
            Self::BudgetDaily => apply_budget_value(&mut config.budget.daily, value),
            Self::BudgetWeekly => apply_budget_value(&mut config.budget.weekly, value),
            Self::BudgetMonthly => apply_budget_value(&mut config.budget.monthly, value),
            Self::FxRate => apply_fx_rate_value(&mut config.fx_rate, value),
            Self::Providers => {
                config.providers = value
                    .split(',')
                    .map(str::trim)
                    .filter(|provider| !provider.is_empty())
                    .map(str::to_string)
                    .collect();
                Ok(())
            }
            Self::Timezone => match value.trim().parse::<crate::config::TimezoneMode>() {
                Ok(tz) => {
                    config.timezone = tz;
                    Ok(())
                }
                Err(_) => Err("Enter utc, local, or a valid IANA timezone (e.g. America/New_York)"),
            },
            _ => Err("This setting is not text-editable"),
        }
    }

    /// Get the raw edit value (for pre-populating the edit buffer).
    #[must_use]
    pub fn edit_value(self, config: &Config) -> String {
        match self {
            Self::TickInterval => config.tick_interval.to_string(),
            Self::TodayBucketMins => config.today_bucket_mins.to_string(),
            Self::WeekBucketHours => config.week_bucket_hours.to_string(),
            Self::MonthBucketDays => config.month_bucket_days.to_string(),
            Self::BudgetDaily => config
                .budget
                .daily
                .map_or(String::new(), |v| format!("{v:.2}")),
            Self::BudgetWeekly => config
                .budget
                .weekly
                .map_or(String::new(), |v| format!("{v:.2}")),
            Self::BudgetMonthly => config
                .budget
                .monthly
                .map_or(String::new(), |v| format!("{v:.2}")),
            Self::FxRate => match config.fx_rate {
                Some(v) => format_fx_rate(v),
                None => String::new(),
            },
            Self::Providers => config.providers.join(", "),
            Self::Timezone => config.timezone.to_string(),
            _ => String::new(),
        }
    }
}

pub(crate) fn bool_display(v: bool) -> String {
    if v { "Yes" } else { "No" }.to_string()
}

fn apply_budget_value(target: &mut Option<f64>, value: &str) -> Result<(), &'static str> {
    if value.is_empty() {
        *target = None;
        return Ok(());
    }
    let v = value
        .parse::<f64>()
        .map_err(|_| "Enter a positive number or leave blank")?;
    if v > 0.0 && v.is_finite() {
        *target = Some(v);
        Ok(())
    } else {
        Err("Budget must be a positive finite number")
    }
}

fn apply_fx_rate_value(target: &mut Option<f64>, value: &str) -> Result<(), &'static str> {
    if value.trim().is_empty() {
        *target = None;
        return Ok(());
    }
    let v = value
        .trim()
        .parse::<f64>()
        .map_err(|_| "Enter a positive number or leave blank for auto")?;
    if v > 0.0 && v.is_finite() {
        *target = Some(v);
        Ok(())
    } else {
        Err("FX rate must be a positive finite number")
    }
}

#[must_use]
fn format_fx_rate(rate: f64) -> String {
    let raw = format!("{rate:.6}");
    let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Interactive footer button targets inside the settings overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsFooterButton {
    ConfirmSave,
    CancelSave,
    ConfirmDiscard,
    CancelDiscard,
    ReviewSave,
    Discard,
    EditApply,
    EditCancel,
    EditToggle,
    Close,
}

/// Interactive settings editor state.
pub(crate) struct SettingsState {
    /// Working copy of config — edits happen here.
    pub draft: Config,
    /// Whether the draft differs from the saved config.
    pub unsaved: bool,
    /// Currently selected field index.
    pub selected: usize,
    /// Independent vertical scroll offset (lines) for the settings body.
    pub scroll_offset: usize,
    /// Field currently under the mouse pointer, if any.
    pub hovered_field: Option<usize>,
    /// Footer button currently under the mouse pointer, if any.
    pub hovered_footer: Option<SettingsFooterButton>,
    /// Whether the top-right `[×]` close button is hovered.
    pub hovered_close: bool,
    /// Whether we're currently editing a text/numeric field.
    pub editing: bool,
    /// Whether the user is reviewing a save before it is written.
    pub confirming_save: bool,
    /// Whether the user is confirming discarding unsaved edits.
    pub confirming_discard: bool,
    /// Text buffer for the field being edited.
    pub edit_buffer: String,
    /// Brief confirmation message (e.g. "Saved!"), with the instant it was set.
    pub flash_message: Option<(String, Instant)>,
}

impl SettingsState {
    pub(crate) fn new(config: &Config) -> Self {
        Self {
            draft: config.clone(),
            unsaved: false,
            selected: 0,
            scroll_offset: 0,
            hovered_field: None,
            hovered_footer: None,
            hovered_close: false,
            editing: false,
            confirming_save: false,
            confirming_discard: false,
            edit_buffer: String::new(),
            flash_message: None,
        }
    }

    /// Select a field by enum variant and ensure it is scrolled into view on next render.
    pub fn select_field(&mut self, target: SettingField, content_height: usize) {
        if let Some(idx) = SettingField::ALL.iter().position(|&f| f == target) {
            self.selected = idx;
            self.ensure_selected_visible(content_height);
        }
    }

    /// Adjust `scroll_offset` minimally so `selected` stays inside a viewport of `content_height` lines.
    pub fn ensure_selected_visible(&mut self, content_height: usize) {
        if content_height == 0 {
            return;
        }
        let line_indices = field_line_indices();
        let Some(&selected_line) = line_indices.get(self.selected) else {
            return;
        };
        if selected_line < self.scroll_offset {
            self.scroll_offset = selected_line;
        } else if selected_line >= self.scroll_offset.saturating_add(content_height) {
            self.scroll_offset = selected_line
                .saturating_add(1)
                .saturating_sub(content_height);
        }
    }

    /// Maximum valid scroll offset for the settings body given `content_height`.
    #[allow(clippy::unused_self)]
    #[must_use]
    pub fn max_scroll_offset(&self, content_height: usize) -> usize {
        total_content_lines().saturating_sub(content_height)
    }

    /// Clear pointer hover state when closing or resetting the overlay.
    pub fn clear_hover(&mut self) {
        self.hovered_field = None;
        self.hovered_footer = None;
        self.hovered_close = false;
    }

    /// The currently selected field.
    #[must_use]
    pub fn current_field(&self) -> SettingField {
        SettingField::ALL[self.selected]
    }

    /// Check if flash message has expired (>2s).
    pub fn expire_flash(&mut self) {
        if let Some((_, t)) = &self.flash_message {
            if t.elapsed().as_secs_f64() >= 2.0 {
                self.flash_message = None;
            }
        }
    }
}

/// Line indices in the rendered settings content corresponding to each [`SettingField`].
#[must_use]
pub(crate) fn field_line_indices() -> Vec<usize> {
    let mut lines = 3; // source, path, blank
    let mut indices = Vec::with_capacity(SettingField::COUNT);
    for (idx, field) in SettingField::ALL.iter().enumerate() {
        if field.section_header().is_some() {
            if idx > 0 {
                lines += 1;
            }
            lines += 1;
        }
        indices.push(lines);
        lines += 1;
    }
    indices
}

/// Total number of lines in the settings content paragraph.
#[must_use]
pub(crate) fn total_content_lines() -> usize {
    field_line_indices().last().map_or(3, |last| last + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metric_visibility_is_independent_from_cost_calculation() {
        let mut config = Config::default();

        SettingField::ColCost.toggle_bool(&mut config);
        assert!(!config.columns.cost);
        assert!(!config.no_cost);

        SettingField::NoCost.toggle_bool(&mut config);
        assert!(config.no_cost);
        assert!(!config.columns.cost);
    }

    #[test]
    fn metric_fields_toggle_their_persisted_columns() {
        let mut config = Config::default();

        SettingField::ColRequests.toggle_bool(&mut config);
        SettingField::ColTotalTokens.toggle_bool(&mut config);
        SettingField::ColCost.toggle_bool(&mut config);

        assert!(!config.columns.requests);
        assert!(!config.columns.total_tokens);
        assert!(!config.columns.cost);
    }

    #[test]
    fn invalid_numeric_values_are_rejected_without_clamping() {
        let mut config = Config::default();
        assert!(SettingField::TickInterval
            .apply_value(&mut config, "301")
            .is_err());
        assert_eq!(config.tick_interval, 0);
        assert!(SettingField::TodayBucketMins
            .apply_value(&mut config, "0")
            .is_err());
        assert_eq!(config.today_bucket_mins, 10);
        assert!(SettingField::BudgetDaily
            .apply_value(&mut config, "-1")
            .is_err());
        assert!(config.budget.daily.is_none());
    }

    #[test]
    fn providers_are_editable_as_a_comma_separated_list() {
        let mut config = Config::default();
        SettingField::Providers
            .apply_value(&mut config, "alpha, beta")
            .expect("provider list should apply");
        assert_eq!(config.providers, ["alpha", "beta"]);
    }

    #[test]
    fn theme_field_cycles_all_presets() {
        let mut config = Config::default();
        assert!(SettingField::Theme.is_enum());
        assert_eq!(SettingField::Theme.display_value(&config), "Dark");

        SettingField::Theme.cycle_enum(&mut config);
        assert_eq!(SettingField::Theme.display_value(&config), "Light");

        SettingField::Theme.cycle_enum(&mut config);
        assert_eq!(SettingField::Theme.display_value(&config), "Colorblind");

        SettingField::Theme.cycle_enum(&mut config);
        assert_eq!(SettingField::Theme.display_value(&config), "Dark");
    }

    #[test]
    fn timezone_field_is_text_editable_with_iana_validation() {
        let mut config = Config::default();
        assert!(!SettingField::Timezone.is_enum());
        assert!(SettingField::Timezone.is_text());
        assert_eq!(SettingField::Timezone.edit_value(&config), "utc");

        SettingField::Timezone
            .apply_value(&mut config, "America/New_York")
            .expect("valid IANA timezone");
        assert_eq!(
            SettingField::Timezone.edit_value(&config),
            "America/New_York"
        );
        assert_eq!(
            config.timezone,
            crate::config::TimezoneMode::Iana(chrono_tz::America::New_York)
        );

        assert!(SettingField::Timezone
            .apply_value(&mut config, "Mars/Olympus_Mons")
            .is_err());
        SettingField::Timezone
            .apply_value(&mut config, "local")
            .expect("local tz");
        assert_eq!(config.timezone, crate::config::TimezoneMode::Local);
        SettingField::Timezone
            .apply_value(&mut config, "utc")
            .expect("utc tz");
        assert_eq!(config.timezone, crate::config::TimezoneMode::Utc);
    }

    #[test]
    fn currency_and_fx_rate_settings_round_trip_and_validate() {
        let mut config = Config {
            display_currency: "USD".to_string(),
            fx_rate: Some(1.25),
            ..Config::default()
        };
        assert!(SettingField::DisplayCurrency.is_enum());
        assert!(!SettingField::DisplayCurrency.is_text());
        assert_eq!(SettingField::DisplayCurrency.display_value(&config), "USD");
        assert_eq!(SettingField::FxRate.display_value(&config), "1.25");
        assert_eq!(SettingField::FxRate.edit_value(&config), "1.25");

        // Cycling currency advances to EUR and clears any stale manual FX override.
        SettingField::DisplayCurrency.cycle_enum(&mut config);
        assert_eq!(config.display_currency, "EUR");
        assert_eq!(config.fx_rate, None);
        assert_eq!(SettingField::FxRate.display_value(&config), "auto");
        assert_eq!(SettingField::FxRate.edit_value(&config), "");

        // Valid custom FX rate applies cleanly; invalid inputs are rejected.
        SettingField::FxRate
            .apply_value(&mut config, "0.915")
            .expect("valid fx rate");
        assert_eq!(config.fx_rate, Some(0.915));
        assert_eq!(SettingField::FxRate.display_value(&config), "0.915");
        for bad in ["0", "-2.5", "NaN", "inf", "abc"] {
            assert!(
                SettingField::FxRate.apply_value(&mut config, bad).is_err(),
                "expected error for {bad}"
            );
        }

        // Blank input reverts to automatic rate resolution.
        SettingField::FxRate
            .apply_value(&mut config, "   ")
            .expect("clear fx rate");
        assert_eq!(config.fx_rate, None);
        assert_eq!(SettingField::FxRate.display_value(&config), "auto");
    }

    #[test]
    fn check_updates_bool_toggles_cleanly() {
        let mut config = Config::default();
        assert!(SettingField::CheckUpdates.is_bool());
        assert_eq!(SettingField::CheckUpdates.display_value(&config), "Yes");
        SettingField::CheckUpdates.toggle_bool(&mut config);
        assert!(!config.check_updates);
        assert_eq!(SettingField::CheckUpdates.display_value(&config), "No");
    }
}
