use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration as StdDuration, Instant};

use crate::timestamp;
use chrono::{Datelike, Duration, NaiveDate, Utc};
use crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use ratatui::layout::Rect;
use rayon::prelude::*;

use crate::config::Config;
use crate::render::{self, format_tokens_short};
use crate::source::SourceSet;
use crate::types::{GroupBy, ModelUsage, PeriodSummary, Record, SessionSummary};
use crate::{cache, cost, dedup, pacemaker, rollup};

use super::diff::{self, RowKey};
use super::event::Event;
use super::views::dashboard::{self, MouseAction};
use super::views::date_range::{self, CustomDateRange, DatePreset, DateRangeState};
use super::views::provider_filter::{self, ProviderFilterState, ProviderOption};
use super::views::settings::{self, MouseAction as SettingsMouseAction};
use super::widgets::heatmap::{self, HeatmapDay};
use super::widgets::spike_chart::{self, SpikeSeries};

/// Duration (in seconds) for the per-cell highlight fade animation.
const HIGHLIGHT_DURATION_SECS: f64 = 1.5;

/// Duration (in seconds) for warnings to remain visible in the status bar.
const WARNING_DISPLAY_SECS: f64 = 5.0;

/// Number of rows moved by one mouse-wheel event.
const MOUSE_SCROLL_ROWS: u16 = 3;

/// Maximum time the interactive UI waits for a cache write lock.
///
/// The background watcher keeps the normal cache timeout. The TUI must stay
/// responsive when another process temporarily owns the database writer lock.
const TUI_CACHE_BUSY_TIMEOUT: StdDuration = StdDuration::from_millis(100);

// ── View scope ────────────────────────────────────────────────────────────

/// Optional fullscreen visualization replacing the normal dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullscreenView {
    None,
    Heatmap,
    SpikeChart,
}

/// Which time window the detail table shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Today,
    Week,
    Month,
    AllTime,
}

impl Scope {
    pub const ALL: [Self; 4] = [Self::Today, Self::Week, Self::Month, Self::AllTime];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Week => "This Week",
            Self::Month => "This Month",
            Self::AllTime => "All Time",
        }
    }

    /// Return the start date for this scope in `tz`.
    #[must_use]
    pub fn since_in(self, tz: crate::config::TimezoneMode) -> NaiveDate {
        match self {
            Self::Today => timestamp::today_in(tz),
            Self::Week => timestamp::start_of_week_in(tz),
            Self::Month => timestamp::start_of_month_in(tz),
            Self::AllTime => NaiveDate::from_ymd_opt(2000, 1, 1).unwrap(),
        }
    }

    #[must_use]
    pub(crate) const fn card_index(self) -> usize {
        match self {
            Self::Today => 0,
            Self::Week => 1,
            Self::Month => 2,
            Self::AllTime => 3,
        }
    }

    #[must_use]
    const fn from_card_toggle_key(key: char) -> Option<Self> {
        match key {
            'T' => Some(Self::Today),
            'W' => Some(Self::Week),
            'M' => Some(Self::Month),
            'A' => Some(Self::AllTime),
            _ => None,
        }
    }
}

// ── Summary card data ─────────────────────────────────────────────────────

/// Session-only visibility state for the four summary cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryCardVisibility {
    visible: [bool; 4],
}

impl Default for SummaryCardVisibility {
    fn default() -> Self {
        Self { visible: [true; 4] }
    }
}

impl SummaryCardVisibility {
    pub const fn toggle(&mut self, scope: Scope) {
        let index = scope.card_index();
        self.visible[index] = !self.visible[index];
    }

    #[must_use]
    pub const fn is_visible(self, scope: Scope) -> bool {
        self.visible[scope.card_index()]
    }

    #[must_use]
    pub fn any_visible(self) -> bool {
        self.visible.iter().any(|visible| *visible)
    }

    #[must_use]
    pub fn visible_count(self) -> usize {
        self.visible.iter().filter(|visible| **visible).count()
    }
}

/// Period-over-period comparison metrics for a summary card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardComparison {
    pub prev_cost: f64,
    pub prev_tokens: u64,
    pub cost_delta_pct: Option<f64>,
    pub cost_delta_usd: f64,
    pub tokens_delta_pct: Option<f64>,
}

impl CardComparison {
    /// Compute comparison deltas between a current period and its immediately preceding period.
    #[must_use]
    pub fn compute(
        current_cost: f64,
        current_tokens: u64,
        prev_cost: f64,
        prev_tokens: u64,
    ) -> Self {
        Self {
            prev_cost,
            prev_tokens,
            cost_delta_pct: compute_cost_delta_pct(current_cost, prev_cost),
            cost_delta_usd: current_cost - prev_cost,
            tokens_delta_pct: compute_tokens_delta_pct(current_tokens, prev_tokens),
        }
    }
}

/// Compute percentage change in cost, returning `None` when baseline is zero.
#[must_use]
pub fn compute_cost_delta_pct(current: f64, prev: f64) -> Option<f64> {
    if prev <= 1e-9 {
        None
    } else {
        Some(((current - prev) / prev) * 100.0)
    }
}

/// Compute percentage change in tokens, returning `None` when baseline is zero.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn compute_tokens_delta_pct(current: u64, prev: u64) -> Option<f64> {
    if prev == 0 {
        None
    } else {
        Some(((current as f64 - prev as f64) / prev as f64) * 100.0)
    }
}

/// Return the inclusive `(since, until)` date window of the immediately preceding period.
///
/// For partial `Week` and `Month` scopes, compares elapsed-to-date windows so Monday
/// compares against Monday of last week (1 day vs 1 day) rather than all 7 days, and
/// day N of the current month compares against days `1..=min(N, prev_month_len)` of last month.
#[must_use]
pub fn previous_period_range(scope: Scope, today: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
    match scope {
        Scope::Today => {
            let yesterday = today - Duration::days(1);
            Some((yesterday, yesterday))
        }
        Scope::Week => {
            let week_start =
                today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
            Some((week_start - Duration::days(7), today - Duration::days(7)))
        }
        Scope::Month => {
            let month_start = date_range::first_of_month(today);
            let prev_start = date_range::previous_month_start(month_start);
            let prev_end = month_start - Duration::days(1);
            let elapsed_days = (today - month_start).num_days().max(0);
            let prev_until = (prev_start + Duration::days(elapsed_days)).min(prev_end);
            Some((prev_start, prev_until))
        }
        Scope::AllTime => None,
    }
}

/// Return the prior comparison window for a [`CustomDateRange`].
///
/// Aligns [`DatePreset::ThisMonth`] with [`previous_period_range`] for [`Scope::Month`]
/// so `m` and `d -> This Month` always produce identical comparison windows.
#[must_use]
pub fn previous_custom_range(range: &CustomDateRange) -> Option<(NaiveDate, NaiveDate)> {
    if range.is_all_time() {
        return None;
    }
    if range.preset == Some(DatePreset::ThisMonth) {
        return previous_period_range(Scope::Month, range.until);
    }
    let span = range.span_days();
    Some((
        range.since - Duration::days(span),
        range.since - Duration::days(1),
    ))
}

/// Compute SQLite UTC query bounds `(sql_since, sql_until)` for a target date range in `tz`.
///
/// SQLite stores RFC 3339 UTC timestamps and filters them lexicographically by UTC date.
/// Under [`TimezoneMode::Local`], pad both bounds by ±1 day so timestamps whose local
/// calendar date lies inside `[since, until]` (UTC− evenings and UTC+ mornings) are never
/// dropped by SQLite; callers then apply exact `timestamp::date_for(r.timestamp, tz)` filtering.
#[must_use]
pub(crate) fn sqlite_date_bounds(
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
    tz: crate::config::TimezoneMode,
) -> (Option<NaiveDate>, Option<NaiveDate>) {
    match tz {
        crate::config::TimezoneMode::Utc => (since, until),
        crate::config::TimezoneMode::Local => (
            since.and_then(|d| d.pred_opt()).or(since),
            until.and_then(|d| d.succ_opt()).or(until),
        ),
    }
}

/// Canonical lookup key for matching a model row against `prev_model_costs`.
#[must_use]
pub(crate) fn model_compare_key(mu: &ModelUsage, group_by: GroupBy) -> String {
    match group_by {
        GroupBy::Model => mu.model.clone(),
        GroupBy::ModelClient => format!("{}\0{}", mu.model, mu.provider),
        GroupBy::Client => mu.provider.clone(),
    }
}

/// Data for one summary card (Today / This Week / This Month / All Time).
#[derive(Debug, Clone)]
pub struct CardData {
    pub label: &'static str,
    pub cost: f64,
    pub tokens: u64,
    pub sparkline: Vec<u64>,
    /// Trend indicator: positive = increasing, negative = decreasing, zero = flat.
    pub trend: i8,
    /// Period-over-period comparison (`None` for All Time).
    pub comparison: Option<CardComparison>,
}

/// Interactive region currently under the pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HoverTarget {
    Card(Scope),
    TableRow(RowKey),
}

impl CardData {
    #[must_use]
    fn new(label: &'static str) -> Self {
        Self {
            label,
            cost: 0.0,
            tokens: 0,
            sparkline: Vec::new(),
            trend: 0,
            comparison: None,
        }
    }

    #[must_use]
    pub fn cost_str(&self) -> String {
        render::format_cost(self.cost)
    }

    #[must_use]
    pub fn tokens_str(&self) -> String {
        format!("{} tokens", format_tokens_short(self.tokens))
    }

    /// Trend arrow for display.
    #[must_use]
    pub fn trend_symbol(&self) -> &'static str {
        match self.trend.cmp(&0) {
            std::cmp::Ordering::Greater => "↑",
            std::cmp::Ordering::Less => "↓",
            std::cmp::Ordering::Equal => "−",
        }
    }
}

// ── Sort order ────────────────────────────────────────────────────────────

/// Sort order for the detail table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    /// Sort by cost descending (default).
    CostDesc,
    /// Sort by total tokens descending.
    TokensDesc,
    /// Sort by model name ascending.
    NameAsc,
    /// Sort by request count descending.
    RequestsDesc,
}

impl SortOrder {
    /// Cycle to the next sort order.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::CostDesc => Self::TokensDesc,
            Self::TokensDesc => Self::NameAsc,
            Self::NameAsc => Self::RequestsDesc,
            Self::RequestsDesc => Self::CostDesc,
        }
    }

    /// Short label for display.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::CostDesc => "cost",
            Self::TokensDesc => "tokens",
            Self::NameAsc => "name",
            Self::RequestsDesc => "requests",
        }
    }
}

use super::settings_state::{SettingField, SettingsState};
use super::sparkline_data::{
    build_day_sparkline, build_hour_sparkline, build_minute_sparkline, build_weekly_sparkline_data,
    compute_trend, merge_weekly_sparklines, sum_cost, sum_tokens,
};
use crate::rollup::{aggregate_summaries_to_models, merge_model_usages};

// ── App state ─────────────────────────────────────────────────────────────

#[allow(clippy::struct_excessive_bools)]
pub struct App {
    /// Currently selected detail scope.
    pub scope: Scope,
    /// How to group rows in the detail table.
    pub group_by: GroupBy,
    /// Whether history mode is toggled on.
    pub show_history: bool,
    /// Whether sessions mode is toggled on.
    pub show_sessions: bool,
    /// Summary cards: Today, This Week, This Month, All Time.
    pub cards: [CardData; 4],
    /// Rolling 60-minute active-time burn rate.
    pub burn_rate: pacemaker::BurnRate,
    /// Today's gap-trimmed active pace (fallback shown when idle).
    pub today_active_pace: pacemaker::BurnRate,
    /// Which summary cards are visible for this TUI session.
    pub card_visibility: SummaryCardVisibility,
    /// Detail table rows for the selected scope.
    pub detail_models: Vec<ModelUsage>,
    /// Detail totals.
    pub detail_total_cost: f64,
    pub detail_total_tokens: u64,
    pub detail_total_requests: u64,
    pub detail_total_input: u64,
    pub detail_total_output: u64,
    pub detail_total_cache_read: u64,
    pub detail_total_cache_write: u64,
    pub detail_total_thinking: u64,
    /// Historical summaries (populated when `show_history` is true).
    pub history_summaries: Vec<PeriodSummary>,
    /// Session summaries (populated when `show_sessions` is true).
    pub detail_sessions: Vec<SessionSummary>,
    /// Scroll offset for the detail table.
    pub scroll_offset: u16,
    /// Whether the app should quit.
    pub should_quit: bool,
    /// Whether the help overlay is shown.
    pub show_help: bool,
    /// Whether the filter input is active.
    pub filter_active: bool,
    /// Current filter input text.
    pub filter_text: String,
    /// Applied filter (empty = no filter).
    pub applied_filter: String,
    /// Current sort order.
    pub sort_order: SortOrder,
    /// Per-row highlight timestamps: maps a `RowKey` to the instant
    /// it was last updated. Used for the green fade animation on
    /// individual table cells.
    pub highlight_map: HashMap<RowKey, Instant>,
    /// Interactive region currently under the pointer, if any.
    pub(crate) hovered: Option<HoverTarget>,
    /// Last warning message from the background watcher or data loading,
    /// with the instant it was received. Displayed in the status bar
    /// for a few seconds then cleared.
    pub last_warning: Option<(String, Instant)>,
    /// Optional fullscreen visualization.
    pub fullscreen: FullscreenView,
    /// Daily contribution data loaded on demand.
    pub heatmap_data: Vec<HeatmapDay>,
    /// Today's token activity loaded on demand.
    pub spike_data: Option<SpikeSeries>,
    /// Whether the settings overlay is shown.
    pub show_settings: bool,
    /// Whether this session should exit when the settings overlay closes.
    pub(crate) config_only: bool,
    /// Settings editor state.
    pub settings_state: SettingsState,
    /// Denylist of disabled provider IDs (empty = all providers enabled).
    pub disabled_providers: BTreeSet<String>,
    /// Cached sorted provider filter options rebuilt only when backing data changes.
    cached_provider_options: Vec<ProviderOption>,
    /// Whether the multi-provider checkbox filter modal is shown.
    pub show_provider_filter: bool,
    /// Interactive state for the provider filter modal.
    pub provider_filter_state: ProviderFilterState,
    /// Whether period-over-period comparison badges/deltas are shown.
    pub show_compare: bool,
    /// Per-model previous-period cost map for the active scope/range.
    pub prev_model_costs: HashMap<String, f64>,
    /// Per-model previous-period token map for the active scope/range (`--no-cost`).
    pub prev_model_tokens: HashMap<String, u64>,
    /// Aggregate previous-period cost for the active detail table (`None` = no prior period).
    pub detail_prev_total_cost: Option<f64>,
    /// Aggregate previous-period tokens for the active detail table (`None` = no prior period).
    pub detail_prev_total_tokens: Option<u64>,
    /// Active custom date range overriding standard scope filtering in the detail table.
    pub custom_range: Option<CustomDateRange>,
    /// Whether the custom date range picker modal is shown.
    pub show_date_range: bool,
    /// Interactive state for the custom date range picker modal.
    pub date_range_state: DateRangeState,
    /// Extra cache-loaded records when `custom_range` reaches earlier than `cached_records`.
    custom_range_records: Option<Vec<Record>>,
    /// Loaded `(load_since, until)` bounds corresponding to `custom_range_records`.
    custom_range_loaded_bounds: Option<(NaiveDate, NaiveDate)>,
    /// Whether this app instance is backed by SQLite cache I/O (`false` in isolated tests).
    cache_enabled: bool,
    /// Whether the UI state has changed and needs a redraw.
    /// Set by event handlers, cleared after each frame is drawn.
    pub dirty: bool,
    /// Snapshot of config as passed to App (for settings editor).
    pub(crate) config: Config,
    /// Cached pricing engine (loaded once at startup, reused for all reads).
    pricing: Option<cost::PricingEngine>,
    /// Source registry (created once, reused for tick-based polling).
    registry: SourceSet,
    /// Whether to skip cost calculation.
    pub no_cost: bool,
    /// Cached raw records for the current data load.
    cached_records: Vec<Record>,
    /// Previous model snapshot for diffing.
    prev_models: Vec<ModelUsage>,
    /// Whether the initial data load is complete. The first load
    /// populates `prev_models` but does NOT trigger highlights,
    /// preventing the "everything flashes" effect on startup.
    initial_load_done: bool,
    /// Base all-time cost for records older than the in-memory window.
    /// Computed once at startup.
    all_time_base_cost: f64,
    /// Base all-time token count for records older than the in-memory window.
    all_time_base_tokens: u64,
    /// Weekly sparkline bars for historical records (before in-memory window).
    /// Each element is a token count for one ISO week, in chronological order.
    all_time_base_sparkline: Vec<u64>,
    /// ISO (year, week) of the first bar in `all_time_base_sparkline`.
    /// Used to align with current-window bars when merging.
    all_time_base_start_week: Option<(i32, u32)>,
    /// Aggregated model usage from historical records (before the in-memory
    /// window). Computed once at startup. When the user views the All Time
    /// scope, these are merged with current-window aggregations.
    all_time_base_models: Vec<ModelUsage>,
    /// Unfiltered provider summaries from historical records so historical-only
    /// providers remain listed in the provider filter modal even when unchecked
    /// or grouped by model only.
    all_time_base_provider_stats: Vec<ProviderOption>,
    /// Weekly summaries for historical records (before the in-memory window),
    /// merged into `history_summaries` when viewing `Scope::AllTime`.
    all_time_base_weekly: Vec<PeriodSummary>,
    /// Earliest record date observed in the historical base (before the in-memory window).
    all_time_base_first_date: Option<NaiveDate>,
    /// Set when `compute_all_time_base()` failed so stale historical data is not
    /// merged and the next tick retries the query.
    all_time_base_dirty: bool,
    /// Inclusive days from earliest recorded usage through today in the active timezone.
    pub all_time_elapsed_days: u32,
    /// Persistent read-only cache handle for checking `PRAGMA data_version` and reloading.
    read_cache: Option<cache::Cache>,
    /// Last observed SQLite `PRAGMA data_version` from `read_cache`.
    last_data_version: Option<i64>,
    /// Last calendar date seen in `self.config.timezone` to detect midnight rollover.
    last_today: NaiveDate,
}

impl App {
    /// Create a new app and perform the initial data load.
    pub fn new(config: &Config, initial_scope: Scope, offline: bool) -> Self {
        let mut app = Self {
            scope: initial_scope,
            group_by: GroupBy::ModelClient,
            show_history: false,
            show_sessions: false,
            cards: [
                CardData::new("Today"),
                CardData::new("This Week"),
                CardData::new("This Month"),
                CardData::new("All Time"),
            ],
            card_visibility: SummaryCardVisibility::default(),
            burn_rate: pacemaker::BurnRate::default(),
            today_active_pace: pacemaker::BurnRate::default(),
            detail_models: Vec::new(),
            detail_total_cost: 0.0,
            detail_total_tokens: 0,
            detail_total_requests: 0,
            detail_total_input: 0,
            detail_total_output: 0,
            detail_total_cache_read: 0,
            detail_total_cache_write: 0,
            detail_total_thinking: 0,
            history_summaries: Vec::new(),
            detail_sessions: Vec::new(),
            scroll_offset: 0,
            should_quit: false,
            show_help: false,
            filter_active: false,
            filter_text: String::new(),
            applied_filter: String::new(),
            sort_order: SortOrder::CostDesc,
            highlight_map: HashMap::new(),
            hovered: None,
            last_warning: None,
            fullscreen: FullscreenView::None,
            heatmap_data: Vec::new(),
            spike_data: None,
            show_settings: false,
            config_only: false,
            settings_state: SettingsState::new(config),
            disabled_providers: BTreeSet::new(),
            cached_provider_options: Vec::new(),
            show_provider_filter: false,
            provider_filter_state: ProviderFilterState::default(),
            show_compare: false,
            prev_model_costs: HashMap::new(),
            prev_model_tokens: HashMap::new(),
            detail_prev_total_cost: None,
            detail_prev_total_tokens: None,
            custom_range: None,
            show_date_range: false,
            date_range_state: DateRangeState::default(),
            custom_range_records: None,
            custom_range_loaded_bounds: None,
            cache_enabled: true,
            dirty: true,
            config: config.clone(),
            pricing: None,
            registry: SourceSet::new(),
            no_cost: config.no_cost,
            cached_records: Vec::new(),
            prev_models: Vec::new(),
            initial_load_done: false,
            all_time_base_cost: 0.0,
            all_time_base_tokens: 0,
            all_time_base_sparkline: Vec::new(),
            all_time_base_start_week: None,
            all_time_base_models: Vec::new(),
            all_time_base_provider_stats: Vec::new(),
            all_time_base_weekly: Vec::new(),
            all_time_base_first_date: None,
            all_time_base_dirty: false,
            all_time_elapsed_days: 1,
            read_cache: None,
            last_data_version: None,
            last_today: timestamp::today_in(config.timezone),
        };
        // Load pricing engine once. Online loading already uses a fresh cache
        // without fetching, and refreshes stale data before falling back to it.
        if !config.no_cost {
            match cost::PricingEngine::load(offline) {
                Ok(engine) => app.pricing = Some(engine),
                Err(e) => {
                    app.last_warning = Some((format!("Pricing unavailable: {e}"), Instant::now()));
                }
            }
        }
        // Initial data load: sync sources before computing the historical
        // base so a fresh cache includes old records on the first render.
        if let Err(e) = app.poll_sources() {
            app.set_warning(format!("Data refresh failed: {e}"));
        }
        app.try_refresh_all_time_base("History unavailable");
        app.reload_from_cache();
        app
    }

    /// Handle an incoming event. Returns `true` if the UI needs a redraw.
    pub fn handle_event(&mut self, event: &Event, terminal_area: Rect) -> bool {
        match event {
            Event::Key(key) => {
                let changed = self.handle_key(*key);
                self.dirty |= changed;
                changed
            }
            Event::Mouse(mouse) => {
                let changed = self.handle_mouse(*mouse, terminal_area);
                self.dirty |= changed;
                changed
            }
            Event::Tick => {
                // Background polling runs in `watcher`; on Tick we check whether a
                // calendar day rollover or another writer changed `PRAGMA data_version`.
                let today = timestamp::today_in(self.config.timezone);
                let day_rolled_over = self.check_day_rollover(today);
                let mut base_recovered = false;

                if day_rolled_over {
                    if self.cache_enabled {
                        self.try_refresh_all_time_base("History unavailable");
                    }
                } else if self.all_time_base_dirty && self.cache_enabled {
                    self.try_refresh_all_time_base("History unavailable");
                    base_recovered = !self.all_time_base_dirty;
                }

                if self.cache_enabled
                    && (day_rolled_over || self.check_cache_data_version_changed())
                {
                    let data_changed = self.reload_from_cache();
                    if data_changed {
                        self.refresh_active_visual();
                    }
                    self.dirty |= data_changed || day_rolled_over;
                } else if day_rolled_over || base_recovered {
                    self.recompute_cards();
                    self.recompute_detail();
                    self.refresh_active_visual();
                    self.dirty = true;
                } else {
                    let (next_rate, next_pace) = self.compute_live_pacemaker();
                    if next_rate != self.burn_rate || next_pace != self.today_active_pace {
                        self.burn_rate = next_rate;
                        self.today_active_pace = next_pace;
                        self.dirty = true;
                    }
                }
                // Expire old warnings
                if let Some((_, t)) = &self.last_warning {
                    if t.elapsed().as_secs_f64() >= WARNING_DISPLAY_SECS {
                        self.last_warning = None;
                        self.dirty = true;
                    }
                }
                // Expire settings flash message
                if self.settings_state.flash_message.is_some() {
                    self.settings_state.expire_flash();
                    if self.settings_state.flash_message.is_none() {
                        self.dirty = true;
                    }
                }
                self.dirty
            }
            Event::DataChanged => {
                // The watcher already wrote to the cache — re-read and refresh visuals.
                let data_changed = self.reload_from_cache();
                if data_changed {
                    self.refresh_active_visual();
                }
                self.dirty |= data_changed;
                self.dirty
            }
            Event::Warning(msg) => {
                self.set_warning(msg.clone());
                self.dirty = true;
                true
            }
            Event::Resize(_, _) => {
                self.dirty = true;
                true
            }
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, terminal_area: Rect) -> bool {
        if self.show_settings {
            return self.handle_settings_mouse(mouse, terminal_area);
        }
        if self.show_provider_filter || self.show_date_range || self.show_help || self.filter_active
        {
            return self.set_hover(None);
        }

        let hover_changed = self.set_hover(dashboard::hover_target(terminal_area, self, mouse));
        let action_changed =
            match dashboard::mouse_action(terminal_area, self.card_visibility, mouse) {
                Some(MouseAction::SelectScope(scope)) => self.select_scope(scope),
                Some(MouseAction::ScrollUp) => self.scroll_up(MOUSE_SCROLL_ROWS),
                Some(MouseAction::ScrollDown) => self.scroll_down(MOUSE_SCROLL_ROWS),
                None => false,
            };
        hover_changed || action_changed
    }

    fn handle_settings_mouse(&mut self, mouse: MouseEvent, terminal_area: Rect) -> bool {
        // Keep an in-progress text edit isolated until Enter applies it or
        // Escape cancels it, matching the keyboard editing behavior.
        if self.settings_state.editing {
            return false;
        }

        match settings::mouse_action(terminal_area, self, mouse) {
            Some(SettingsMouseAction::SelectField(field)) => {
                if self.settings_state.selected == field {
                    false
                } else {
                    self.settings_state.selected = field;
                    true
                }
            }
            Some(SettingsMouseAction::ActivateField(field)) => {
                self.settings_state.selected = field;
                self.activate_current_setting()
            }
            Some(SettingsMouseAction::ScrollUp) => {
                let next = self.settings_state.selected.saturating_sub(1);
                if next == self.settings_state.selected {
                    false
                } else {
                    self.settings_state.selected = next;
                    true
                }
            }
            Some(SettingsMouseAction::ScrollDown) => {
                let next = (self.settings_state.selected + 1)
                    .min(crate::tui::settings_state::SettingField::COUNT - 1);
                if next == self.settings_state.selected {
                    false
                } else {
                    self.settings_state.selected = next;
                    true
                }
            }
            Some(SettingsMouseAction::ReviewSave) => {
                self.settings_state.confirming_save = self.settings_state.unsaved;
                true
            }
            Some(SettingsMouseAction::ConfirmSave) => self.save_settings(),
            Some(SettingsMouseAction::CancelSave) => {
                self.settings_state.confirming_save = false;
                true
            }
            Some(SettingsMouseAction::Discard | SettingsMouseAction::Close) => {
                self.show_settings = false;
                if self.config_only {
                    self.should_quit = true;
                }
                true
            }
            None => false,
        }
    }

    fn set_hover(&mut self, target: Option<HoverTarget>) -> bool {
        if self.hovered == target {
            return false;
        }
        self.hovered = target;
        true
    }

    /// Returns the current warning message if it's still fresh (< 5 seconds old).
    #[must_use]
    pub fn active_warning(&self) -> Option<&str> {
        self.last_warning.as_ref().and_then(|(msg, t)| {
            if t.elapsed().as_secs_f64() < WARNING_DISPLAY_SECS {
                Some(msg.as_str())
            } else {
                None
            }
        })
    }

    fn set_warning(&mut self, message: String) {
        self.last_warning = Some((message, Instant::now()));
        self.dirty = true;
    }

    #[allow(clippy::too_many_lines)]
    fn handle_key(&mut self, key: KeyEvent) -> bool {
        // Settings overlay takes priority
        if self.show_settings {
            return self.handle_settings_key(key);
        }

        // Provider filter modal
        if self.show_provider_filter {
            return self.handle_provider_filter_key(key);
        }

        // Custom date range picker modal
        if self.show_date_range {
            return self.handle_date_range_key(key);
        }

        // If help is shown, any key dismisses it
        if self.show_help {
            self.show_help = false;
            return true;
        }

        // Filter input mode
        if self.filter_active {
            return self.handle_filter_key(key);
        }

        if self.fullscreen != FullscreenView::None {
            return match key.code {
                KeyCode::Esc => {
                    self.fullscreen = FullscreenView::None;
                    true
                }
                KeyCode::Char('q') => {
                    self.should_quit = true;
                    false
                }
                KeyCode::Char('?') => {
                    self.show_help = true;
                    true
                }
                KeyCode::Char('c') => {
                    self.fullscreen = if self.fullscreen == FullscreenView::Heatmap {
                        FullscreenView::None
                    } else {
                        self.recompute_heatmap();
                        FullscreenView::Heatmap
                    };
                    true
                }
                KeyCode::Char('v') => {
                    self.fullscreen = if self.fullscreen == FullscreenView::SpikeChart {
                        FullscreenView::None
                    } else {
                        self.recompute_spike_chart();
                        FullscreenView::SpikeChart
                    };
                    true
                }
                _ => false,
            };
        }

        if let KeyCode::Char(c) = key.code {
            if let Some(scope) = Scope::from_card_toggle_key(c) {
                self.card_visibility.toggle(scope);
                return true;
            }
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                if self.applied_filter.is_empty() {
                    self.should_quit = true;
                    false
                } else {
                    // First Esc/q clears the filter
                    self.applied_filter.clear();
                    self.recompute_detail();
                    true
                }
            }
            KeyCode::Char('?') => {
                self.show_help = true;
                true
            }
            KeyCode::Char('S') => {
                self.show_settings = true;
                self.settings_state = SettingsState::new(&self.config);
                true
            }
            KeyCode::Char('p') => {
                self.show_provider_filter = true;
                self.provider_filter_state.selected = 0;
                true
            }
            KeyCode::Char('D') => {
                self.show_compare = !self.show_compare;
                true
            }
            KeyCode::Char('d') => {
                let today = timestamp::today_in(self.config.timezone);
                let (since, until) = match &self.custom_range {
                    Some(range) if !range.is_all_time() => (range.since, range.until),
                    Some(_) => (self.sensible_all_time_seed_since(today), today),
                    None if self.scope == Scope::AllTime => {
                        (self.sensible_all_time_seed_since(today), today)
                    }
                    None => (self.scope.since_in(self.config.timezone), today),
                };
                self.date_range_state = DateRangeState::seeded(since, until);
                self.show_date_range = true;
                true
            }
            KeyCode::Char('/') => {
                self.filter_active = true;
                self.filter_text = self.applied_filter.clone();
                true
            }
            KeyCode::Char('t') => self.select_scope(Scope::Today),
            KeyCode::Char('w') => self.select_scope(Scope::Week),
            KeyCode::Char('m') => self.select_scope(Scope::Month),
            KeyCode::Char('a') => self.select_scope(Scope::AllTime),
            KeyCode::Char('s') => {
                self.sort_order = self.sort_order.next();
                self.reset_view_state();
                true
            }
            KeyCode::Char('g') => {
                self.group_by = self.group_by.next();
                if self.cache_enabled {
                    self.try_refresh_all_time_base("History refresh failed");
                }
                self.prev_models.clear();
                self.highlight_map.clear();
                self.recompute_detail();
                true
            }
            KeyCode::Char('h') => {
                self.show_history = !self.show_history;
                if self.show_history {
                    self.show_sessions = false;
                }
                self.scroll_offset = 0;
                self.recompute_detail();
                true
            }
            KeyCode::Char('e') => {
                self.show_sessions = !self.show_sessions;
                if self.show_sessions {
                    self.show_history = false;
                }
                self.scroll_offset = 0;
                self.recompute_detail();
                true
            }
            KeyCode::Char('c') => {
                self.recompute_heatmap();
                self.fullscreen = FullscreenView::Heatmap;
                true
            }
            KeyCode::Char('v') => {
                self.recompute_spike_chart();
                self.fullscreen = FullscreenView::SpikeChart;
                true
            }
            KeyCode::Char('j') | KeyCode::Down => self.scroll_down(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_up(1),
            KeyCode::Left => {
                let new_scope = match self.scope {
                    Scope::Today | Scope::Week => Scope::Today,
                    Scope::Month => Scope::Week,
                    Scope::AllTime => Scope::Month,
                };
                if new_scope == self.scope && self.custom_range.is_none() {
                    false
                } else {
                    self.select_scope(new_scope)
                }
            }
            KeyCode::Right => {
                let new_scope = match self.scope {
                    Scope::Today => Scope::Week,
                    Scope::Week => Scope::Month,
                    Scope::Month | Scope::AllTime => Scope::AllTime,
                };
                if new_scope == self.scope && self.custom_range.is_none() {
                    false
                } else {
                    self.select_scope(new_scope)
                }
            }
            _ => false,
        }
    }

    fn select_scope(&mut self, scope: Scope) -> bool {
        self.scope = scope;
        self.custom_range = None;
        self.custom_range_records = None;
        self.custom_range_loaded_bounds = None;
        self.reset_view_state();
        true
    }

    /// Detect calendar-day rollover and re-resolve any active relative [`DatePreset`].
    fn check_day_rollover(&mut self, today: NaiveDate) -> bool {
        if today == self.last_today {
            return false;
        }
        self.last_today = today;
        if let Some(ref mut range) = self.custom_range {
            range.refresh_for_today(today);
        }
        true
    }

    /// Choose a sensible `Since` seed when opening the Date Range picker from All Time:
    /// the earliest loaded record date (if on or before `today`), otherwise `today - 29d`.
    #[must_use]
    fn sensible_all_time_seed_since(&self, today: NaiveDate) -> NaiveDate {
        let tz = self.config.timezone;
        let window_first = self
            .cached_records
            .iter()
            .map(|r| timestamp::date_for(r.timestamp, tz))
            .min();
        let base_first = if self.all_time_base_dirty {
            None
        } else {
            self.all_time_base_first_date
        };
        let earliest = match (base_first, window_first) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        earliest
            .filter(|&d| d <= today)
            .unwrap_or_else(|| today - Duration::days(29))
    }

    /// Compute live 60-minute burn rate and today's active pace without cloning `cached_records`.
    fn compute_live_pacemaker(&self) -> (pacemaker::BurnRate, pacemaker::BurnRate) {
        let tz = self.config.timezone;
        let now = Utc::now();
        let slice_start = timestamp::start_of_day_in(now, tz)
            .min(now - Duration::minutes(pacemaker::BURN_RATE_WINDOW_MINUTES));
        let start_idx = self
            .cached_records
            .partition_point(|r| r.timestamp < slice_start);
        let recent = &self.cached_records[start_idx..];

        let rate = pacemaker::compute_burn_rate_refs(
            recent
                .iter()
                .filter(|r| self.provider_enabled(r.provider.as_ref())),
        );
        let pace = pacemaker::compute_today_active_pace_refs(
            recent
                .iter()
                .filter(|r| self.provider_enabled(r.provider.as_ref())),
            tz,
        );
        (rate, pace)
    }

    /// Returns whether `provider` is enabled under the active interactive provider denylist.
    #[must_use]
    pub fn provider_enabled(&self, provider: &str) -> bool {
        !self.disabled_providers.contains(provider)
    }

    /// Returns `true` when at least one provider has been explicitly disabled.
    #[must_use]
    pub fn has_provider_filter(&self) -> bool {
        !self.disabled_providers.is_empty()
    }

    /// Returns `true` when known providers exist and every single one is currently disabled.
    #[must_use]
    pub fn all_providers_disabled(&self) -> bool {
        !self.cached_provider_options.is_empty()
            && self
                .cached_provider_options
                .iter()
                .all(|opt| self.disabled_providers.contains(&opt.id))
    }

    /// Cached sorted provider options from recent records plus historical base.
    #[must_use]
    pub fn provider_options(&self) -> &[ProviderOption] {
        &self.cached_provider_options
    }

    /// Rebuild `cached_provider_options` from `cached_records` and historical providers/models.
    fn rebuild_provider_options(&mut self) {
        let base_providers = if self.all_time_base_dirty {
            &[][..]
        } else {
            &self.all_time_base_provider_stats
        };
        let base_models = if self.all_time_base_dirty {
            &[][..]
        } else {
            &self.all_time_base_models
        };
        self.cached_provider_options = provider_filter::build_provider_options_with_history(
            &self.cached_records,
            base_providers,
            base_models,
        );
    }

    /// Compact filter indicator (e.g. `prov:2/4`) when any provider is disabled.
    #[must_use]
    pub fn provider_filter_badge(&self) -> Option<String> {
        if self.disabled_providers.is_empty() {
            return None;
        }
        let total = self.cached_provider_options.len();
        let active = self
            .cached_provider_options
            .iter()
            .filter(|opt| self.provider_enabled(&opt.id))
            .count();
        Some(format!("prov:{active}/{total}"))
    }

    /// Active label for the detail table scope (`Custom · ...`, preset label, or `Scope::label`).
    #[must_use]
    pub fn detail_scope_label(&self) -> String {
        match &self.custom_range {
            Some(range) => range.label.clone(),
            None => self.scope.label().to_string(),
        }
    }

    /// Short prior-period label for the detail table header when Compare mode is active.
    #[must_use]
    pub fn compare_period_label(&self) -> Option<&'static str> {
        if let Some(ref range) = self.custom_range {
            if range.is_all_time() {
                None
            } else if range.preset == Some(DatePreset::ThisMonth) {
                Some("vs Last Mo TD")
            } else if range.preset == Some(DatePreset::Today) {
                Some("vs Yesterday")
            } else {
                Some("vs Prior")
            }
        } else {
            match self.scope {
                Scope::Today => Some("vs Yesterday"),
                Scope::Week => Some("vs Last Wk TD"),
                Scope::Month => Some("vs Last Mo TD"),
                Scope::AllTime => None,
            }
        }
    }

    /// Whether History view aggregates by week (vs day) for the active scope or custom range.
    #[must_use]
    pub fn history_uses_weekly(&self) -> bool {
        if let Some(ref range) = self.custom_range {
            range.is_all_time() || range.span_days() > 14
        } else {
            matches!(self.scope, Scope::Month | Scope::AllTime)
        }
    }

    /// Cost scale for detail rows accounting for active custom date ranges.
    #[must_use]
    pub fn detail_cost_scale(&self) -> crate::render::CostScale {
        if let Some(ref range) = self.custom_range {
            if range.is_all_time() {
                self.cost_scale_for(Scope::AllTime)
            } else if range.span_days() <= 1 {
                self.cost_scale_for(Scope::Today)
            } else if range.span_days() <= 7 {
                self.cost_scale_for(Scope::Week)
            } else {
                self.cost_scale_for(Scope::Month)
            }
        } else {
            self.cost_scale_for(self.scope)
        }
    }

    fn handle_provider_filter_key(&mut self, key: KeyEvent) -> bool {
        let count = self.cached_provider_options.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('p') => {
                self.show_provider_filter = false;
                true
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if count == 0 {
                    return false;
                }
                let max = count.saturating_sub(1);
                let next = (self.provider_filter_state.selected + 1).min(max);
                if next == self.provider_filter_state.selected {
                    false
                } else {
                    self.provider_filter_state.selected = next;
                    true
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let next = self.provider_filter_state.selected.saturating_sub(1);
                if next == self.provider_filter_state.selected {
                    false
                } else {
                    self.provider_filter_state.selected = next;
                    true
                }
            }
            KeyCode::Char(' ') | KeyCode::Enter => {
                if count == 0 {
                    return false;
                }
                let idx = self
                    .provider_filter_state
                    .selected
                    .min(count.saturating_sub(1));
                let target_id = self.cached_provider_options[idx].id.clone();

                if !self.disabled_providers.remove(&target_id) {
                    self.disabled_providers.insert(target_id);
                }
                self.apply_provider_filter_change();
                true
            }
            KeyCode::Char('a') => {
                if count == 0 {
                    return false;
                }
                let all_enabled = self
                    .cached_provider_options
                    .iter()
                    .all(|opt| !self.disabled_providers.contains(&opt.id));
                if all_enabled {
                    self.disabled_providers = self
                        .cached_provider_options
                        .iter()
                        .map(|opt| opt.id.clone())
                        .collect();
                } else {
                    self.disabled_providers.clear();
                }
                self.apply_provider_filter_change();
                true
            }
            _ => false,
        }
    }

    fn apply_provider_filter_change(&mut self) {
        if self.cache_enabled {
            self.try_refresh_all_time_base("History refresh failed");
        }
        self.recompute_cards();
        self.reset_view_state();
        self.refresh_active_visual();
    }

    fn handle_date_range_edit_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.date_range_state.editing = false;
                true
            }
            KeyCode::Tab => {
                self.date_range_state.selected =
                    if self.date_range_state.selected == DateRangeState::SINCE_INDEX {
                        DateRangeState::UNTIL_INDEX
                    } else {
                        DateRangeState::SINCE_INDEX
                    };
                true
            }
            KeyCode::BackTab => {
                if self.date_range_state.selected == DateRangeState::UNTIL_INDEX {
                    self.date_range_state.selected = DateRangeState::SINCE_INDEX;
                } else {
                    self.date_range_state.editing = false;
                    self.date_range_state.selected = 0;
                }
                true
            }
            KeyCode::Up => {
                if self.date_range_state.selected == DateRangeState::UNTIL_INDEX {
                    self.date_range_state.selected = DateRangeState::SINCE_INDEX;
                } else {
                    self.date_range_state.editing = false;
                    self.date_range_state.selected = DateRangeState::SINCE_INDEX.saturating_sub(1);
                }
                true
            }
            KeyCode::Down => {
                if self.date_range_state.selected == DateRangeState::SINCE_INDEX {
                    self.date_range_state.selected = DateRangeState::UNTIL_INDEX;
                } else {
                    self.date_range_state.editing = false;
                    self.date_range_state.selected = DateRangeState::APPLY_INDEX;
                }
                true
            }
            KeyCode::Enter => {
                if self.date_range_state.selected == DateRangeState::SINCE_INDEX {
                    self.date_range_state.selected = DateRangeState::UNTIL_INDEX;
                } else if let Ok(range) = self.date_range_state.validation() {
                    self.date_range_state.editing = false;
                    self.show_date_range = false;
                    self.apply_custom_range(range);
                }
                true
            }
            KeyCode::Backspace => {
                if let Some(buf) = self.date_range_state.active_input_mut() {
                    buf.pop();
                }
                true
            }
            KeyCode::Char(c) if c.is_ascii_digit() || c == '-' => {
                if let Some(buf) = self.date_range_state.active_input_mut() {
                    if buf.len() < 10 {
                        buf.push(c);
                    }
                }
                true
            }
            _ => false,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn handle_date_range_key(&mut self, key: KeyEvent) -> bool {
        if self.date_range_state.editing {
            return self.handle_date_range_edit_key(key);
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('d') => {
                self.show_date_range = false;
                true
            }
            KeyCode::Char('r') => {
                self.show_date_range = false;
                self.clear_custom_range();
                true
            }
            KeyCode::Char('t') => {
                self.show_date_range = false;
                self.select_scope(Scope::Today)
            }
            KeyCode::Char('w') => {
                self.show_date_range = false;
                self.select_scope(Scope::Week)
            }
            KeyCode::Char('m') => {
                self.show_date_range = false;
                self.select_scope(Scope::Month)
            }
            KeyCode::Char('a') => {
                self.show_date_range = false;
                self.select_scope(Scope::AllTime)
            }
            KeyCode::Char('j') | KeyCode::Down => {
                let next = (self.date_range_state.selected + 1).min(DateRangeState::ITEM_COUNT - 1);
                if next == self.date_range_state.selected {
                    false
                } else {
                    self.date_range_state.selected = next;
                    true
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let next = self.date_range_state.selected.saturating_sub(1);
                if next == self.date_range_state.selected {
                    false
                } else {
                    self.date_range_state.selected = next;
                    true
                }
            }
            KeyCode::Tab => {
                self.date_range_state.selected = match self.date_range_state.selected {
                    0..=7 => DateRangeState::SINCE_INDEX,
                    DateRangeState::SINCE_INDEX => DateRangeState::UNTIL_INDEX,
                    DateRangeState::UNTIL_INDEX => DateRangeState::APPLY_INDEX,
                    _ => 0,
                };
                true
            }
            KeyCode::BackTab => {
                self.date_range_state.selected = match self.date_range_state.selected {
                    0..=7 => DateRangeState::APPLY_INDEX,
                    DateRangeState::SINCE_INDEX => 0,
                    DateRangeState::UNTIL_INDEX => DateRangeState::SINCE_INDEX,
                    _ => DateRangeState::UNTIL_INDEX,
                };
                true
            }
            KeyCode::Enter | KeyCode::Char(' ') => match self.date_range_state.selected {
                idx if idx < DatePreset::ALL.len() => {
                    let today = timestamp::today_in(self.config.timezone);
                    let range = DatePreset::ALL[idx].resolve(today);
                    self.show_date_range = false;
                    self.apply_custom_range(range);
                    true
                }
                DateRangeState::SINCE_INDEX | DateRangeState::UNTIL_INDEX => {
                    self.date_range_state.editing = true;
                    true
                }
                DateRangeState::APPLY_INDEX => {
                    if let Ok(range) = self.date_range_state.validation() {
                        self.show_date_range = false;
                        self.apply_custom_range(range);
                    }
                    true
                }
                _ => false,
            },
            KeyCode::Char(c)
                if (c.is_ascii_digit() || c == '-')
                    && matches!(
                        self.date_range_state.selected,
                        DateRangeState::SINCE_INDEX | DateRangeState::UNTIL_INDEX
                    ) =>
            {
                self.date_range_state.editing = true;
                if let Some(buf) = self.date_range_state.active_input_mut() {
                    if buf.len() < 10 {
                        buf.push(c);
                    }
                }
                true
            }
            KeyCode::Backspace
                if matches!(
                    self.date_range_state.selected,
                    DateRangeState::SINCE_INDEX | DateRangeState::UNTIL_INDEX
                ) =>
            {
                self.date_range_state.editing = true;
                if let Some(buf) = self.date_range_state.active_input_mut() {
                    buf.pop();
                }
                true
            }
            _ => false,
        }
    }

    fn apply_custom_range(&mut self, range: CustomDateRange) {
        self.custom_range = Some(range);
        self.custom_range_loaded_bounds = None;
        self.refresh_custom_range_records(true);
        self.reset_view_state();
    }

    fn clear_custom_range(&mut self) {
        self.custom_range = None;
        self.custom_range_records = None;
        self.custom_range_loaded_bounds = None;
        self.reset_view_state();
    }

    fn refresh_custom_range_records(&mut self, force: bool) {
        let Some(ref range) = self.custom_range else {
            self.custom_range_records = None;
            self.custom_range_loaded_bounds = None;
            return;
        };
        if range.is_all_time() {
            self.custom_range_records = None;
            self.custom_range_loaded_bounds = None;
            return;
        }
        let tz = self.config.timezone;
        let today = timestamp::today_in(tz);
        let window_start = in_memory_window_start(tz);
        let load_since = previous_custom_range(range)
            .map_or(range.since, |(prev_since, _)| prev_since.min(range.since));
        let load_until = range.until;
        if load_since >= window_start {
            self.custom_range_records = None;
            self.custom_range_loaded_bounds = None;
            return;
        }

        // Skip re-querying immutable historical ranges (`until < today`) on live ticks.
        if !force
            && load_until < today
            && self.custom_range_loaded_bounds == Some((load_since, load_until))
            && self.custom_range_records.is_some()
        {
            return;
        }

        if self.read_cache.is_none() {
            if !self.cache_enabled {
                self.custom_range_records = None;
                self.custom_range_loaded_bounds = None;
                return;
            }
            match cache::Cache::open_read_only_with_busy_timeout(TUI_CACHE_BUSY_TIMEOUT) {
                Ok(c) => self.read_cache = Some(c),
                Err(e) => {
                    self.custom_range_records = None;
                    self.custom_range_loaded_bounds = None;
                    self.set_warning(format!("Custom range query failed: {e}"));
                    return;
                }
            }
        }

        let (sql_since, sql_until) = sqlite_date_bounds(Some(load_since), Some(load_until), tz);
        let query_result = match self.read_cache.as_ref() {
            Some(c) => c.load_entries_filtered(sql_since, sql_until, &self.config.providers),
            None => return,
        };

        let entries_res = match query_result {
            Ok(entries) => Ok(entries),
            Err(_) if self.cache_enabled => {
                // Reopen once in case the cache database was recreated externally.
                self.read_cache = None;
                cache::Cache::open_read_only_with_busy_timeout(TUI_CACHE_BUSY_TIMEOUT).and_then(
                    |c| {
                        let res =
                            c.load_entries_filtered(sql_since, sql_until, &self.config.providers);
                        self.read_cache = Some(c);
                        res
                    },
                )
            }
            Err(e) => Err(e),
        };

        match entries_res {
            Ok(mut entries) => {
                entries.retain(|r| {
                    let d = timestamp::date_for(r.timestamp, tz);
                    d >= load_since && d <= load_until
                });
                if !self.no_cost {
                    if let Some(engine) = self.pricing.as_ref() {
                        engine.apply_costs(&mut entries);
                    }
                }
                entries.sort_by_key(|e| e.timestamp);
                self.custom_range_records = Some(entries);
                self.custom_range_loaded_bounds = Some((load_since, load_until));
            }
            Err(e) => {
                self.custom_range_records = None;
                self.custom_range_loaded_bounds = None;
                self.set_warning(format!("Custom range query failed: {e}"));
            }
        }
    }

    fn scroll_down(&mut self, rows: u16) -> bool {
        let max = u16::try_from(self.rendered_row_count().saturating_sub(1)).unwrap_or(u16::MAX);
        let next = self.scroll_offset.saturating_add(rows).min(max);
        if next == self.scroll_offset {
            false
        } else {
            self.scroll_offset = next;
            true
        }
    }

    fn scroll_up(&mut self, rows: u16) -> bool {
        let next = self.scroll_offset.saturating_sub(rows);
        if next == self.scroll_offset {
            false
        } else {
            self.scroll_offset = next;
            true
        }
    }

    fn handle_filter_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Enter => {
                self.filter_active = false;
                self.applied_filter = self.filter_text.clone();
                self.reset_view_state();
                true
            }
            KeyCode::Esc => {
                self.filter_active = false;
                self.filter_text.clear();
                true
            }
            KeyCode::Char(c) => {
                self.filter_text.push(c);
                true
            }
            KeyCode::Backspace => {
                self.filter_text.pop();
                true
            }
            _ => false,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn handle_settings_key(&mut self, key: KeyEvent) -> bool {
        if self.settings_state.confirming_save {
            return match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => self.save_settings(),
                KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                    self.settings_state.confirming_save = false;
                    true
                }
                _ => false,
            };
        }

        let state = &mut self.settings_state;

        // If editing a text/numeric field
        if state.editing {
            match key.code {
                KeyCode::Enter => {
                    let field = state.current_field();
                    match field.apply_value(&mut state.draft, &state.edit_buffer) {
                        Ok(()) => state.unsaved = true,
                        Err(message) => {
                            state.flash_message = Some((message.to_string(), Instant::now()));
                        }
                    }
                    state.editing = false;
                    state.edit_buffer.clear();
                    return true;
                }
                KeyCode::Esc => {
                    state.editing = false;
                    state.edit_buffer.clear();
                    return true;
                }
                KeyCode::Char(c)
                    if state.current_field().is_text() || c.is_ascii_digit() || c == '.' =>
                {
                    state.edit_buffer.push(c);
                    return true;
                }
                KeyCode::Backspace => {
                    state.edit_buffer.pop();
                    return true;
                }
                _ => return false,
            }
        }

        // Normal settings navigation
        match key.code {
            KeyCode::Esc | KeyCode::Char('S') => {
                // Close settings, discard unsaved changes
                self.show_settings = false;
                if self.config_only {
                    self.should_quit = true;
                }
                true
            }
            KeyCode::Char('j') | KeyCode::Down => {
                state.selected = (state.selected + 1).min(SettingField::COUNT - 1);
                true
            }
            KeyCode::Char('k') | KeyCode::Up => {
                state.selected = state.selected.saturating_sub(1);
                true
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.activate_current_setting(),
            KeyCode::Left => {
                let field = state.current_field();
                if field.is_enum() {
                    // Cycle backwards — just cycle forward (there are only 2-3 values)
                    field.cycle_enum(&mut state.draft);
                    state.unsaved = true;
                    true
                } else {
                    false
                }
            }
            KeyCode::Right => {
                let field = state.current_field();
                if field.is_enum() {
                    field.cycle_enum(&mut state.draft);
                    state.unsaved = true;
                    true
                } else {
                    false
                }
            }
            KeyCode::Char('W') => {
                self.settings_state.confirming_save = self.settings_state.unsaved;
                true
            }
            _ => false,
        }
    }

    fn activate_current_setting(&mut self) -> bool {
        let field = self.settings_state.current_field();
        if field.is_bool() {
            field.toggle_bool(&mut self.settings_state.draft);
            self.settings_state.unsaved = true;
        } else if field.is_enum() {
            field.cycle_enum(&mut self.settings_state.draft);
            self.settings_state.unsaved = true;
        } else {
            self.settings_state.editing = true;
            self.settings_state.edit_buffer = field.edit_value(&self.settings_state.draft);
        }
        true
    }

    fn save_settings(&mut self) -> bool {
        let old_config = self.config.clone();
        match self.settings_state.draft.save() {
            Ok(()) => {
                self.apply_saved_config(&old_config, true);
                self.settings_state.unsaved = false;
                self.settings_state.confirming_save = false;
                self.settings_state.flash_message = Some(("Saved!".to_string(), Instant::now()));
            }
            Err(error) => {
                self.settings_state.confirming_save = false;
                self.settings_state.flash_message =
                    Some((format!("Failed to save config: {error}"), Instant::now()));
            }
        }
        true
    }

    fn apply_saved_config(&mut self, old_config: &Config, load_io: bool) {
        self.config = self.settings_state.draft.clone();
        self.no_cost = self.settings_state.draft.no_cost;
        self.last_today = timestamp::today_in(self.config.timezone);

        let pricing_toggled_on = old_config.no_cost && !self.no_cost;
        if pricing_toggled_on && self.pricing.is_none() && load_io {
            if let Ok(engine) = cost::PricingEngine::load(self.config.offline) {
                self.pricing = Some(engine);
            }
        }

        let base_changed = self.config.sparkline_metric != old_config.sparkline_metric
            || self.config.timezone != old_config.timezone
            || self.config.providers != old_config.providers
            || self.no_cost != old_config.no_cost;

        if load_io && base_changed {
            self.try_refresh_all_time_base("History refresh failed");
        }

        let cache_filter_changed = self.config.timezone != old_config.timezone
            || self.config.providers != old_config.providers
            || self.no_cost != old_config.no_cost;

        if cache_filter_changed {
            self.custom_range_loaded_bounds = None;
        }

        if load_io && cache_filter_changed {
            self.dirty |= self.reload_from_cache();
        } else {
            self.recompute_cards();
            self.recompute_detail();
            self.dirty = true;
        }
        if load_io || self.fullscreen == FullscreenView::SpikeChart {
            self.refresh_active_visual();
        }
    }

    fn try_refresh_all_time_base(&mut self, err_prefix: &str) {
        match self.compute_all_time_base() {
            Ok(()) => self.all_time_base_dirty = false,
            Err(e) => {
                self.all_time_base_dirty = true;
                self.rebuild_provider_options();
                self.set_warning(format!("{err_prefix}: {e}"));
            }
        }
    }

    /// Load all records older than the in-memory window, apply pricing,
    /// and compute base totals and weekly sparkline for the All Time card.
    /// Called once at startup and when provider filters or grouping change.
    fn compute_all_time_base(&mut self) -> crate::error::Result<()> {
        let tz = self.config.timezone;
        let cutoff = in_memory_window_start(tz);
        let Some(cutoff_pred) = cutoff.pred_opt() else {
            self.clear_all_time_base_totals();
            self.all_time_base_provider_stats.clear();
            self.all_time_base_dirty = false;
            self.rebuild_provider_options();
            return Ok(());
        };

        let cache = cache::Cache::open_read_only_with_busy_timeout(TUI_CACHE_BUSY_TIMEOUT)?;
        let (sql_since, sql_until) = sqlite_date_bounds(None, Some(cutoff_pred), tz);
        let mut historical =
            cache.load_entries_filtered(sql_since, sql_until, &self.config.providers)?;
        // Enforce exact local/UTC cutoff partition so boundary records are never
        // dropped or double-counted against `cached_records` (`date_for >= cutoff`).
        historical.retain(|r| timestamp::date_for(r.timestamp, tz) < cutoff);

        // Apply pricing before capturing historical provider stats so modal metrics stay priced.
        if !self.no_cost {
            if let Some(engine) = self.pricing.as_ref() {
                engine.apply_costs(&mut historical);
            }
        }

        // Capture unfiltered historical providers before applying the interactive denylist
        // so historical-only providers remain selectable in the `p` modal even when unchecked
        // or when grouping by model only.
        self.all_time_base_provider_stats = provider_filter::build_provider_options(&historical);

        if !self.disabled_providers.is_empty() {
            historical.retain(|r| !self.disabled_providers.contains(r.provider.as_ref()));
        }

        if historical.is_empty() {
            self.clear_all_time_base_totals();
            self.all_time_base_dirty = false;
            self.rebuild_provider_options();
            return Ok(());
        }

        let all_time_base_cost = historical.iter().map(|r| r.cost_usd.unwrap_or(0.0)).sum();
        let all_time_base_tokens = historical
            .iter()
            .map(super::super::types::Record::total_tokens)
            .sum();

        // Build weekly sparkline from historical records.
        let use_cost = self.config.sparkline_metric == crate::config::SparklineMetric::Cost;
        let (all_time_base_sparkline, all_time_base_start_week) =
            build_weekly_sparkline_data(&historical, use_cost, tz);

        // Aggregate into model-level breakdown for the detail table, plus weekly
        // summaries so History mode under All Time includes older periods.
        let summaries = rollup::aggregate_daily_in(&historical, tz);
        let all_time_base_models = aggregate_summaries_to_models(&summaries, self.group_by);
        let all_time_base_weekly = rollup::aggregate_weekly_in(&historical, tz);
        let all_time_base_first_date = historical
            .iter()
            .map(|r| timestamp::date_for(r.timestamp, tz))
            .min();

        self.all_time_base_cost = all_time_base_cost;
        self.all_time_base_tokens = all_time_base_tokens;
        self.all_time_base_sparkline = all_time_base_sparkline;
        self.all_time_base_start_week = all_time_base_start_week;
        self.all_time_base_models = all_time_base_models;
        self.all_time_base_weekly = all_time_base_weekly;
        self.all_time_base_first_date = all_time_base_first_date;
        self.all_time_base_dirty = false;
        self.rebuild_provider_options();
        Ok(())
    }

    fn clear_all_time_base_totals(&mut self) {
        self.all_time_base_cost = 0.0;
        self.all_time_base_tokens = 0;
        self.all_time_base_sparkline.clear();
        self.all_time_base_start_week = None;
        self.all_time_base_models.clear();
        self.all_time_base_weekly.clear();
        self.all_time_base_first_date = None;
    }

    /// Poll source files for mtime changes, re-parse any that changed,
    /// and write the results to the cache in a single transaction.
    ///
    /// Called at startup in `App::new` so a fresh cache includes old records
    /// on the first render; ongoing polling happens off-thread in `watcher`.
    fn poll_sources(&mut self) -> crate::error::Result<()> {
        let mut cache = cache::Cache::open_with_busy_timeout(TUI_CACHE_BUSY_TIMEOUT)?;
        for provider in self.registry.all() {
            let _ = cache.sync_parser_version(provider.name(), provider.parser_version());
        }
        let cached_mtimes = if self.config.reparse && !self.initial_load_done {
            HashMap::new()
        } else {
            cache.cached_file_mtimes()?
        };

        let discovered = self.registry.discover_all();
        let mut discovered_files = std::collections::HashSet::new();
        let mut files_to_parse: Vec<(&dyn crate::source::Source, std::path::PathBuf, i64)> =
            Vec::new();
        for (provider, files) in discovered {
            for file in files {
                let file_key = file.display().to_string();
                let mtime = cache::file_mtime_secs_for_db(&file).unwrap_or(0);
                let up_to_date = cached_mtimes.get(&file_key) == Some(&mtime);
                discovered_files.insert(file_key);
                if !up_to_date {
                    files_to_parse.push((provider, file, mtime));
                }
            }
        }

        let _ = cache.mark_preserved(&discovered_files);

        if files_to_parse.is_empty() {
            return Ok(());
        }

        let results: Vec<_> = files_to_parse
            .par_iter()
            .map(|(provider, file, mtime)| match provider.parse_file(file) {
                Ok(entries) => Ok((
                    provider.name(),
                    file.clone(),
                    *mtime,
                    dedup::deduplicate(entries),
                )),
                Err(e) => Err(format!("Failed to parse {}: {e}", file.display())),
            })
            .collect();

        let mut parsed = Vec::new();
        let mut parse_warning = None;
        for res in results {
            match res {
                Ok(item) => parsed.push(item),
                Err(msg) => parse_warning = Some(msg),
            }
        }
        if let Some(warning) = parse_warning {
            self.set_warning(warning);
        }

        if parsed.is_empty() {
            return Ok(());
        }

        let refs: Vec<(&str, &std::path::Path, i64, Vec<crate::types::Record>)> = parsed
            .iter_mut()
            .map(|(prov, p, m, e)| (*prov, p.as_path(), *m, std::mem::take(e)))
            .collect();

        cache.write_file_entries(&refs)?;
        Ok(())
    }

    fn check_cache_data_version_changed(&mut self) -> bool {
        if self.read_cache.is_none() {
            match cache::Cache::open_read_only_with_busy_timeout(TUI_CACHE_BUSY_TIMEOUT) {
                Ok(c) => {
                    self.read_cache = Some(c);
                    return true;
                }
                Err(_) => return false,
            }
        }
        if let Some(c) = self.read_cache.as_ref() {
            if let Ok(ver) = c.data_version() {
                return Some(ver) != self.last_data_version;
            }
        }
        self.read_cache = None;
        true
    }

    /// Re-read the cache and recompute all derived state.
    /// Returns `true` if data actually changed (new highlights or initial load).
    ///
    /// This is lightweight — it only queries SQLite and recomputes
    /// in-memory aggregations. File discovery and parsing are handled
    /// by the background watcher thread.
    fn reload_from_cache(&mut self) -> bool {
        let pricing = if self.no_cost {
            None
        } else {
            self.pricing.as_ref()
        };
        let (records, data_version) = match load_cached_records(
            &mut self.read_cache,
            pricing,
            &self.config.providers,
            self.config.timezone,
        ) {
            Ok(res) => res,
            Err(e) => {
                self.set_warning(format!("Usage cache unavailable: {e}"));
                return false;
            }
        };
        self.last_data_version = data_version;
        self.cached_records = records;
        self.rebuild_provider_options();
        self.refresh_custom_range_records(false);

        // Snapshot cards before recomputing to detect card-only changes.
        let prev_cards_tokens: Vec<u64> = self.cards.iter().map(|c| c.tokens).collect();
        #[allow(clippy::cast_possible_truncation)]
        let prev_cards_cost: Vec<i64> = self
            .cards
            .iter()
            .map(|c| (c.cost * 10_000.0) as i64)
            .collect();
        let prev_sparklines: Vec<Vec<u64>> =
            self.cards.iter().map(|c| c.sparkline.clone()).collect();

        self.recompute_cards();

        // Check if any card data changed (cost, tokens, or sparkline).
        #[allow(clippy::cast_possible_truncation)]
        let cards_dirty = self.cards.iter().enumerate().any(|(i, c)| {
            c.tokens != prev_cards_tokens[i]
                || (c.cost * 10_000.0) as i64 != prev_cards_cost[i]
                || c.sparkline != prev_sparklines[i]
        });

        // Snapshot current models before recomputing for diff
        let prev = std::mem::take(&mut self.prev_models);
        self.recompute_detail();

        // On first load, just seed prev_models — no highlights.
        if !self.initial_load_done {
            self.initial_load_done = true;
            self.prev_models = self.detail_models.clone();
            return true;
        }

        // Compute diff against previous state
        let changes = diff::diff(&prev, &self.detail_models);
        let has_changes = !changes.is_empty();
        let now = Instant::now();
        for change in &changes {
            self.highlight_map.insert(change.key.clone(), now);
        }

        // Expire old highlights
        self.highlight_map
            .retain(|_, t| t.elapsed().as_secs_f64() < HIGHLIGHT_DURATION_SECS);

        // Save current models for next diff
        self.prev_models = self.detail_models.clone();

        has_changes || cards_dirty
    }

    /// Returns `true` if any per-row highlights are still actively fading.
    /// Used by the main loop to keep redrawing during animations.
    #[must_use]
    pub fn has_active_highlights(&self) -> bool {
        self.highlight_map
            .values()
            .any(|t| t.elapsed().as_secs_f64() < HIGHLIGHT_DURATION_SECS)
    }

    /// Return the highlight intensity (0.0–1.0) for a given row key.
    /// Returns 0.0 if the row has no active highlight.
    #[must_use]
    pub fn highlight_intensity(&self, key: &RowKey) -> f64 {
        self.highlight_map.get(key).map_or(0.0, |t| {
            let elapsed = t.elapsed().as_secs_f64();
            if elapsed >= HIGHLIGHT_DURATION_SECS {
                0.0
            } else {
                1.0 - (elapsed / HIGHLIGHT_DURATION_SECS)
            }
        })
    }

    #[must_use]
    fn rendered_row_count(&self) -> usize {
        table_row_count(
            &self.detail_models,
            &self.history_summaries,
            &self.detail_sessions,
            self.show_history,
            self.show_sessions,
        )
    }

    #[allow(clippy::too_many_lines)]
    fn recompute_cards(&mut self) {
        let tz = self.config.timezone;
        let today = timestamp::today_in(tz);
        let use_cost = self.config.sparkline_metric == crate::config::SparklineMetric::Cost;
        let active = filter_records_by_providers(&self.cached_records, &self.disabled_providers);

        // Today card
        let today_records: Vec<&Record> = active
            .iter()
            .filter(|r| timestamp::date_for(r.timestamp, tz) == today)
            .collect();
        self.cards[0].cost = sum_cost(&today_records);
        self.cards[0].tokens = sum_tokens(&today_records);

        // This week card
        let week_start = Scope::Week.since_in(tz);
        let week_records: Vec<&Record> = active
            .iter()
            .filter(|r| {
                let d = timestamp::date_for(r.timestamp, tz);
                d >= week_start && d <= today
            })
            .collect();
        self.cards[1].cost = sum_cost(&week_records);
        self.cards[1].tokens = sum_tokens(&week_records);

        // Build sparkline: N-hour buckets for the week
        #[allow(clippy::cast_possible_truncation)]
        let week_bucket_hours = self.config.week_bucket_hours as u32;
        self.cards[1].sparkline =
            build_hour_sparkline(&active, week_start, week_bucket_hours, use_cost, tz);

        // This month card
        let month_start = Scope::Month.since_in(tz);
        let month_records: Vec<&Record> = active
            .iter()
            .filter(|r| {
                let d = timestamp::date_for(r.timestamp, tz);
                d >= month_start && d <= today
            })
            .collect();
        self.cards[2].cost = sum_cost(&month_records);
        self.cards[2].tokens = sum_tokens(&month_records);

        // Build sparkline: N-day buckets for the month
        #[allow(clippy::cast_possible_truncation)]
        let month_bucket_days = self.config.month_bucket_days as u32;
        self.cards[2].sparkline =
            build_day_sparkline(&active, month_start, month_bucket_days, use_cost, tz);

        // Today sparkline: N-minute buckets
        #[allow(clippy::cast_possible_truncation)]
        let today_bucket_mins = self.config.today_bucket_mins as u32;
        self.cards[0].sparkline = build_minute_sparkline(&active, today_bucket_mins, use_cost, tz);

        // All Time card: base (historical) + current window.
        // Skip merging stale historical base whenever `all_time_base_dirty` is set.
        let window_cost: f64 = active.iter().map(|r| r.cost_usd.unwrap_or(0.0)).sum();
        let window_tokens: u64 = active
            .iter()
            .map(super::super::types::Record::total_tokens)
            .sum();
        let include_base =
            !self.all_time_base_dirty && (self.disabled_providers.is_empty() || self.cache_enabled);
        let (base_cost, base_tokens) = if include_base {
            (self.all_time_base_cost, self.all_time_base_tokens)
        } else if !self.all_time_base_dirty && !self.all_time_base_models.is_empty() {
            // In-memory test fallback: derive filtered base totals from base models.
            let cost = self
                .all_time_base_models
                .iter()
                .filter(|m| m.provider.is_empty() || self.provider_enabled(&m.provider))
                .map(|m| m.cost_usd)
                .sum();
            let tokens = self
                .all_time_base_models
                .iter()
                .filter(|m| m.provider.is_empty() || self.provider_enabled(&m.provider))
                .map(super::super::types::ModelUsage::total_tokens)
                .sum();
            (cost, tokens)
        } else {
            (0.0, 0)
        };
        let base_sparkline: &[u64] = if include_base {
            &self.all_time_base_sparkline
        } else {
            &[]
        };
        let base_start_week = if include_base {
            self.all_time_base_start_week
        } else {
            None
        };
        self.cards[3].cost = base_cost + window_cost;
        self.cards[3].tokens = base_tokens + window_tokens;
        self.cards[3].sparkline =
            merge_weekly_sparklines(base_sparkline, base_start_week, &active, use_cost, tz);

        // Compute period-over-period comparisons for Today, This Week, and This Month.
        // All Time has no prior period.
        for scope in Scope::ALL {
            let idx = scope.card_index();
            self.cards[idx].comparison = previous_period_range(scope, today).map(|(ps, pu)| {
                let prev_records: Vec<&Record> = active
                    .iter()
                    .filter(|r| {
                        let d = timestamp::date_for(r.timestamp, tz);
                        d >= ps && d <= pu
                    })
                    .collect();
                CardComparison::compute(
                    self.cards[idx].cost,
                    self.cards[idx].tokens,
                    sum_cost(&prev_records),
                    sum_tokens(&prev_records),
                )
            });
        }

        // Compute trends from sparkline data
        for card in &mut self.cards {
            card.trend = compute_trend(&card.sparkline);
        }

        let window_first = active
            .iter()
            .map(|r| timestamp::date_for(r.timestamp, tz))
            .min();
        let base_first = if include_base {
            self.all_time_base_first_date
        } else {
            None
        };
        let earliest = match (base_first, window_first) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.all_time_elapsed_days = earliest.map_or(1, |d| {
            u32::try_from((today - d).num_days().max(0) + 1).unwrap_or(1)
        });

        let (rate, pace) = self.compute_live_pacemaker();
        self.burn_rate = rate;
        self.today_active_pace = pace;
    }

    /// Resolve the time-horizon cost scale for `scope`.
    #[must_use]
    pub fn cost_scale_for(&self, scope: Scope) -> crate::render::CostScale {
        match scope {
            Scope::Today => crate::render::CostScale::Daily {
                budget: self.config.budget.daily,
            },
            Scope::Week => crate::render::CostScale::Weekly {
                budget: self.config.budget.weekly,
            },
            Scope::Month => crate::render::CostScale::Monthly {
                budget: self.config.budget.monthly,
            },
            Scope::AllTime => crate::render::CostScale::AllTime {
                elapsed_days: self.all_time_elapsed_days,
                daily_budget: self.config.budget.daily,
            },
        }
    }

    #[allow(clippy::too_many_lines)]
    /// Reset view state when scope/filter/sort/group-by changes.
    /// Clears highlights and scroll, then recomputes the detail table.
    fn reset_view_state(&mut self) {
        self.scroll_offset = 0;
        self.prev_models.clear();
        self.highlight_map.clear();
        self.recompute_detail();
    }

    #[allow(clippy::too_many_lines)]
    fn recompute_detail(&mut self) {
        let tz = self.config.timezone;
        let today = timestamp::today_in(tz);
        let source_slice: &[Record] = self
            .custom_range_records
            .as_deref()
            .unwrap_or(&self.cached_records);

        let (since, until, include_all_time_base) = match &self.custom_range {
            Some(range) => (range.since, Some(range.until), range.is_all_time()),
            None => (self.scope.since_in(tz), None, self.scope == Scope::AllTime),
        };

        let filtered: Vec<&Record> = source_slice
            .iter()
            .filter(|r| {
                if !self.provider_enabled(r.provider.as_ref()) {
                    return false;
                }
                let d = timestamp::date_for(r.timestamp, tz);
                d >= since && until.is_none_or(|u| d <= u)
            })
            .collect();

        // Aggregate into model-level breakdown for the selected scope or custom range
        let summaries = rollup::aggregate_daily_refs_in(&filtered, tz);
        let window_models = aggregate_summaries_to_models(&summaries, self.group_by);

        // For All Time, merge historical base models with current window unless dirty.
        let use_base = include_all_time_base && !self.all_time_base_dirty;
        let mut models = if use_base {
            if self.cache_enabled || self.disabled_providers.is_empty() {
                merge_model_usages(&self.all_time_base_models, &window_models)
            } else {
                let filtered_base: Vec<ModelUsage> = self
                    .all_time_base_models
                    .iter()
                    .filter(|m| m.provider.is_empty() || self.provider_enabled(&m.provider))
                    .cloned()
                    .collect();
                merge_model_usages(&filtered_base, &window_models)
            }
        } else {
            window_models
        };

        // Apply provider/model filter if set
        let filter_lower =
            (!self.applied_filter.is_empty()).then(|| self.applied_filter.to_lowercase());
        if let Some(ref fl) = filter_lower {
            models.retain(|m| matches_model_filter(m, fl));
        }

        // Apply current sort order (stable sort to prevent shuffling of equal rows)
        // Always use model name as tiebreaker for deterministic ordering.
        sort_models(&mut models, self.sort_order);

        self.detail_total_cost = models.iter().map(|m| m.cost_usd).sum();
        self.detail_total_tokens = models
            .iter()
            .map(super::super::types::ModelUsage::total_tokens)
            .sum();
        self.detail_total_requests = models.iter().map(|m| m.request_count).sum();
        self.detail_total_input = models.iter().map(|m| m.input_tokens).sum();
        self.detail_total_output = models.iter().map(|m| m.output_tokens).sum();
        self.detail_total_cache_read = models.iter().map(|m| m.cache_read_tokens).sum();
        self.detail_total_cache_write = models.iter().map(|m| m.cache_creation_tokens).sum();
        self.detail_total_thinking = models.iter().map(|m| m.thinking_tokens).sum();
        self.detail_models = models;

        // Compute previous-period per-model comparison map for the active scope/range
        self.prev_model_costs.clear();
        self.prev_model_tokens.clear();
        let prev_range = match &self.custom_range {
            Some(range) => previous_custom_range(range),
            None => previous_period_range(self.scope, today),
        };
        if let Some((prev_since, prev_until)) = prev_range {
            let prev_filtered: Vec<&Record> = source_slice
                .iter()
                .filter(|r| {
                    if !self.provider_enabled(r.provider.as_ref()) {
                        return false;
                    }
                    let d = timestamp::date_for(r.timestamp, tz);
                    d >= prev_since && d <= prev_until
                })
                .collect();
            let prev_summaries = rollup::aggregate_daily_refs_in(&prev_filtered, tz);
            let mut prev_models = aggregate_summaries_to_models(&prev_summaries, self.group_by);
            if let Some(ref fl) = filter_lower {
                prev_models.retain(|m| matches_model_filter(m, fl));
            }
            let prev_total_cost: f64 = prev_models.iter().map(|m| m.cost_usd).sum();
            let prev_total_tokens: u64 = prev_models
                .iter()
                .map(super::super::types::ModelUsage::total_tokens)
                .sum();
            for mu in &prev_models {
                let key = model_compare_key(mu, self.group_by);
                *self.prev_model_costs.entry(key.clone()).or_insert(0.0) += mu.cost_usd;
                *self.prev_model_tokens.entry(key).or_insert(0) += mu.total_tokens();
            }
            self.detail_prev_total_cost = Some(prev_total_cost);
            self.detail_prev_total_tokens = Some(prev_total_tokens);
        } else {
            self.detail_prev_total_cost = None;
            self.detail_prev_total_tokens = None;
        }

        // Historical summaries for the history view
        if self.show_history {
            self.history_summaries = if use_base {
                let window_weekly = rollup::aggregate_weekly_refs_in(&filtered, tz);
                merge_period_summaries(&self.all_time_base_weekly, &window_weekly)
            } else if self.history_uses_weekly() {
                rollup::aggregate_weekly_refs_in(&filtered, tz)
            } else {
                summaries
            };

            // Regroup, filter, and sort models within each period based on current settings
            for summary in &mut self.history_summaries {
                summary.models = rollup::aggregate_summaries_to_models(
                    std::slice::from_ref(summary),
                    self.group_by,
                );
                if let Some(ref fl) = filter_lower {
                    summary.models.retain(|m| matches_model_filter(m, fl));
                    recompute_summary_totals(summary);
                }
                sort_models(&mut summary.models, self.sort_order);
            }
            if filter_lower.is_some() {
                self.history_summaries.retain(|s| !s.models.is_empty());
            }

            // Sort dates descending so newest periods appear at the top
            self.history_summaries
                .sort_by_key(|summary| std::cmp::Reverse(summary.date));
        } else {
            self.history_summaries.clear();
        }

        if self.show_sessions {
            let mut sessions = rollup::aggregate_by_session_refs_in(&filtered, tz);
            if let Some(ref fl) = filter_lower {
                sessions.retain(|s| matches_session_filter(s, fl));
            }
            sort_sessions(&mut sessions, self.sort_order);

            self.detail_total_cost = sessions.iter().map(|s| s.cost).sum();
            self.detail_total_tokens = sessions.iter().map(|s| s.total_tokens).sum();
            self.detail_total_requests = 0;
            self.detail_total_input = sessions.iter().map(|s| s.input_tokens).sum();
            self.detail_total_output = sessions.iter().map(|s| s.output_tokens).sum();
            self.detail_total_cache_read = sessions.iter().map(|s| s.cache_read_tokens).sum();
            self.detail_total_cache_write = sessions.iter().map(|s| s.cache_creation_tokens).sum();
            self.detail_total_thinking = sessions.iter().map(|s| s.thinking_tokens).sum();
            self.detail_sessions = sessions;
        } else {
            self.detail_sessions.clear();
        }
    }

    fn refresh_active_visual(&mut self) {
        match self.fullscreen {
            FullscreenView::None => {}
            FullscreenView::Heatmap => self.recompute_heatmap(),
            FullscreenView::SpikeChart => self.recompute_spike_chart(),
        }
        self.dirty |= self.fullscreen != FullscreenView::None;
    }

    fn recompute_heatmap(&mut self) {
        let tz = self.config.timezone;
        let since = timestamp::today_in(tz) - Duration::days(365);
        let (sql_since, sql_until) = sqlite_date_bounds(Some(since), None, tz);
        match cache::Cache::open_read_only_with_busy_timeout(TUI_CACHE_BUSY_TIMEOUT).and_then(
            |cache| cache.load_entries_filtered(sql_since, sql_until, &self.config.providers),
        ) {
            Ok(mut records) => {
                records.retain(|r| {
                    timestamp::date_for(r.timestamp, tz) >= since
                        && self.provider_enabled(r.provider.as_ref())
                });
                self.heatmap_data = heatmap::build_heatmap_data_in(&records, tz);
            }
            Err(error) => {
                self.heatmap_data.clear();
                self.last_warning = Some((
                    format!("Contribution history unavailable: {error}"),
                    Instant::now(),
                ));
            }
        }
    }

    fn recompute_spike_chart(&mut self) {
        let now = Utc::now();
        let start = timestamp::start_of_day_in(now, self.config.timezone);
        let active = filter_records_by_providers(&self.cached_records, &self.disabled_providers);
        self.spike_data = Some(spike_chart::build_spike_data(&active, start, now, 5 * 60));
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────

fn filter_records_by_providers<'a>(
    records: &'a [Record],
    disabled: &BTreeSet<String>,
) -> Cow<'a, [Record]> {
    if disabled.is_empty() {
        Cow::Borrowed(records)
    } else {
        Cow::Owned(
            records
                .iter()
                .filter(|r| !disabled.contains(r.provider.as_ref()))
                .cloned()
                .collect(),
        )
    }
}

fn matches_model_filter(m: &ModelUsage, filter_lower: &str) -> bool {
    m.model.to_lowercase().contains(filter_lower)
        || m.provider.to_lowercase().contains(filter_lower)
        || crate::display::infer_api_provider(m.effective_raw_model())
            .to_lowercase()
            .contains(filter_lower)
}

fn matches_session_filter(s: &SessionSummary, filter_lower: &str) -> bool {
    s.session_id.to_lowercase().contains(filter_lower)
        || s.client.to_lowercase().contains(filter_lower)
        || crate::display::display_client(&s.client)
            .to_lowercase()
            .contains(filter_lower)
        || s.dominant_model.to_lowercase().contains(filter_lower)
        || crate::display::display_model(&s.dominant_model)
            .to_lowercase()
            .contains(filter_lower)
}

fn sort_sessions(sessions: &mut [SessionSummary], order: SortOrder) {
    match order {
        SortOrder::CostDesc => {
            sessions.sort_by(|a, b| {
                b.cost
                    .total_cmp(&a.cost)
                    .then_with(|| b.total_tokens.cmp(&a.total_tokens))
                    .then_with(|| a.session_id.cmp(&b.session_id))
            });
        }
        SortOrder::TokensDesc => {
            sessions.sort_by(|a, b| {
                b.total_tokens
                    .cmp(&a.total_tokens)
                    .then_with(|| a.session_id.cmp(&b.session_id))
            });
        }
        SortOrder::NameAsc => {
            sessions.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        }
        SortOrder::RequestsDesc => {
            sessions.sort_by(|a, b| {
                b.date
                    .cmp(&a.date)
                    .then_with(|| b.cost.total_cmp(&a.cost))
                    .then_with(|| a.session_id.cmp(&b.session_id))
            });
        }
    }
}

fn recompute_summary_totals(summary: &mut PeriodSummary) {
    summary.total_input = summary.models.iter().map(|m| m.input_tokens).sum();
    summary.total_output = summary.models.iter().map(|m| m.output_tokens).sum();
    summary.total_thinking = summary.models.iter().map(|m| m.thinking_tokens).sum();
    summary.total_cost = summary.models.iter().map(|m| m.cost_usd).sum();
    summary.total_requests = summary.models.iter().map(|m| m.request_count).sum();
}

/// Merge two sets of period summaries (e.g. historical All Time base + current
/// in-memory window), combining any overlapping boundary period.
fn merge_period_summaries(base: &[PeriodSummary], recent: &[PeriodSummary]) -> Vec<PeriodSummary> {
    let mut by_date: std::collections::BTreeMap<NaiveDate, PeriodSummary> =
        std::collections::BTreeMap::new();
    for s in base.iter().chain(recent.iter()) {
        by_date
            .entry(s.date)
            .and_modify(|existing| {
                existing.models = merge_model_usages(&existing.models, &s.models);
                recompute_summary_totals(existing);
            })
            .or_insert_with(|| s.clone());
    }
    by_date.into_values().collect()
}

fn sort_models(models: &mut [ModelUsage], order: SortOrder) {
    match order {
        SortOrder::CostDesc => {
            models.sort_by(|a, b| {
                b.cost_usd
                    .total_cmp(&a.cost_usd)
                    .then_with(|| a.model.cmp(&b.model))
            });
        }
        SortOrder::TokensDesc => {
            models.sort_by(|a, b| {
                let ta = a.total_tokens();
                let tb = b.total_tokens();
                tb.cmp(&ta).then_with(|| a.model.cmp(&b.model))
            });
        }
        SortOrder::NameAsc => {
            models.sort_by(|a, b| a.model.cmp(&b.model));
        }
        SortOrder::RequestsDesc => {
            models.sort_by(|a, b| {
                b.request_count
                    .cmp(&a.request_count)
                    .then_with(|| a.model.cmp(&b.model))
            });
        }
    }
}

// ── Data loading ──────────────────────────────────────────────────────────

fn load_cached_records(
    read_cache: &mut Option<cache::Cache>,
    pricing: Option<&cost::PricingEngine>,
    providers: &[String],
    tz: crate::config::TimezoneMode,
) -> crate::error::Result<(Vec<Record>, Option<i64>)> {
    if read_cache.is_none() {
        *read_cache = Some(cache::Cache::open_read_only_with_busy_timeout(
            TUI_CACHE_BUSY_TIMEOUT,
        )?);
    }

    if let Some(c) = read_cache.as_ref() {
        if let Ok(entries) = load_records_from_cache(c, pricing, providers, tz) {
            let ver = c.data_version().ok();
            return Ok((entries, ver));
        }
    }

    // Reopen once in case the database file was recreated externally.
    *read_cache = None;
    let c = cache::Cache::open_read_only_with_busy_timeout(TUI_CACHE_BUSY_TIMEOUT)?;
    let entries = load_records_from_cache(&c, pricing, providers, tz)?;
    let ver = c.data_version().ok();
    *read_cache = Some(c);
    Ok((entries, ver))
}

#[must_use]
fn in_memory_window_start(tz: crate::config::TimezoneMode) -> NaiveDate {
    date_range::previous_month_start(Scope::Month.since_in(tz))
}

fn load_records_from_cache(
    c: &cache::Cache,
    pricing: Option<&cost::PricingEngine>,
    providers: &[String],
    tz: crate::config::TimezoneMode,
) -> crate::error::Result<Vec<Record>> {
    // Load the current month plus the complete previous month so period-over-period
    // card comparisons and recent custom ranges work purely in memory.
    let cutoff = in_memory_window_start(tz);
    let (sql_since, sql_until) = sqlite_date_bounds(Some(cutoff), None, tz);
    let mut entries = c.load_entries_filtered(sql_since, sql_until, providers)?;
    // Enforce exact local/UTC cutoff partition so boundary records match
    // `compute_all_time_base` (`date_for < cutoff`) with zero drops or double-counts.
    entries.retain(|r| timestamp::date_for(r.timestamp, tz) >= cutoff);

    // Apply pricing from pre-loaded engine (no disk I/O here).
    if let Some(engine) = pricing {
        engine.apply_costs(&mut entries);
    }

    // Dedup is handled inside load_entries_filtered.
    entries.sort_by_key(|e| e.timestamp);
    Ok(entries)
}

fn table_row_count(
    detail_models: &[ModelUsage],
    history_summaries: &[PeriodSummary],
    detail_sessions: &[SessionSummary],
    show_history: bool,
    show_sessions: bool,
) -> usize {
    let data_rows = if show_sessions && !detail_sessions.is_empty() {
        detail_sessions.len()
    } else if show_history && !history_summaries.is_empty() {
        history_summaries
            .iter()
            .map(|summary| 1usize.saturating_add(summary.models.len()))
            .sum()
    } else {
        detail_models.len()
    };
    data_rows.saturating_add(1)
}

#[cfg(test)]
impl App {
    /// Construct an isolated in-memory `App` seeded with synthetic records for unit and render tests.
    #[must_use]
    pub(crate) fn from_records_for_test(
        config: Config,
        scope: Scope,
        mut records: Vec<Record>,
    ) -> Self {
        records.sort_by_key(|r| r.timestamp);
        let mut app = Self {
            scope,
            group_by: GroupBy::ModelClient,
            show_history: false,
            show_sessions: false,
            cards: [
                CardData::new("Today"),
                CardData::new("This Week"),
                CardData::new("This Month"),
                CardData::new("All Time"),
            ],
            burn_rate: pacemaker::BurnRate::default(),
            today_active_pace: pacemaker::BurnRate::default(),
            card_visibility: SummaryCardVisibility::default(),
            detail_models: Vec::new(),
            detail_total_cost: 0.0,
            detail_total_tokens: 0,
            detail_total_requests: 0,
            detail_total_input: 0,
            detail_total_output: 0,
            detail_total_cache_read: 0,
            detail_total_cache_write: 0,
            detail_total_thinking: 0,
            history_summaries: Vec::new(),
            detail_sessions: Vec::new(),
            scroll_offset: 0,
            should_quit: false,
            show_help: false,
            filter_active: false,
            filter_text: String::new(),
            applied_filter: String::new(),
            sort_order: SortOrder::CostDesc,
            highlight_map: HashMap::new(),
            hovered: None,
            last_warning: None,
            fullscreen: FullscreenView::None,
            heatmap_data: Vec::new(),
            spike_data: None,
            show_settings: false,
            config_only: false,
            settings_state: SettingsState::new(&config),
            disabled_providers: BTreeSet::new(),
            cached_provider_options: Vec::new(),
            show_provider_filter: false,
            provider_filter_state: ProviderFilterState::default(),
            show_compare: false,
            prev_model_costs: HashMap::new(),
            prev_model_tokens: HashMap::new(),
            detail_prev_total_cost: None,
            detail_prev_total_tokens: None,
            custom_range: None,
            show_date_range: false,
            date_range_state: DateRangeState::default(),
            custom_range_records: None,
            custom_range_loaded_bounds: None,
            cache_enabled: false,
            dirty: false,
            no_cost: config.no_cost,
            last_today: timestamp::today_in(config.timezone),
            config,
            pricing: None,
            registry: SourceSet::new(),
            cached_records: records,
            prev_models: Vec::new(),
            initial_load_done: true,
            all_time_base_cost: 0.0,
            all_time_base_tokens: 0,
            all_time_base_sparkline: Vec::new(),
            all_time_base_start_week: None,
            all_time_base_models: Vec::new(),
            all_time_base_provider_stats: Vec::new(),
            all_time_base_weekly: Vec::new(),
            all_time_base_first_date: None,
            all_time_base_dirty: false,
            all_time_elapsed_days: 1,
            read_cache: None,
            last_data_version: None,
        };
        app.rebuild_provider_options();
        app.recompute_cards();
        app.recompute_detail();
        app
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(model_count: usize) -> PeriodSummary {
        PeriodSummary {
            date: NaiveDate::from_ymd_opt(2026, 1, 1).expect("valid date"),
            label: "period".to_string(),
            models: vec![ModelUsage::default(); model_count],
            total_input: 0,
            total_output: 0,
            total_thinking: 0,
            total_cost: 0.0,
            total_requests: 0,
        }
    }

    #[test]
    fn table_row_count_includes_history_headers_models_and_total() {
        let history = vec![summary(2), summary(3)];
        assert_eq!(table_row_count(&[], &history, &[], true, false), 8);
    }

    #[test]
    fn table_row_count_uses_detail_rows_outside_history_mode() {
        let details = vec![ModelUsage::default(); 4];
        let history = vec![summary(2)];
        assert_eq!(table_row_count(&details, &history, &[], false, false), 5);
    }

    #[test]
    fn table_row_count_uses_session_rows_in_sessions_mode() {
        let details = vec![ModelUsage::default(); 4];
        let sessions = vec![
            SessionSummary {
                session_id: "s1".to_string(),
                date: NaiveDate::from_ymd_opt(2026, 6, 1).expect("valid date"),
                client: "claude-code".to_string(),
                dominant_model: "claude-sonnet-4-6".to_string(),
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                thinking_tokens: 0,
                total_tokens: 15,
                cost: 0.01,
            },
            SessionSummary {
                session_id: "s2".to_string(),
                date: NaiveDate::from_ymd_opt(2026, 6, 2).expect("valid date"),
                client: "codex".to_string(),
                dominant_model: "gpt-5".to_string(),
                input_tokens: 20,
                output_tokens: 10,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                thinking_tokens: 0,
                total_tokens: 30,
                cost: 0.02,
            },
        ];
        assert_eq!(table_row_count(&details, &[], &sessions, false, true), 3);

        let mut sorted = sessions;
        sort_sessions(&mut sorted, SortOrder::CostDesc);
        assert_eq!(sorted[0].session_id, "s2");
        assert!(matches_session_filter(&sorted[0], "codex"));
        assert!(!matches_session_filter(&sorted[0], "claude"));
    }

    #[test]
    fn summary_cards_start_visible_and_toggle_independently() {
        let mut visibility = SummaryCardVisibility::default();
        assert_eq!(visibility.visible_count(), 4);
        assert!(Scope::ALL
            .into_iter()
            .all(|scope| visibility.is_visible(scope)));

        visibility.toggle(Scope::Week);
        visibility.toggle(Scope::AllTime);

        assert!(visibility.is_visible(Scope::Today));
        assert!(!visibility.is_visible(Scope::Week));
        assert!(visibility.is_visible(Scope::Month));
        assert!(!visibility.is_visible(Scope::AllTime));
        assert_eq!(visibility.visible_count(), 2);

        visibility.toggle(Scope::Week);
        assert!(visibility.is_visible(Scope::Week));
        assert_eq!(visibility.visible_count(), 3);
    }

    #[test]
    fn all_summary_cards_can_be_hidden() {
        let mut visibility = SummaryCardVisibility::default();
        for scope in Scope::ALL {
            visibility.toggle(scope);
        }

        assert!(!visibility.any_visible());
        assert_eq!(visibility.visible_count(), 0);
    }

    #[test]
    fn only_uppercase_scope_keys_toggle_cards() {
        assert_eq!(Scope::from_card_toggle_key('T'), Some(Scope::Today));
        assert_eq!(Scope::from_card_toggle_key('W'), Some(Scope::Week));
        assert_eq!(Scope::from_card_toggle_key('M'), Some(Scope::Month));
        assert_eq!(Scope::from_card_toggle_key('A'), Some(Scope::AllTime));
        assert_eq!(Scope::from_card_toggle_key('t'), None);
        assert_eq!(Scope::from_card_toggle_key('w'), None);
        assert_eq!(Scope::from_card_toggle_key('x'), None);
    }

    #[test]
    fn merge_period_summaries_combines_boundary_week_and_keeps_older_weeks() {
        let old_week = PeriodSummary {
            date: NaiveDate::from_ymd_opt(2026, 1, 5).expect("valid date"),
            label: "2026-W02".to_string(),
            models: vec![ModelUsage {
                model: "m1".to_string(),
                provider: "codex".to_string(),
                input_tokens: 100,
                request_count: 1,
                ..Default::default()
            }],
            total_input: 100,
            total_output: 0,
            total_thinking: 0,
            total_cost: 0.5,
            total_requests: 1,
        };
        let boundary_base = PeriodSummary {
            date: NaiveDate::from_ymd_opt(2026, 2, 2).expect("valid date"),
            label: "2026-W06".to_string(),
            models: vec![ModelUsage {
                model: "m1".to_string(),
                provider: "codex".to_string(),
                input_tokens: 200,
                request_count: 2,
                ..Default::default()
            }],
            total_input: 200,
            total_output: 0,
            total_thinking: 0,
            total_cost: 1.0,
            total_requests: 2,
        };
        let boundary_recent = PeriodSummary {
            date: NaiveDate::from_ymd_opt(2026, 2, 2).expect("valid date"),
            label: "2026-W06".to_string(),
            models: vec![ModelUsage {
                model: "m1".to_string(),
                provider: "codex".to_string(),
                input_tokens: 300,
                request_count: 3,
                ..Default::default()
            }],
            total_input: 300,
            total_output: 0,
            total_thinking: 0,
            total_cost: 1.5,
            total_requests: 3,
        };

        let merged = merge_period_summaries(&[old_week, boundary_base], &[boundary_recent]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].total_input, 100);
        assert_eq!(merged[1].total_input, 500);
        assert_eq!(merged[1].total_requests, 5);
    }

    #[test]
    fn matches_model_filter_checks_model_provider_and_inferred_api() {
        let mu = ModelUsage {
            model: "gemini-4-hydrogen".to_string(),
            raw_model: "gemini-4-hydrogen".to_string(),
            provider: "antigravity".to_string(),
            ..Default::default()
        };
        assert!(matches_model_filter(&mu, "hydrogen"));
        assert!(matches_model_filter(&mu, "antigravity"));
        assert!(matches_model_filter(&mu, "google"));
        assert!(!matches_model_filter(&mu, "codex"));
    }

    #[test]
    fn apply_saved_config_refreshes_sparklines_and_burn_rate() {
        let mut cfg = Config {
            today_bucket_mins: 10,
            ..Default::default()
        };
        let now = Utc::now();
        let rec = Record {
            timestamp: now - Duration::minutes(5),
            provider: std::borrow::Cow::Borrowed("claude-code"),
            model: Some("claude-sonnet-4-6".to_string()),
            input_tokens: 120,
            output_tokens: 30,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(0.5),
            message_id: None,
            request_id: None,
            session_id: Some("sess-1".to_string()),
        };

        let mut app = App::from_records_for_test(cfg.clone(), Scope::Today, vec![rec]);
        app.dirty = false;

        cfg.today_bucket_mins = 60;
        app.settings_state.draft = cfg;
        let old = app.config.clone();
        app.apply_saved_config(&old, false);

        assert!(app.dirty);
        assert_eq!(app.config.today_bucket_mins, 60);
        assert_eq!(app.detail_total_tokens, 150);
        assert!(app.burn_rate.is_active());
        assert_eq!(app.cards[0].sparkline.iter().sum::<u64>(), 150);
        assert_eq!(app.all_time_elapsed_days, 1);
        assert_eq!(
            app.cost_scale_for(Scope::AllTime),
            crate::render::CostScale::AllTime {
                elapsed_days: 1,
                daily_budget: None,
            }
        );
    }

    fn key_event(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, crossterm::event::KeyModifiers::NONE)
    }

    fn record_at(
        ts: chrono::DateTime<Utc>,
        provider: &'static str,
        model: &str,
        tokens: u64,
        cost: f64,
        session: &str,
    ) -> Record {
        Record {
            timestamp: ts,
            provider: Cow::Borrowed(provider),
            model: Some(model.to_string()),
            input_tokens: tokens,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(cost),
            message_id: None,
            request_id: None,
            session_id: Some(session.to_string()),
        }
    }

    fn render_dashboard_text(app: &App, width: u16, height: u16) -> String {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| dashboard::render(frame, app))
            .expect("render dashboard");
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn provider_filter_modal_toggles_subset_all_none_and_updates_all_views() {
        let now = Utc::now();
        let records = vec![
            record_at(
                now - Duration::minutes(5),
                "claude-code",
                "claude-sonnet-4-6",
                1_000,
                4.0,
                "s-claude",
            ),
            record_at(
                now - Duration::minutes(3),
                "codex",
                "gpt-5",
                500,
                1.5,
                "s-codex",
            ),
        ];
        let mut app = App::from_records_for_test(Config::default(), Scope::Today, records);
        assert_eq!(app.provider_filter_badge(), None);
        assert!((app.cards[0].cost - 5.5).abs() < 1e-9);
        assert_eq!(app.detail_models.len(), 2);

        // Press 'p' to open provider filter modal
        assert!(app.handle_key(key_event(KeyCode::Char('p'))));
        assert!(app.show_provider_filter);
        assert_eq!(app.provider_filter_state.selected, 0);

        // Options sorted by cost desc: [claude-code ($4.00), codex ($1.50)]
        // Press Space to uncheck claude-code -> only codex remains
        assert!(app.handle_key(key_event(KeyCode::Char(' '))));
        assert_eq!(app.provider_filter_badge().as_deref(), Some("prov:1/2"));
        assert!((app.cards[0].cost - 1.5).abs() < 1e-9);
        assert_eq!(app.detail_total_tokens, 500);
        assert_eq!(app.detail_models.len(), 1);
        assert_eq!(app.detail_models[0].provider, "codex");

        // Verify sessions, history, and spike chart all respect disabled_providers
        app.show_sessions = true;
        app.recompute_detail();
        assert_eq!(app.detail_sessions.len(), 1);
        assert_eq!(app.detail_sessions[0].client, "Codex CLI");

        app.show_sessions = false;
        app.show_history = true;
        app.recompute_detail();
        assert_eq!(app.history_summaries.len(), 1);
        assert_eq!(app.history_summaries[0].models.len(), 1);
        assert_eq!(app.history_summaries[0].models[0].provider, "codex");

        app.recompute_spike_chart();
        let spike_total: u64 = app
            .spike_data
            .as_ref()
            .expect("spike data")
            .buckets
            .iter()
            .map(spike_chart::SpikeBucket::total_tokens)
            .sum();
        assert_eq!(spike_total, 500);

        // Press 'a' while subset is active -> restores all providers (empty denylist)
        assert!(app.handle_key(key_event(KeyCode::Char('a'))));
        assert!(app.disabled_providers.is_empty());
        assert_eq!(app.provider_filter_badge(), None);
        assert!((app.cards[0].cost - 5.5).abs() < 1e-9);

        // Press 'a' while all enabled -> disables all known providers
        assert!(app.handle_key(key_event(KeyCode::Char('a'))));
        assert_eq!(app.provider_filter_badge().as_deref(), Some("prov:0/2"));
        assert!(app.all_providers_disabled());
        assert!((app.cards[0].cost - 0.0).abs() < 1e-9);
        assert!(!app.burn_rate.is_active());

        // Move down & re-enable codex, then close with Esc
        assert!(app.handle_key(key_event(KeyCode::Char('j'))));
        assert_eq!(app.provider_filter_state.selected, 1);
        assert!(app.handle_key(key_event(KeyCode::Enter)));
        assert_eq!(app.provider_filter_badge().as_deref(), Some("prov:1/2"));
        assert!(app.handle_key(key_event(KeyCode::Esc)));
        assert!(!app.show_provider_filter);
    }

    #[test]
    fn compare_mode_computes_deltas_and_renders_cards_and_table() {
        let cfg = Config {
            timezone: crate::config::TimezoneMode::Utc,
            ..Default::default()
        };
        let today = timestamp::today_in(cfg.timezone);
        let today_ts = today.and_hms_opt(12, 0, 0).expect("valid time").and_utc();
        let yest_ts = (today - Duration::days(1))
            .and_hms_opt(12, 0, 0)
            .expect("valid time")
            .and_utc();

        let records = vec![
            // Yesterday: sonnet $10.00
            record_at(
                yest_ts,
                "claude-code",
                "claude-sonnet-4-6",
                10_000,
                10.0,
                "s1",
            ),
            // Today: sonnet $15.00 (+50%), gpt-5 $3.00 (new!)
            record_at(
                today_ts,
                "claude-code",
                "claude-sonnet-4-6",
                15_000,
                15.0,
                "s2",
            ),
            record_at(today_ts, "codex", "gpt-5", 5_000, 3.0, "s3"),
        ];
        let mut app = App::from_records_for_test(cfg, Scope::Today, records);

        // Card 0 (Today): $18.00 vs Yesterday $10.00 => +80%, +$8.00
        let today_cmp = app.cards[0].comparison.expect("today comparison");
        assert!((today_cmp.prev_cost - 10.0).abs() < 1e-9);
        assert!((today_cmp.cost_delta_usd - 8.0).abs() < 1e-9);
        assert!((today_cmp.cost_delta_pct.expect("pct") - 80.0).abs() < 1e-6);
        // Card 3 (All Time): no prior period
        assert!(app.cards[3].comparison.is_none());

        // Toggle Compare mode with 'D'
        assert!(app.handle_key(key_event(KeyCode::Char('D'))));
        assert!(app.show_compare);

        let rendered = render_dashboard_text(&app, 120, 32);
        assert!(rendered.contains("Today · vs Yesterday"), "{rendered}");
        assert!(rendered.contains("+80% (+$8.00)"), "{rendered}");
        assert!(rendered.contains("Δ%"), "{rendered}");
        assert!(rendered.contains("+50%"), "{rendered}");
        assert!(rendered.contains("new"), "{rendered}");
        assert!(rendered.contains("compare:on"), "{rendered}");
    }

    #[test]
    fn previous_period_range_covers_yesterday_week_td_month_td_and_all_time() {
        let date = NaiveDate::from_ymd_opt(2026, 4, 15).expect("valid date"); // Wednesday (3 days into week, 15 days into month)
        assert_eq!(
            previous_period_range(Scope::Today, date),
            Some((
                NaiveDate::from_ymd_opt(2026, 4, 14).unwrap(),
                NaiveDate::from_ymd_opt(2026, 4, 14).unwrap()
            ))
        );
        // Week of 2026-04-15 starts Mon 2026-04-13 (Mon..Wed = 3 days) -> Last week TD is Mon 2026-04-06 .. Wed 2026-04-08
        assert_eq!(
            previous_period_range(Scope::Week, date),
            Some((
                NaiveDate::from_ymd_opt(2026, 4, 6).unwrap(),
                NaiveDate::from_ymd_opt(2026, 4, 8).unwrap()
            ))
        );
        // April 1..15 (15 days) -> March 1..15 (15 days elapsed-to-date)
        assert_eq!(
            previous_period_range(Scope::Month, date),
            Some((
                NaiveDate::from_ymd_opt(2026, 3, 1).unwrap(),
                NaiveDate::from_ymd_opt(2026, 3, 15).unwrap()
            ))
        );
        assert_eq!(previous_period_range(Scope::AllTime, date), None);
    }

    #[test]
    fn custom_date_range_modal_filters_detail_and_clears_on_scope_or_reset() {
        let cfg = Config {
            timezone: crate::config::TimezoneMode::Utc,
            ..Default::default()
        };
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 1)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap()
            .and_utc();
        let d5 = NaiveDate::from_ymd_opt(2026, 12, 5)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap()
            .and_utc();
        let d20 = NaiveDate::from_ymd_opt(2026, 12, 20)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap()
            .and_utc();

        let records = vec![
            record_at(d1, "claude-code", "claude-sonnet-4-6", 1_000, 1.0, "s1"),
            record_at(d5, "codex", "gpt-5", 2_000, 2.0, "s2"),
            record_at(d20, "gemini", "gemini-2.5-pro", 3_000, 3.0, "s3"),
        ];
        let mut app = App::from_records_for_test(cfg, Scope::Today, records);

        // Open Date Range modal via 'd'
        assert!(app.handle_key(key_event(KeyCode::Char('d'))));
        assert!(app.show_date_range);

        // Set custom range via state edit: Enter on Since advances to Until, Enter on Until applies
        app.date_range_state.selected = DateRangeState::SINCE_INDEX;
        app.date_range_state.editing = true;
        app.date_range_state.since_input = "2026-12-01".to_string();
        app.date_range_state.until_input = "2026-12-10".to_string();
        assert!(app.handle_key(key_event(KeyCode::Enter)));
        assert!(app.show_date_range);
        assert!(app.date_range_state.editing);
        assert_eq!(app.date_range_state.selected, DateRangeState::UNTIL_INDEX);
        assert!(app.handle_key(key_event(KeyCode::Enter)));
        assert!(!app.show_date_range);

        let range = app.custom_range.as_ref().expect("custom range applied");
        assert_eq!(range.label, "Custom · 2026-12-01..2026-12-10");
        assert_eq!(app.detail_models.len(), 2);
        assert_eq!(app.detail_total_tokens, 3_000);
        assert!((app.detail_total_cost - 3.0).abs() < 1e-9);

        let rendered = render_dashboard_text(&app, 120, 32);
        assert!(
            rendered.contains("Custom · 2026-12-01..2026-12-10"),
            "{rendered}"
        );

        // Reopen modal and press 'r' to clear custom range
        assert!(app.handle_key(key_event(KeyCode::Char('d'))));
        assert!(app.handle_key(key_event(KeyCode::Char('r'))));
        assert!(!app.show_date_range);
        assert!(app.custom_range.is_none());

        // Apply custom range again, then press 'w' inside modal to clear & switch to Week
        assert!(app.handle_key(key_event(KeyCode::Char('d'))));
        assert!(app.handle_key(key_event(KeyCode::Char('j')))); // Yesterday preset
        assert!(app.handle_key(key_event(KeyCode::Enter)));
        assert_eq!(
            app.custom_range.as_ref().map(|r| r.label.as_str()),
            Some("Yesterday")
        );

        assert!(app.handle_key(key_event(KeyCode::Char('d'))));
        assert!(app.handle_key(key_event(KeyCode::Char('w'))));
        assert!(!app.show_date_range);
        assert!(app.custom_range.is_none());
        assert_eq!(app.scope, Scope::Week);
    }

    #[test]
    fn help_and_status_bar_advertise_new_shortcuts() {
        let mut app = App::from_records_for_test(Config::default(), Scope::Today, Vec::new());
        let dashboard_txt = render_dashboard_text(&app, 160, 30);
        assert!(dashboard_txt.contains("dates"), "{dashboard_txt}");
        assert!(dashboard_txt.contains("compare"), "{dashboard_txt}");
        assert!(dashboard_txt.contains("providers"), "{dashboard_txt}");

        app.show_help = true;
        let help_txt = render_dashboard_text(&app, 100, 32);
        assert!(
            help_txt.contains("Open custom date range picker"),
            "{help_txt}"
        );
        assert!(
            help_txt.contains("Toggle period-over-period compare"),
            "{help_txt}"
        );
        assert!(
            help_txt.contains("Filter providers (multi-select)"),
            "{help_txt}"
        );
    }

    #[test]
    fn previous_period_range_monday_compares_one_day_and_this_month_matches_scope_month() {
        // Issue 1: Monday (1 day elapsed) compares against Monday of last week (1 day, not 7).
        let monday = NaiveDate::from_ymd_opt(2026, 4, 13).expect("Monday");
        assert_eq!(
            previous_period_range(Scope::Week, monday),
            Some((
                NaiveDate::from_ymd_opt(2026, 4, 6).unwrap(),
                NaiveDate::from_ymd_opt(2026, 4, 6).unwrap(),
            ))
        );

        // Sunday (7 days elapsed) compares against all 7 days of last week.
        let sunday = NaiveDate::from_ymd_opt(2026, 4, 19).expect("Sunday");
        assert_eq!(
            previous_period_range(Scope::Week, sunday),
            Some((
                NaiveDate::from_ymd_opt(2026, 4, 6).unwrap(),
                NaiveDate::from_ymd_opt(2026, 4, 12).unwrap(),
            ))
        );

        // Month elapsed-to-date clamps to previous month's length (Mar 31 -> Feb 1..28).
        let mar_31 = NaiveDate::from_ymd_opt(2026, 3, 31).expect("Mar 31");
        assert_eq!(
            previous_period_range(Scope::Month, mar_31),
            Some((
                NaiveDate::from_ymd_opt(2026, 2, 1).unwrap(),
                NaiveDate::from_ymd_opt(2026, 2, 28).unwrap(),
            ))
        );
        let mar_1 = NaiveDate::from_ymd_opt(2026, 3, 1).expect("Mar 1");
        assert_eq!(
            previous_period_range(Scope::Month, mar_1),
            Some((
                NaiveDate::from_ymd_opt(2026, 2, 1).unwrap(),
                NaiveDate::from_ymd_opt(2026, 2, 1).unwrap(),
            ))
        );

        // Scope::Month (`m`) and DatePreset::ThisMonth (`d -> This Month`) must produce
        // identical comparison windows, labels, and totals.
        let cfg = Config {
            timezone: crate::config::TimezoneMode::Utc,
            ..Default::default()
        };
        let today = timestamp::today_in(cfg.timezone);
        let month_start = date_range::first_of_month(today);
        let prev_start = date_range::previous_month_start(month_start);
        let prev_end = month_start - Duration::days(1);

        let records = vec![
            // Early previous month (inside TD window)
            record_at(
                prev_start.and_hms_opt(12, 0, 0).unwrap().and_utc(),
                "claude-code",
                "claude-sonnet-4-6",
                1_000,
                5.0,
                "s-prev-td",
            ),
            // Late previous month (outside TD window unless today is end of month)
            record_at(
                prev_end.and_hms_opt(12, 0, 0).unwrap().and_utc(),
                "claude-code",
                "claude-sonnet-4-6",
                9_000,
                90.0,
                "s-prev-late",
            ),
            // Current month
            record_at(
                today.and_hms_opt(12, 0, 0).unwrap().and_utc(),
                "claude-code",
                "claude-sonnet-4-6",
                2_000,
                10.0,
                "s-curr",
            ),
        ];

        let mut app = App::from_records_for_test(cfg, Scope::Month, records);
        assert_eq!(app.compare_period_label(), Some("vs Last Mo TD"));
        let scope_prev_cost = app.detail_prev_total_cost;
        let scope_prev_tokens = app.detail_prev_total_tokens;

        app.apply_custom_range(DatePreset::ThisMonth.resolve(today));
        assert_eq!(app.compare_period_label(), Some("vs Last Mo TD"));
        assert_eq!(app.detail_prev_total_cost, scope_prev_cost);
        assert_eq!(app.detail_prev_total_tokens, scope_prev_tokens);

        app.select_scope(Scope::Week);
        assert_eq!(app.compare_period_label(), Some("vs Last Wk TD"));
    }

    #[test]
    fn sqlite_date_bounds_pads_local_timezone_for_utc_minus_evening_and_utc_plus_morning() {
        use crate::config::TimezoneMode;
        use chrono::FixedOffset;

        let cutoff = NaiveDate::from_ymd_opt(2026, 3, 1).unwrap();
        let cutoff_pred = cutoff.pred_opt().unwrap();

        // UTC mode does not pad.
        assert_eq!(
            sqlite_date_bounds(Some(cutoff), Some(cutoff_pred), TimezoneMode::Utc),
            (Some(cutoff), Some(cutoff_pred))
        );
        // Local mode pads both bounds by ±1 day.
        assert_eq!(
            sqlite_date_bounds(Some(cutoff), Some(cutoff_pred), TimezoneMode::Local),
            (
                Some(NaiveDate::from_ymd_opt(2026, 2, 28).unwrap()),
                Some(NaiveDate::from_ymd_opt(2026, 3, 1).unwrap()),
            )
        );

        let cache = cache::Cache::open_in_memory_for_test();
        // UTC-5 evening: 2026-02-28 22:00-05:00 => 2026-03-01T03:00:00Z (local date Feb 28)
        let utc_minus_evening = NaiveDate::from_ymd_opt(2026, 3, 1)
            .unwrap()
            .and_hms_opt(3, 0, 0)
            .unwrap()
            .and_utc();
        // UTC+9 morning: 2026-03-01 02:00+09:00 => 2026-02-28T17:00:00Z (local date Mar 1)
        let utc_plus_morning = NaiveDate::from_ymd_opt(2026, 2, 28)
            .unwrap()
            .and_hms_opt(17, 0, 0)
            .unwrap()
            .and_utc();

        cache
            .store_file_entries(
                std::path::Path::new("/tmp/tz-boundary.jsonl"),
                1,
                &[
                    record_at(
                        utc_minus_evening,
                        "claude-code",
                        "claude-sonnet-4-6",
                        100,
                        1.0,
                        "s-west",
                    ),
                    record_at(utc_plus_morning, "codex", "gpt-5", 200, 2.0, "s-east"),
                ],
            )
            .expect("store entries");

        // Padded queries under Local include both cross-midnight UTC boundary records.
        let (base_since, base_until) =
            sqlite_date_bounds(None, Some(cutoff_pred), TimezoneMode::Local);
        let base_candidates = cache
            .load_entries_filtered(base_since, base_until, &[])
            .expect("load base");
        assert!(base_candidates
            .iter()
            .any(|r| r.timestamp == utc_minus_evening));

        let (win_since, win_until) = sqlite_date_bounds(Some(cutoff), None, TimezoneMode::Local);
        let win_candidates = cache
            .load_entries_filtered(win_since, win_until, &[])
            .expect("load window");
        assert!(win_candidates
            .iter()
            .any(|r| r.timestamp == utc_plus_morning));

        // Verify clean partition (< cutoff vs >= cutoff) for both UTC-5 and UTC+9:
        // every record belongs to exactly one partition (zero drops, zero double-counts).
        for offset_secs in [-5 * 3600, 9 * 3600] {
            let tz = FixedOffset::east_opt(offset_secs).unwrap();
            let base: Vec<_> = base_candidates
                .iter()
                .filter(|r| r.timestamp.with_timezone(&tz).date_naive() < cutoff)
                .collect();
            let window: Vec<_> = win_candidates
                .iter()
                .filter(|r| r.timestamp.with_timezone(&tz).date_naive() >= cutoff)
                .collect();
            assert_eq!(
                base.len() + window.len(),
                2,
                "offset {offset_secs}: expected exact disjoint partition"
            );
        }
    }

    #[test]
    fn custom_range_2000_to_2025_is_not_all_time_and_excludes_records_after_2025() {
        let cfg = Config {
            timezone: crate::config::TimezoneMode::Utc,
            ..Default::default()
        };
        let d_2025 = NaiveDate::from_ymd_opt(2025, 6, 15)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc();
        let d_2026 = NaiveDate::from_ymd_opt(2026, 2, 15)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc();

        let mut app = App::from_records_for_test(
            cfg,
            Scope::AllTime,
            vec![
                record_at(d_2025, "claude-code", "claude-sonnet-4-6", 1_000, 1.0, "s1"),
                record_at(d_2026, "codex", "gpt-5", 5_000, 5.0, "s2"),
            ],
        );
        // Seed all_time_base_models to confirm a bounded range never merges it.
        app.all_time_base_models = vec![ModelUsage {
            model: "future-leak".to_string(),
            provider: "gemini".to_string(),
            input_tokens: 9_999,
            cost_usd: 99.0,
            request_count: 1,
            ..Default::default()
        }];
        app.all_time_base_first_date = Some(NaiveDate::from_ymd_opt(2025, 6, 15).unwrap());

        // Opening 'd' from Scope::AllTime seeds a sensible date, NOT 2000-01-01.
        assert!(app.handle_key(key_event(KeyCode::Char('d'))));
        assert_ne!(app.date_range_state.since_input, "2000-01-01");
        assert_eq!(app.date_range_state.since_input, "2025-06-15");

        let range = date_range::validate_custom_dates("2000-01-01", "2025-12-31").expect("valid");
        assert!(!range.is_all_time());
        app.apply_custom_range(range);

        assert_eq!(app.detail_models.len(), 1);
        assert_eq!(app.detail_models[0].provider, "claude-code");
        assert_eq!(app.detail_total_tokens, 1_000);
        assert!((app.detail_total_cost - 1.0).abs() < 1e-9);
    }

    #[test]
    fn provider_denylist_preserves_historical_providers_and_includes_new_arrivals() {
        let now = Utc::now();
        let mut app = App::from_records_for_test(
            Config::default(),
            Scope::AllTime,
            vec![
                record_at(now, "claude-code", "claude-sonnet-4-6", 1_000, 4.0, "s1"),
                record_at(now, "codex", "gpt-5", 500, 1.5, "s2"),
            ],
        );
        // Add a historical-only provider from older than the 2-month window.
        app.all_time_base_models = vec![ModelUsage {
            model: "cursor-fast".to_string(),
            provider: "cursor".to_string(),
            input_tokens: 2_000,
            cost_usd: 2.0,
            request_count: 3,
            ..Default::default()
        }];
        app.all_time_base_cost = 2.0;
        app.all_time_base_tokens = 2_000;
        app.rebuild_provider_options();
        app.recompute_cards();
        app.recompute_detail();

        // Historical provider `cursor` must appear in the `p` modal options.
        let ids: Vec<&str> = app
            .provider_options()
            .iter()
            .map(|o| o.id.as_str())
            .collect();
        assert!(ids.contains(&"cursor"), "expected cursor in {ids:?}");

        // Open modal and uncheck only claude-code (highest cost -> index 0).
        assert!(app.handle_key(key_event(KeyCode::Char('p'))));
        assert!(app.handle_key(key_event(KeyCode::Char(' '))));

        // Historical-only `cursor` remains enabled and present in All Time!
        assert!(!app.provider_enabled("claude-code"));
        assert!(app.provider_enabled("codex"));
        assert!(app.provider_enabled("cursor"));
        assert!(app.detail_models.iter().any(|m| m.provider == "cursor"));
        assert_eq!(app.provider_filter_badge().as_deref(), Some("prov:2/3"));

        // A brand-new provider arriving later is visible by default under denylist semantics.
        assert!(app.provider_enabled("gemini"));
    }

    #[test]
    fn stale_all_time_base_skipped_while_dirty_and_relative_presets_refresh_at_midnight() {
        let cfg = Config {
            timezone: crate::config::TimezoneMode::Utc,
            ..Default::default()
        };
        let d1 = NaiveDate::from_ymd_opt(2026, 6, 10).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 6, 11).unwrap();
        let mut app = App::from_records_for_test(
            cfg,
            Scope::AllTime,
            vec![record_at(
                d1.and_hms_opt(12, 0, 0).unwrap().and_utc(),
                "claude-code",
                "claude-sonnet-4-6",
                1_000,
                2.0,
                "s1",
            )],
        );
        app.all_time_base_cost = 50.0;
        app.all_time_base_tokens = 50_000;
        app.all_time_base_models = vec![ModelUsage {
            model: "old-model".to_string(),
            provider: "cursor".to_string(),
            input_tokens: 50_000,
            cost_usd: 50.0,
            request_count: 1,
            ..Default::default()
        }];
        app.all_time_base_dirty = true;
        app.recompute_cards();
        app.recompute_detail();

        // Stale base MUST NOT be merged while dirty.
        assert!((app.cards[3].cost - 2.0).abs() < 1e-9);
        assert_eq!(app.detail_models.len(), 1);
        assert_eq!(app.detail_models[0].provider, "claude-code");

        // Relative preset re-resolves across midnight rollover.
        app.last_today = d1;
        app.apply_custom_range(DatePreset::Last7Days.resolve(d1));
        assert_eq!(app.custom_range.as_ref().unwrap().until, d1);
        assert!(app.check_day_rollover(d2));
        assert_eq!(app.custom_range.as_ref().unwrap().until, d2);
        assert_eq!(
            app.custom_range.as_ref().unwrap().since,
            d2 - Duration::days(6)
        );

        // Manual custom range does NOT shift on midnight rollover.
        let manual = date_range::validate_custom_dates("2026-01-01", "2026-01-10").expect("valid");
        app.apply_custom_range(manual.clone());
        assert!(app.check_day_rollover(d2 + Duration::days(1)));
        assert_eq!(app.custom_range.as_ref(), Some(&manual));

        // Immutable historical custom_range_records (`until < today`) is preserved without requery.
        let expected_bounds = (
            NaiveDate::from_ymd_opt(2025, 12, 22).unwrap(),
            NaiveDate::from_ymd_opt(2026, 1, 10).unwrap(),
        );
        app.custom_range_loaded_bounds = Some(expected_bounds);
        app.custom_range_records = Some(vec![record_at(
            NaiveDate::from_ymd_opt(2026, 1, 5)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap()
                .and_utc(),
            "codex",
            "gpt-5",
            777,
            1.0,
            "s-hist",
        )]);
        app.refresh_custom_range_records(false);
        assert_eq!(
            app.custom_range_records.as_ref().map(Vec::len),
            Some(1),
            "immutable historical range must not be wiped or re-queried on live ticks"
        );
    }

    #[test]
    fn visual_ux_80x24_all_disabled_no_cost_cards_all_time_compare_and_date_edit_keys() {
        let cfg = Config {
            timezone: crate::config::TimezoneMode::Utc,
            ..Default::default()
        };
        let today = timestamp::today_in(cfg.timezone);
        let now = Utc::now();
        let yest_ts = (today - Duration::days(1))
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc();

        let records = vec![
            record_at(
                now - Duration::minutes(2),
                "claude-code",
                "claude-sonnet-4-6",
                150_000,
                15.0,
                "s1",
            ),
            record_at(
                now - Duration::minutes(1),
                "codex",
                "gpt-5",
                50_000,
                5.0,
                "s2",
            ),
            record_at(
                yest_ts,
                "claude-code",
                "claude-sonnet-4-6",
                100_000,
                10.0,
                "s3",
            ),
        ];

        // 1) 80x24 header & status bar with all badges active: zero clipping of prov:1/2, cmp, date badge, ? help, q quit.
        let mut app = App::from_records_for_test(cfg.clone(), Scope::Today, records.clone());
        app.disabled_providers.insert("codex".to_string());
        app.show_compare = true;
        app.apply_custom_range(
            date_range::validate_custom_dates("2026-12-01", "2026-12-15").unwrap(),
        );
        app.recompute_cards();
        let rendered_80x24 = render_dashboard_text(&app, 80, 24);
        let first_line = rendered_80x24.lines().next().unwrap_or("");
        let last_line = rendered_80x24.lines().last().unwrap_or("");
        assert!(first_line.contains("prov:1/2"), "header: {first_line}");
        assert!(last_line.contains("prov:1/2"), "status: {last_line}");
        assert!(last_line.contains("cmp"), "status: {last_line}");
        assert!(
            last_line.contains("2026-12-01..12-15"),
            "status: {last_line}"
        );
        assert!(last_line.contains("? help"), "status: {last_line}");
        assert!(last_line.contains("q quit"), "status: {last_line}");

        // 2) 80x24 Help modal fits ALL lines without clipping.
        app.show_help = true;
        let help_80x24 = render_dashboard_text(&app, 80, 24);
        assert!(help_80x24.contains("j/k / ↑/↓"), "{help_80x24}");
        assert!(
            help_80x24.contains("Bar durations configurable via S."),
            "{help_80x24}"
        );
        app.show_help = false;

        // 3) All providers disabled shows actionable empty state.
        app.clear_custom_range();
        app.disabled_providers.insert("claude-code".to_string());
        app.recompute_cards();
        app.recompute_detail();
        let empty_txt = render_dashboard_text(&app, 100, 24);
        assert!(
            empty_txt.contains("All providers disabled — press p to enable"),
            "{empty_txt}"
        );

        // 4) All Time + Compare omits Δ% column and " · Compare" title.
        app.disabled_providers.clear();
        app.select_scope(Scope::AllTime);
        let all_time_txt = render_dashboard_text(&app, 120, 32);
        assert!(
            !all_time_txt.contains("All Time · Compare"),
            "{all_time_txt}"
        );
        assert!(!all_time_txt.contains("Δ%"), "{all_time_txt}");

        // 5) --no-cost + Compare on 5-row cards (height 24) shows current tokens AND token delta, never $0.00.
        let mut no_cost_cfg = cfg;
        no_cost_cfg.no_cost = true;
        let mut nc_app = App::from_records_for_test(no_cost_cfg, Scope::Today, records);
        nc_app.show_compare = true;
        let nc_txt = render_dashboard_text(&nc_app, 100, 24);
        assert!(nc_txt.contains("200.0K tokens"), "{nc_txt}");
        assert!(nc_txt.contains("+100%"), "{nc_txt}");
        assert!(!nc_txt.contains("$0.00"), "{nc_txt}");

        // 6) Date Range edit navigation supports Up/Down/BackTab while editing.
        assert!(nc_app.handle_key(key_event(KeyCode::Char('d'))));
        nc_app.date_range_state.selected = DateRangeState::SINCE_INDEX;
        nc_app.date_range_state.editing = true;
        assert!(nc_app.handle_key(key_event(KeyCode::Down)));
        assert_eq!(
            nc_app.date_range_state.selected,
            DateRangeState::UNTIL_INDEX
        );
        assert!(nc_app.date_range_state.editing);
        assert!(nc_app.handle_key(key_event(KeyCode::BackTab)));
        assert_eq!(
            nc_app.date_range_state.selected,
            DateRangeState::SINCE_INDEX
        );
        assert!(nc_app.date_range_state.editing);
        assert!(nc_app.handle_key(key_event(KeyCode::Up)));
        assert!(!nc_app.date_range_state.editing);
        assert_eq!(
            nc_app.date_range_state.selected,
            DateRangeState::SINCE_INDEX - 1
        );
    }
}
