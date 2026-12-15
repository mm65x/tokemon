use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, Instant};

use crate::timestamp;
use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use rayon::prelude::*;
use serde::Serialize;

use crate::config::{Config, TimezoneMode};
use crate::display;
use crate::render::{self, format_tokens_short};
use crate::source::SourceSet;
use crate::types::{GroupBy, ModelUsage, PeriodSummary, Record, SessionSummary};
use crate::{cache, cost, dedup, pacemaker, rollup};

use super::diff::{self, RowKey};
use super::event::Event;
use super::views::dashboard::{self, MouseAction};
use super::views::settings::{self, MouseAction as SettingsMouseAction};
use super::widgets::activity_profile::{ActivityProfileBase, ActivityProfileData};
use super::widgets::budget_bar;
use super::widgets::heatmap::{self, HeatmapBase, HeatmapDay};
use super::widgets::spike_chart::{self, SpikeSeries};
use super::widgets::usage_table::ColumnWidths;

/// Rolling window (in minutes) used to count live active sessions.
const ACTIVE_SESSION_WINDOW_MINUTES: i64 = 10;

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
    ActivityProfile,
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

/// Data for one summary card (Today / This Week / This Month / All Time).
#[derive(Debug, Clone)]
pub struct CardData {
    pub label: &'static str,
    pub cost: f64,
    pub tokens: u64,
    pub sparkline: Vec<u64>,
    /// Trend indicator: positive = increasing, negative = decreasing, zero = flat.
    pub trend: i8,
}

/// Interactive region currently under the pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HoverTarget {
    Card(Scope),
    TableRow(usize),
}

/// Active period drilled into from History view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DrillPeriod {
    pub date: NaiveDate,
    pub label: String,
    pub is_weekly: bool,
}

/// Exact normalized model/client target when drilled into Sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DrillTarget {
    pub model: Option<String>,
    pub client: Option<String>,
}

/// Prior view state saved before drilling down via `Enter`.
#[derive(Debug, Clone)]
pub(crate) struct DrillSnapshot {
    pub show_history: bool,
    pub show_sessions: bool,
    pub selected_row: Option<usize>,
    pub scroll_offset: u16,
    pub drill_period: Option<DrillPeriod>,
    pub drill_target: Option<DrillTarget>,
    pub drill_breadcrumb: Option<String>,
}

/// Map Cyrillic (ЙЦУКЕН) and Greek keyboard layout characters back to physical
/// US-QWERTY command characters. Intended for command mode only.
#[must_use]
pub fn normalize_hotkey(c: char) -> char {
    match c {
        'й' | '\u{037E}' => 'q',
        'Й' => 'Q',
        'ц' | 'ς' => 'w',
        'Ц' => 'W',
        'у' | 'ε' => 'e',
        'У' | 'Ε' => 'E',
        'к' | 'ρ' => 'r',
        'К' | 'Ρ' => 'R',
        'е' | 'τ' => 't',
        'Е' | 'Τ' => 'T',
        'н' | 'υ' => 'y',
        'Н' | 'Υ' => 'Y',
        'г' | 'θ' => 'u',
        'Г' | 'Θ' => 'U',
        'ш' | 'ι' => 'i',
        'Ш' | 'Ι' => 'I',
        'щ' | 'ο' => 'o',
        'Щ' | 'Ο' => 'O',
        'з' | 'π' => 'p',
        'З' | 'Π' => 'P',
        'ф' | 'α' => 'a',
        'Ф' | 'Α' => 'A',
        'ы' | 'і' | 'σ' => 's',
        'Ы' | 'І' | 'Σ' => 'S',
        'в' | 'δ' => 'd',
        'В' | 'Δ' => 'D',
        'а' | 'φ' => 'f',
        'А' | 'Φ' => 'F',
        'п' | 'γ' => 'g',
        'П' | 'Γ' => 'G',
        'р' | 'η' => 'h',
        'Р' | 'Η' => 'H',
        'о' | 'ξ' => 'j',
        'О' | 'Ξ' => 'J',
        'л' | 'κ' => 'k',
        'Л' | 'Κ' => 'K',
        'д' | 'λ' => 'l',
        'Д' | 'Λ' => 'L',
        'я' | 'ζ' => 'z',
        'Я' | 'Ζ' => 'Z',
        'ч' | 'χ' => 'x',
        'Ч' | 'Χ' => 'X',
        'с' | 'ψ' => 'c',
        'С' | 'Ψ' => 'C',
        'м' | 'ω' => 'v',
        'М' | 'Ω' => 'V',
        'и' | 'β' => 'b',
        'И' | 'Β' => 'B',
        'т' | 'ν' => 'n',
        'Т' | 'Ν' => 'N',
        'ь' | 'μ' => 'm',
        'Ь' | 'Μ' => 'M',
        _ => c,
    }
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
    /// Distinct non-empty session IDs with activity in the last 10 minutes.
    pub active_session_count: usize,
    /// Which summary cards are visible for this TUI session.
    pub card_visibility: SummaryCardVisibility,
    /// Detail table rows for the selected scope.
    pub detail_models: Vec<ModelUsage>,
    /// Detail totals.
    pub detail_total_cost: f64,
    pub detail_total_unpriced: u64,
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
    /// Currently selected data row index in the detail table, if any.
    pub selected_row: Option<usize>,
    /// Approximate visible body rows in the detail table (updated from terminal size).
    pub table_body_rows: u16,
    /// Stack of saved states for interactive `Enter` / `Esc` drill-down.
    pub(crate) drill_stack: Vec<DrillSnapshot>,
    /// Active period filter when drilled in from History view.
    pub(crate) drill_period: Option<DrillPeriod>,
    /// Exact normalized model/client target when drilled into Sessions.
    pub(crate) drill_target: Option<DrillTarget>,
    /// Breadcrumb title shown on the usage table when drilled down.
    pub drill_breadcrumb: Option<String>,
    /// Whether the app is running in bundled `--sample` demo mode.
    pub sample_mode: bool,
    /// Anchor timestamp for deterministic `--sample` regeneration on config changes.
    sample_anchor: Option<DateTime<Utc>>,
    /// Whether interactive theme cycling (`P`) should persist to `config.toml`.
    pub(crate) persist_config: bool,
    /// Precomputed natural column widths across all rows + TOTAL for the active view.
    pub(crate) cached_column_widths: ColumnWidths,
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
    /// Last confirmation toast message, displayed briefly in the status bar.
    pub last_notice: Option<(String, Instant)>,
    /// Optional fullscreen visualization.
    pub fullscreen: FullscreenView,
    /// Daily contribution data loaded on demand.
    pub heatmap_data: Vec<HeatmapDay>,
    /// Selected day cursor in the contribution heatmap.
    pub heatmap_selected_date: Option<NaiveDate>,
    /// Today's token activity loaded on demand.
    pub spike_data: Option<SpikeSeries>,
    /// 24×7 activity profile loaded on demand.
    pub activity_profile: Option<ActivityProfileData>,
    /// Whether the settings overlay is shown.
    pub show_settings: bool,
    /// Whether this session should exit when the settings overlay closes.
    pub(crate) config_only: bool,
    /// Settings editor state.
    pub settings_state: SettingsState,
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
    no_cost: bool,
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
    /// Weekly summaries for historical records (before the in-memory window),
    /// merged into `history_summaries` when viewing `Scope::AllTime`.
    all_time_base_weekly: Vec<PeriodSummary>,
    /// Earliest record date observed in the historical base (before the in-memory window).
    all_time_base_first_date: Option<NaiveDate>,
    /// Inclusive days from earliest recorded usage through today in the active timezone.
    pub all_time_elapsed_days: u32,
    /// Persistent read-only cache handle for checking `PRAGMA data_version` and reloading.
    read_cache: Option<cache::Cache>,
    /// Last observed SQLite `PRAGMA data_version` from `read_cache`.
    last_data_version: Option<i64>,
    /// Last calendar date seen in `self.config.timezone` to detect midnight rollover.
    last_today: NaiveDate,
    /// Cached historical (>in-memory window) base for the 53-week contribution heatmap.
    heatmap_base: Option<HeatmapBase>,
    /// Cached historical (>in-memory window) base for the 24×7 activity profile.
    activity_profile_base: Option<ActivityProfileBase>,
}

impl App {
    #[must_use]
    fn empty_state(config: &Config, initial_scope: Scope, sample_mode: bool) -> Self {
        Self {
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
            active_session_count: 0,
            detail_models: Vec::new(),
            detail_total_cost: 0.0,
            detail_total_unpriced: 0,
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
            selected_row: None,
            table_body_rows: 15,
            drill_stack: Vec::new(),
            drill_period: None,
            drill_target: None,
            drill_breadcrumb: None,
            sample_mode,
            sample_anchor: None,
            persist_config: false,
            cached_column_widths: ColumnWidths::default(),
            should_quit: false,
            show_help: false,
            filter_active: false,
            filter_text: String::new(),
            applied_filter: String::new(),
            sort_order: SortOrder::CostDesc,
            highlight_map: HashMap::new(),
            hovered: None,
            last_warning: None,
            last_notice: None,
            fullscreen: FullscreenView::None,
            heatmap_data: Vec::new(),
            heatmap_selected_date: None,
            spike_data: None,
            activity_profile: None,
            show_settings: false,
            config_only: false,
            settings_state: SettingsState::new(config),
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
            all_time_base_weekly: Vec::new(),
            all_time_base_first_date: None,
            all_time_elapsed_days: 1,
            read_cache: None,
            last_data_version: None,
            last_today: timestamp::today_in(config.timezone),
            heatmap_base: None,
            activity_profile_base: None,
        }
    }

    /// Create a new app and perform the initial data load.
    pub fn new(config: &Config, initial_scope: Scope, offline: bool) -> Self {
        super::theme::set_theme(config.theme);
        let mut app = Self::empty_state(config, initial_scope, false);
        app.persist_config = true;
        // Load pricing engine once. Online loading already uses a fresh cache
        // without fetching, and refreshes stale data before falling back to it.
        if !config.no_cost {
            match cost::PricingEngine::load(offline) {
                Ok(engine) => app.pricing = Some(engine),
                Err(e) => {
                    app.set_warning(format!("Pricing unavailable: {e}"));
                }
            }
        }
        // Initial data load: sync sources before computing the historical
        // base so a fresh cache includes old records on the first render.
        if let Err(e) = app.poll_sources() {
            app.set_warning(format!("Data refresh failed: {e}"));
        }
        if let Err(e) = app.compute_all_time_base() {
            app.set_warning(format!("History unavailable: {e}"));
        }
        app.reload_from_cache();
        app
    }

    /// Create an app populated purely from the bundled 35-day sample dataset.
    #[must_use]
    pub fn new_sample(config: &Config, initial_scope: Scope) -> Self {
        Self::new_sample_at(config, initial_scope, Utc::now())
    }

    /// Create a deterministic sample-mode app anchored at `anchor`.
    #[must_use]
    pub fn new_sample_at(config: &Config, initial_scope: Scope, anchor: DateTime<Utc>) -> Self {
        super::theme::set_theme(config.theme);
        let mut app = Self::empty_state(config, initial_scope, true);
        app.sample_anchor = Some(anchor);
        app.rebuild_sample_records();
        app.recompute_cards();
        app.recompute_detail();
        app.initial_load_done = true;
        app.prev_models = app.detail_models.clone();
        app
    }

    fn rebuild_sample_records(&mut self) {
        let Some(anchor) = self.sample_anchor else {
            return;
        };
        let mut records = super::sample::generate_sample_records_in(anchor, self.config.timezone);
        if !self.config.providers.is_empty() {
            records.retain(|r| {
                self.config
                    .providers
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(r.provider.as_ref()))
            });
        }
        if self.no_cost {
            for r in &mut records {
                r.cost_usd = None;
            }
        }
        self.cached_records = records;
    }

    #[cfg(test)]
    pub(crate) fn handle_key_for_test(&mut self, key: KeyEvent) -> bool {
        self.handle_key_in(key, Rect::new(0, 0, 120, 30))
    }

    #[cfg(test)]
    fn handle_key(&mut self, key: KeyEvent) -> bool {
        self.handle_key_in(key, Rect::new(0, 0, 120, 30))
    }

    fn update_table_body_rows(&mut self, terminal_area: Rect) -> bool {
        if terminal_area.height == 0 {
            return false;
        }
        let budget_visible = budget_bar::has_active_budget(self);
        let layout = dashboard::dashboard_layout(
            terminal_area,
            self.card_visibility.any_visible(),
            budget_visible,
        );
        let next = layout.usage_table.height.saturating_sub(3);
        let changed = next != self.table_body_rows;
        self.table_body_rows = next;
        changed
    }

    /// Handle an incoming event. Returns `true` if the UI needs a redraw.
    pub fn handle_event(&mut self, event: &Event, terminal_area: Rect) -> bool {
        self.update_table_body_rows(terminal_area);
        match event {
            Event::Key(key) => {
                let changed = self.handle_key_in(*key, terminal_area);
                if self.update_table_body_rows(terminal_area) {
                    self.scroll_offset = self.scroll_offset.min(self.max_scroll_offset());
                    self.ensure_selected_visible();
                }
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
                let day_rolled_over = today != self.last_today;
                if day_rolled_over {
                    self.last_today = today;
                    self.invalidate_visual_bases();
                    if !self.sample_mode {
                        if let Err(e) = self.compute_all_time_base() {
                            self.set_warning(format!("History unavailable: {e}"));
                        }
                    }
                }

                if !self.sample_mode && (day_rolled_over || self.check_cache_data_version_changed())
                {
                    let data_changed = self.reload_from_cache();
                    if data_changed || day_rolled_over {
                        self.refresh_active_visual();
                    }
                    self.dirty |= data_changed || day_rolled_over;
                } else {
                    if self.sample_mode && day_rolled_over {
                        self.recompute_cards();
                        self.recompute_detail();
                        self.refresh_active_visual();
                        self.dirty = true;
                    }
                    let next_rate = pacemaker::compute_burn_rate(&self.cached_records);
                    let next_pace = pacemaker::compute_today_active_pace(
                        &self.cached_records,
                        self.config.timezone,
                    );
                    let next_active_sessions =
                        count_active_sessions_at(&self.cached_records, Utc::now());
                    if next_rate != self.burn_rate
                        || next_pace != self.today_active_pace
                        || next_active_sessions != self.active_session_count
                    {
                        self.burn_rate = next_rate;
                        self.today_active_pace = next_pace;
                        self.active_session_count = next_active_sessions;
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
                // Expire old notices
                if let Some((_, t)) = &self.last_notice {
                    if t.elapsed().as_secs_f64() >= WARNING_DISPLAY_SECS {
                        self.last_notice = None;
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
                if self.sample_mode {
                    return false;
                }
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
                self.scroll_offset = self.scroll_offset.min(self.max_scroll_offset());
                self.ensure_selected_visible();
                self.dirty = true;
                true
            }
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, terminal_area: Rect) -> bool {
        if self.show_settings {
            return self.handle_settings_mouse(mouse, terminal_area);
        }
        if self.show_help || self.filter_active {
            return self.set_hover(None);
        }

        if self.fullscreen != FullscreenView::None {
            let hover_changed = self.set_hover(None);
            if self.fullscreen == FullscreenView::Heatmap
                && !self.heatmap_data.is_empty()
                && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            {
                let today = timestamp::today_in(self.config.timezone);
                let content_area = dashboard::fullscreen_content_area(terminal_area);
                if let Some(date) = heatmap::date_at(content_area, today, mouse.column, mouse.row) {
                    if self.heatmap_selected_date != Some(date) {
                        self.heatmap_selected_date = Some(date);
                        return true;
                    }
                }
            }
            return hover_changed;
        }

        let hover_changed = self.set_hover(dashboard::hover_target(terminal_area, self, mouse));
        let action_changed = match dashboard::mouse_action(terminal_area, self, mouse) {
            Some(MouseAction::SelectScope(scope)) => self.select_scope(scope),
            Some(MouseAction::ClickTableHeader) => self.cycle_sort_order(),
            Some(MouseAction::SelectRow(row)) => self.click_row(row),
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

    /// Returns the current confirmation toast if it's still fresh (< 5 seconds old).
    #[must_use]
    pub fn active_notice(&self) -> Option<&str> {
        self.last_notice.as_ref().and_then(|(msg, t)| {
            if t.elapsed().as_secs_f64() < WARNING_DISPLAY_SECS {
                Some(msg.as_str())
            } else {
                None
            }
        })
    }

    fn set_warning(&mut self, message: String) {
        self.last_notice = None;
        self.last_warning = Some((message, Instant::now()));
        self.dirty = true;
    }

    fn set_notice(&mut self, message: String) {
        self.last_warning = None;
        self.last_notice = Some((message, Instant::now()));
        self.dirty = true;
    }

    #[allow(clippy::too_many_lines)]
    fn handle_key_in(&mut self, key: KeyEvent, terminal_area: Rect) -> bool {
        // Settings overlay takes priority
        if self.show_settings {
            return self.handle_settings_key(key);
        }

        // If help is shown, any key dismisses it
        if self.show_help {
            self.show_help = false;
            return true;
        }

        // Filter input mode (raw characters, no hotkey normalization)
        if self.filter_active {
            return self.handle_filter_key(key);
        }

        let normalized_code = match key.code {
            KeyCode::Char(c) => KeyCode::Char(normalize_hotkey(c)),
            other => other,
        };

        if self.fullscreen != FullscreenView::None {
            return match normalized_code {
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
                KeyCode::Char('P') => self.cycle_theme(),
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
                KeyCode::Char('i') => {
                    self.fullscreen = if self.fullscreen == FullscreenView::ActivityProfile {
                        FullscreenView::None
                    } else {
                        self.recompute_activity_profile();
                        FullscreenView::ActivityProfile
                    };
                    true
                }
                KeyCode::Char('h') | KeyCode::Left
                    if self.fullscreen == FullscreenView::Heatmap =>
                {
                    self.move_heatmap_cursor(-7, terminal_area)
                }
                KeyCode::Char('l') | KeyCode::Right
                    if self.fullscreen == FullscreenView::Heatmap =>
                {
                    self.move_heatmap_cursor(7, terminal_area)
                }
                KeyCode::Char('k') | KeyCode::Up if self.fullscreen == FullscreenView::Heatmap => {
                    self.move_heatmap_cursor(-1, terminal_area)
                }
                KeyCode::Char('j') | KeyCode::Down
                    if self.fullscreen == FullscreenView::Heatmap =>
                {
                    self.move_heatmap_cursor(1, terminal_area)
                }
                _ => false,
            };
        }

        if let KeyCode::Char(c) = normalized_code {
            if let Some(scope) = Scope::from_card_toggle_key(c) {
                self.card_visibility.toggle(scope);
                return true;
            }
        }

        match normalized_code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                false
            }
            KeyCode::Esc => {
                if !self.applied_filter.is_empty() {
                    self.applied_filter.clear();
                    self.reset_view_state();
                    true
                } else if self.pop_drill() {
                    true
                } else {
                    self.should_quit = true;
                    false
                }
            }
            KeyCode::Enter => self.drill_selected(),
            KeyCode::Char('?') => {
                self.show_help = true;
                true
            }
            KeyCode::Char('S') => {
                self.show_settings = true;
                self.settings_state = SettingsState::new(&self.config);
                true
            }
            KeyCode::Char('P') => self.cycle_theme(),
            KeyCode::Char('x') => self.export_current_view(),
            KeyCode::Char('/') => {
                self.filter_active = true;
                self.filter_text = self.applied_filter.clone();
                true
            }
            KeyCode::Char('t') => self.select_scope(Scope::Today),
            KeyCode::Char('w') => self.select_scope(Scope::Week),
            KeyCode::Char('m') => self.select_scope(Scope::Month),
            KeyCode::Char('a') => self.select_scope(Scope::AllTime),
            KeyCode::Char('s') => self.cycle_sort_order(),
            KeyCode::Char('g') => {
                self.group_by = self.group_by.next();
                if !self.sample_mode {
                    if let Err(e) = self.compute_all_time_base() {
                        self.set_warning(format!("History refresh failed: {e}"));
                    }
                }
                self.prev_models.clear();
                self.highlight_map.clear();
                self.recompute_detail();
                true
            }
            KeyCode::Char('h') => {
                self.clear_drill_state();
                self.show_history = !self.show_history;
                if self.show_history {
                    self.show_sessions = false;
                }
                self.selected_row = None;
                self.scroll_offset = 0;
                self.recompute_detail();
                true
            }
            KeyCode::Char('e') => {
                self.clear_drill_state();
                self.show_sessions = !self.show_sessions;
                if self.show_sessions {
                    self.show_history = false;
                }
                self.selected_row = None;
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
            KeyCode::Char('i') => {
                self.recompute_activity_profile();
                self.fullscreen = FullscreenView::ActivityProfile;
                true
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_selection_down(),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection_up(),
            KeyCode::Left => {
                let new_scope = match self.scope {
                    Scope::Today | Scope::Week => Scope::Today,
                    Scope::Month => Scope::Week,
                    Scope::AllTime => Scope::Month,
                };
                if new_scope == self.scope {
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
                if new_scope == self.scope {
                    false
                } else {
                    self.select_scope(new_scope)
                }
            }
            _ => false,
        }
    }

    fn select_scope(&mut self, scope: Scope) -> bool {
        self.clear_drill_state();
        self.scope = scope;
        self.reset_view_state();
        true
    }

    fn cycle_sort_order(&mut self) -> bool {
        self.sort_order = self.sort_order.next();
        self.reset_view_state();
        true
    }

    fn cycle_theme(&mut self) -> bool {
        self.config.theme = self.config.theme.cycle();
        self.settings_state.draft.theme = self.config.theme;
        super::theme::set_theme(self.config.theme);

        if self.persist_config {
            if let Err(err) = Config::save_theme(self.config.theme) {
                self.set_warning(format!(
                    "Theme: {} (save failed: {err})",
                    self.config.theme.label()
                ));
                return true;
            }
        }
        self.set_notice(format!("Theme: {}", self.config.theme.label()));
        true
    }

    fn export_current_view(&mut self) -> bool {
        let dir = match std::env::current_dir() {
            Ok(dir) => dir,
            Err(err) => {
                self.set_warning(format!("Export failed: {err}"));
                return true;
            }
        };
        match self.export_view_to_dir(&dir) {
            Ok(path) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("export.json");
                self.set_notice(format!("Exported {name}"));
            }
            Err(err) => {
                self.set_warning(format!("Export failed: {err}"));
            }
        }
        true
    }

    pub(crate) fn export_view_to_dir(&self, dir: &Path) -> std::io::Result<PathBuf> {
        use std::fs::OpenOptions;
        use std::io::Write;

        let stamp = match self.config.timezone {
            TimezoneMode::Utc => Utc::now().format("%Y%m%d-%H%M%S").to_string(),
            TimezoneMode::Local => Local::now().format("%Y%m%d-%H%M%S").to_string(),
        };
        let payload = self.build_export_payload();
        let json = serde_json::to_string_pretty(&payload).map_err(std::io::Error::other)?;
        let content = format!("{json}\n");

        let mut suffix: u32 = 0;
        loop {
            let filename = if suffix == 0 {
                format!("tokemon-export-{stamp}.json")
            } else {
                format!("tokemon-export-{stamp}-{suffix}.json")
            };
            let path = dir.join(filename);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    file.write_all(content.as_bytes())?;
                    return Ok(path);
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    suffix = suffix.checked_add(1).ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::AlreadyExists,
                            "too many export files in directory",
                        )
                    })?;
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn build_export_payload(&self) -> ViewExport<'_> {
        let (view, rows) = if self.show_sessions {
            ("sessions", ExportRows::Sessions(&self.detail_sessions))
        } else if self.show_history {
            ("history", ExportRows::History(&self.history_summaries))
        } else {
            ("models", ExportRows::Models(&self.detail_models))
        };
        ViewExport {
            exported_at: Utc::now(),
            scope: self.scope.label(),
            view,
            filter: (!self.applied_filter.is_empty()).then_some(self.applied_filter.as_str()),
            breadcrumb: self.drill_breadcrumb.as_deref(),
            total_cost: self.detail_total_cost,
            total_tokens: self.detail_total_tokens,
            rows,
        }
    }

    fn click_row(&mut self, row: usize) -> bool {
        if row >= self.selectable_row_count() {
            return false;
        }
        if self.selected_row == Some(row) && !self.show_sessions {
            return self.drill_selected();
        }
        self.selected_row = Some(row);
        self.ensure_selected_visible();
        true
    }

    fn drill_target_for_model(&self, mu: &ModelUsage) -> Option<(DrillTarget, String)> {
        match self.group_by {
            GroupBy::Client => {
                if mu.provider.is_empty() {
                    return None;
                }
                let label = display::display_client(&mu.provider).into_owned();
                Some((
                    DrillTarget {
                        model: None,
                        client: Some(mu.provider.clone()),
                    },
                    label,
                ))
            }
            GroupBy::Model => {
                if mu.model.is_empty() {
                    return None;
                }
                let label = display::display_model(&mu.model);
                Some((
                    DrillTarget {
                        model: Some(mu.model.clone()),
                        client: None,
                    },
                    label,
                ))
            }
            GroupBy::ModelClient => {
                let model = (!mu.model.is_empty()).then(|| mu.model.clone());
                let client = (!mu.provider.is_empty()).then(|| mu.provider.clone());
                let label = match (&model, &client) {
                    (Some(m), Some(c)) => format!(
                        "{} ({})",
                        display::display_model(m),
                        display::display_client(c)
                    ),
                    (Some(m), None) => display::display_model(m),
                    (None, Some(c)) => display::display_client(c).into_owned(),
                    (None, None) => return None,
                };
                Some((DrillTarget { model, client }, label))
            }
        }
    }

    fn drill_selected(&mut self) -> bool {
        let Some(idx) = self.selected_row else {
            return false;
        };

        if self.show_sessions {
            return false;
        }

        if self.show_history {
            let row = match self.history_row_at(idx) {
                Some(HistoryRow::Period(summary)) => (summary.clone(), None),
                Some(HistoryRow::Model(summary, mu)) => (summary.clone(), Some(mu.clone())),
                None => return false,
            };
            let (summary, maybe_model) = row;
            let is_weekly = matches!(self.scope, Scope::Month | Scope::AllTime);
            if let Some(mu) = maybe_model {
                let Some((target, target_label)) = self.drill_target_for_model(&mu) else {
                    return false;
                };
                self.push_drill_snapshot();
                self.show_history = false;
                self.show_sessions = true;
                self.drill_period = Some(DrillPeriod {
                    date: summary.date,
                    label: summary.label.clone(),
                    is_weekly,
                });
                self.drill_target = Some(target);
                self.drill_breadcrumb = Some(format!(
                    "{} · History › {} › {target_label} · Sessions",
                    self.scope.label(),
                    summary.label
                ));
                self.selected_row = None;
                self.scroll_offset = 0;
                self.recompute_detail();
                return true;
            }
            self.push_drill_snapshot();
            self.show_history = false;
            self.show_sessions = false;
            self.drill_period = Some(DrillPeriod {
                date: summary.date,
                label: summary.label.clone(),
                is_weekly,
            });
            self.drill_target = None;
            self.drill_breadcrumb = Some(format!(
                "{} · History › {}",
                self.scope.label(),
                summary.label
            ));
            self.selected_row = None;
            self.scroll_offset = 0;
            self.recompute_detail();
            return true;
        }

        let Some(mu) = self.detail_models.get(idx).cloned() else {
            return false;
        };
        let Some((target, target_label)) = self.drill_target_for_model(&mu) else {
            return false;
        };

        self.push_drill_snapshot();
        self.show_sessions = true;
        self.show_history = false;
        self.drill_target = Some(target);
        self.drill_breadcrumb = Some(match &self.drill_breadcrumb {
            Some(parent) => format!("{parent} › {target_label} · Sessions"),
            None => format!("{} › {target_label} · Sessions", self.scope.label()),
        });
        self.selected_row = None;
        self.scroll_offset = 0;
        self.recompute_detail();
        true
    }

    fn pop_drill(&mut self) -> bool {
        let Some(snapshot) = self.drill_stack.pop() else {
            return false;
        };
        self.show_history = snapshot.show_history;
        self.show_sessions = snapshot.show_sessions;
        self.selected_row = snapshot.selected_row;
        self.scroll_offset = snapshot.scroll_offset;
        self.drill_period = snapshot.drill_period;
        self.drill_target = snapshot.drill_target;
        self.drill_breadcrumb = snapshot.drill_breadcrumb;
        self.recompute_detail();
        true
    }

    fn push_drill_snapshot(&mut self) {
        self.drill_stack.push(DrillSnapshot {
            show_history: self.show_history,
            show_sessions: self.show_sessions,
            selected_row: self.selected_row,
            scroll_offset: self.scroll_offset,
            drill_period: self.drill_period.clone(),
            drill_target: self.drill_target.clone(),
            drill_breadcrumb: self.drill_breadcrumb.clone(),
        });
    }

    fn clear_drill_state(&mut self) {
        self.drill_stack.clear();
        self.drill_period = None;
        self.drill_target = None;
        self.drill_breadcrumb = None;
    }

    #[must_use]
    fn history_row_at(&self, row_idx: usize) -> Option<HistoryRow<'_>> {
        let mut cursor = 0usize;
        for summary in &self.history_summaries {
            if row_idx == cursor {
                return Some(HistoryRow::Period(summary));
            }
            cursor = cursor.saturating_add(1);
            if row_idx < cursor.saturating_add(summary.models.len()) {
                return Some(HistoryRow::Model(
                    summary,
                    &summary.models[row_idx - cursor],
                ));
            }
            cursor = cursor.saturating_add(summary.models.len());
        }
        None
    }

    #[must_use]
    pub(crate) fn selectable_row_count(&self) -> usize {
        if self.show_sessions {
            self.detail_sessions.len()
        } else if self.show_history {
            self.history_summaries
                .iter()
                .map(|summary| 1usize.saturating_add(summary.models.len()))
                .sum()
        } else {
            self.detail_models.len()
        }
    }

    #[must_use]
    fn max_scroll_offset(&self) -> u16 {
        let row_count = self.rendered_row_count();
        let selectable = self.selectable_row_count();
        let body_rows = usize::from(self.table_body_rows);
        let raw_max = if body_rows > 0 {
            row_count.saturating_sub(body_rows)
        } else {
            row_count.saturating_sub(1)
        };
        let capped = if selectable > 0 {
            raw_max.min(selectable.saturating_sub(1))
        } else {
            0
        };
        u16::try_from(capped).unwrap_or(u16::MAX)
    }

    fn clamp_selected_to_viewport(&mut self) {
        let Some(selected) = self.selected_row else {
            return;
        };
        let selectable = self.selectable_row_count();
        if selectable == 0 {
            self.selected_row = None;
            return;
        }
        let body_rows = usize::from(self.table_body_rows.max(1));
        let start = usize::from(self.scroll_offset);
        let end_inclusive = start.saturating_add(body_rows).saturating_sub(1);
        if selected < start {
            self.selected_row = Some(start.min(selectable - 1));
        } else if selected > end_inclusive {
            self.selected_row = Some(end_inclusive.min(selectable - 1));
        }
    }

    fn validate_selection(&mut self) {
        let count = self.selectable_row_count();
        if count == 0 {
            self.selected_row = None;
            self.scroll_offset = 0;
            return;
        }
        if let Some(idx) = self.selected_row {
            if idx >= count {
                self.selected_row = Some(count - 1);
            }
        }
        self.scroll_offset = self.scroll_offset.min(self.max_scroll_offset());
        self.ensure_selected_visible();
    }

    fn ensure_selected_visible(&mut self) {
        let Some(selected) = self.selected_row else {
            return;
        };
        let visible_rows = usize::from(self.table_body_rows.max(1));
        let offset = usize::from(self.scroll_offset);
        if selected < offset {
            self.scroll_offset = u16::try_from(selected).unwrap_or(u16::MAX);
        } else if selected >= offset.saturating_add(visible_rows) {
            let next_offset = selected.saturating_add(1).saturating_sub(visible_rows);
            self.scroll_offset = u16::try_from(next_offset).unwrap_or(u16::MAX);
        }
    }

    fn move_selection_down(&mut self) -> bool {
        let count = self.selectable_row_count();
        if count == 0 {
            return false;
        }
        let next = match self.selected_row {
            None => 0,
            Some(idx) if idx + 1 < count => idx + 1,
            Some(_) => return false,
        };
        self.selected_row = Some(next);
        self.ensure_selected_visible();
        true
    }

    fn move_selection_up(&mut self) -> bool {
        let count = self.selectable_row_count();
        if count == 0 {
            return false;
        }
        let next = match self.selected_row {
            None => {
                if self.scroll_offset > 0 {
                    return self.scroll_up(1);
                }
                return false;
            }
            Some(0) => {
                if self.scroll_offset > 0 {
                    self.scroll_offset = 0;
                    return true;
                }
                return false;
            }
            Some(idx) => idx - 1,
        };
        self.selected_row = Some(next);
        self.ensure_selected_visible();
        true
    }

    fn scroll_down(&mut self, rows: u16) -> bool {
        let max = self.max_scroll_offset();
        let next = self.scroll_offset.saturating_add(rows).min(max);
        if next == self.scroll_offset {
            false
        } else {
            self.scroll_offset = next;
            self.clamp_selected_to_viewport();
            true
        }
    }

    fn scroll_up(&mut self, rows: u16) -> bool {
        let next = self.scroll_offset.saturating_sub(rows);
        if next == self.scroll_offset {
            false
        } else {
            self.scroll_offset = next;
            self.clamp_selected_to_viewport();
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
            let confirm_code = match key.code {
                KeyCode::Char(c) => KeyCode::Char(normalize_hotkey(c)),
                other => other,
            };
            return match confirm_code {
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

        // Normal settings navigation (command mode — normalize hotkeys)
        let nav_code = match key.code {
            KeyCode::Char(c) => KeyCode::Char(normalize_hotkey(c)),
            other => other,
        };
        match nav_code {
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
        if self.sample_mode {
            self.apply_saved_config(&old_config, false);
            self.settings_state.unsaved = false;
            self.settings_state.confirming_save = false;
            self.settings_state.flash_message =
                Some(("Applied (sample mode)".to_string(), Instant::now()));
            return true;
        }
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
        super::theme::set_theme(self.config.theme);
        self.no_cost = self.settings_state.draft.no_cost;
        self.last_today = timestamp::today_in(self.config.timezone);
        let allow_io = load_io && !self.sample_mode;

        let pricing_toggled_on = old_config.no_cost && !self.no_cost;
        if pricing_toggled_on && self.pricing.is_none() && allow_io {
            if let Ok(engine) = cost::PricingEngine::load(self.config.offline) {
                self.pricing = Some(engine);
            }
        }

        let base_changed = self.config.sparkline_metric != old_config.sparkline_metric
            || self.config.timezone != old_config.timezone
            || self.config.providers != old_config.providers
            || self.no_cost != old_config.no_cost;

        if allow_io && base_changed {
            if let Err(e) = self.compute_all_time_base() {
                self.set_warning(format!("History refresh failed: {e}"));
            }
        }

        let cache_filter_changed = self.config.timezone != old_config.timezone
            || self.config.providers != old_config.providers
            || self.no_cost != old_config.no_cost
            || self.config.reparse != old_config.reparse;

        if cache_filter_changed {
            self.invalidate_visual_bases();
        }

        if allow_io && cache_filter_changed {
            self.dirty |= self.reload_from_cache();
        } else {
            if self.sample_mode && cache_filter_changed {
                self.rebuild_sample_records();
            }
            self.recompute_cards();
            self.recompute_detail();
            self.dirty = true;
        }
        if (allow_io || self.sample_mode) && self.fullscreen != FullscreenView::None {
            self.refresh_active_visual();
        }
    }

    fn invalidate_visual_bases(&mut self) {
        self.heatmap_base = None;
        self.activity_profile_base = None;
    }

    /// Load a date range from the persistent read-only cache handle, opening or
    /// reopening once on error, and apply pricing if cost display is enabled.
    fn load_historical_records(
        &mut self,
        since: Option<NaiveDate>,
        until: Option<NaiveDate>,
    ) -> crate::error::Result<Vec<Record>> {
        let pricing = if self.no_cost {
            None
        } else {
            self.pricing.as_ref()
        };
        load_cached_range(
            &mut self.read_cache,
            pricing,
            since,
            until,
            &self.config.providers,
        )
    }

    /// Load all records older than the in-memory window, apply pricing,
    /// and compute base totals and weekly sparkline for the All Time card.
    /// Called once at startup.
    fn compute_all_time_base(&mut self) -> crate::error::Result<()> {
        let tz = self.config.timezone;
        let cutoff = in_memory_window_start(tz);
        let Some(cutoff_pred) = cutoff.pred_opt() else {
            return Ok(());
        };

        let historical = self.load_historical_records(None, Some(cutoff_pred))?;

        if historical.is_empty() {
            self.all_time_base_cost = 0.0;
            self.all_time_base_tokens = 0;
            self.all_time_base_sparkline.clear();
            self.all_time_base_start_week = None;
            self.all_time_base_models.clear();
            self.all_time_base_weekly.clear();
            self.all_time_base_first_date = None;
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
        Ok(())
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

        // Snapshot cards and header pulse metrics before recomputing.
        let prev_cards_tokens: Vec<u64> = self.cards.iter().map(|c| c.tokens).collect();
        #[allow(clippy::cast_possible_truncation)]
        let prev_cards_cost: Vec<i64> = self
            .cards
            .iter()
            .map(|c| (c.cost * 10_000.0) as i64)
            .collect();
        let prev_sparklines: Vec<Vec<u64>> =
            self.cards.iter().map(|c| c.sparkline.clone()).collect();
        let prev_burn_rate = self.burn_rate;
        let prev_today_active_pace = self.today_active_pace;
        let prev_active_session_count = self.active_session_count;

        self.recompute_cards();

        // Check if any card data or header pulse metrics changed.
        #[allow(clippy::cast_possible_truncation)]
        let cards_dirty = self.cards.iter().enumerate().any(|(i, c)| {
            c.tokens != prev_cards_tokens[i]
                || (c.cost * 10_000.0) as i64 != prev_cards_cost[i]
                || c.sparkline != prev_sparklines[i]
        });
        let header_dirty = self.burn_rate != prev_burn_rate
            || self.today_active_pace != prev_today_active_pace
            || self.active_session_count != prev_active_session_count;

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

        has_changes || cards_dirty || header_dirty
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

    fn recompute_cards(&mut self) {
        let tz = self.config.timezone;
        let today = timestamp::today_in(tz);
        let use_cost = self.config.sparkline_metric == crate::config::SparklineMetric::Cost;

        // Today card
        let today_records: Vec<&Record> = self
            .cached_records
            .iter()
            .filter(|r| timestamp::date_for(r.timestamp, tz) == today)
            .collect();
        self.cards[0].cost = sum_cost(&today_records);
        self.cards[0].tokens = sum_tokens(&today_records);

        // This week card
        let week_start = Scope::Week.since_in(tz);
        let week_records: Vec<&Record> = self
            .cached_records
            .iter()
            .filter(|r| timestamp::date_for(r.timestamp, tz) >= week_start)
            .collect();
        self.cards[1].cost = sum_cost(&week_records);
        self.cards[1].tokens = sum_tokens(&week_records);

        // Build sparkline: N-hour buckets for the week
        #[allow(clippy::cast_possible_truncation)]
        let week_bucket_hours = self.config.week_bucket_hours as u32;
        self.cards[1].sparkline = build_hour_sparkline(
            &self.cached_records,
            week_start,
            week_bucket_hours,
            use_cost,
            tz,
        );

        // This month card
        let month_start = Scope::Month.since_in(tz);
        let month_records: Vec<&Record> = self
            .cached_records
            .iter()
            .filter(|r| timestamp::date_for(r.timestamp, tz) >= month_start)
            .collect();
        self.cards[2].cost = sum_cost(&month_records);
        self.cards[2].tokens = sum_tokens(&month_records);

        // Build sparkline: N-day buckets for the month
        #[allow(clippy::cast_possible_truncation)]
        let month_bucket_days = self.config.month_bucket_days as u32;
        self.cards[2].sparkline = build_day_sparkline(
            &self.cached_records,
            month_start,
            month_bucket_days,
            use_cost,
            tz,
        );

        // Today sparkline: N-minute buckets
        #[allow(clippy::cast_possible_truncation)]
        let today_bucket_mins = self.config.today_bucket_mins as u32;
        self.cards[0].sparkline =
            build_minute_sparkline(&self.cached_records, today_bucket_mins, use_cost, tz);

        // All Time card: base (historical) + current window
        let window_cost: f64 = self
            .cached_records
            .iter()
            .map(|r| r.cost_usd.unwrap_or(0.0))
            .sum();
        let window_tokens: u64 = self
            .cached_records
            .iter()
            .map(super::super::types::Record::total_tokens)
            .sum();
        self.cards[3].cost = self.all_time_base_cost + window_cost;
        self.cards[3].tokens = self.all_time_base_tokens + window_tokens;
        self.cards[3].sparkline = merge_weekly_sparklines(
            &self.all_time_base_sparkline,
            self.all_time_base_start_week,
            &self.cached_records,
            use_cost,
            tz,
        );

        // Compute trends from sparkline data
        for card in &mut self.cards {
            card.trend = compute_trend(&card.sparkline);
        }

        let window_first = self
            .cached_records
            .iter()
            .map(|r| timestamp::date_for(r.timestamp, tz))
            .min();
        let earliest = match (self.all_time_base_first_date, window_first) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.all_time_elapsed_days = earliest.map_or(1, |d| {
            u32::try_from((today - d).num_days().max(0) + 1).unwrap_or(1)
        });

        self.burn_rate = pacemaker::compute_burn_rate(&self.cached_records);
        self.today_active_pace = pacemaker::compute_today_active_pace(&self.cached_records, tz);
        self.active_session_count = count_active_sessions_at(&self.cached_records, Utc::now());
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

    /// Reset view state when scope/filter/sort/group-by changes.
    /// Clears highlights, selection, and scroll, then recomputes the detail table.
    fn reset_view_state(&mut self) {
        self.scroll_offset = 0;
        self.selected_row = None;
        self.prev_models.clear();
        self.highlight_map.clear();
        self.recompute_detail();
    }

    #[allow(clippy::too_many_lines)]
    fn recompute_detail(&mut self) {
        let tz = self.config.timezone;
        let since = self.scope.since_in(tz);
        let filtered: Vec<&Record> = self
            .cached_records
            .iter()
            .filter(|r| timestamp::date_for(r.timestamp, tz) >= since)
            .collect();

        // When drilled into a period from History view, restrict records to that period.
        let period_filtered: Vec<&Record> = if let Some(ref period) = self.drill_period {
            filtered
                .iter()
                .copied()
                .filter(|r| record_in_period(r, period, tz))
                .collect()
        } else {
            filtered.clone()
        };

        // Aggregate into model-level breakdown for the selected scope (or drilled period).
        // Avoid calling `aggregate_daily_refs_in` when `AllTime` weekly drill-down uses
        // weekly summaries directly.
        let mut daily_summaries: Option<Vec<PeriodSummary>> = None;
        let mut models = if let Some(ref period) = self.drill_period {
            if self.scope == Scope::AllTime && period.is_weekly {
                let window_weekly = rollup::aggregate_weekly_refs_in(&filtered, tz);
                let merged_weekly =
                    merge_period_summaries(&self.all_time_base_weekly, &window_weekly);
                merged_weekly
                    .into_iter()
                    .find(|s| s.date == period.date)
                    .map(|matched| aggregate_summaries_to_models(&[matched], self.group_by))
                    .unwrap_or_default()
            } else {
                let summaries = rollup::aggregate_daily_refs_in(&period_filtered, tz);
                let models = aggregate_summaries_to_models(&summaries, self.group_by);
                daily_summaries = Some(summaries);
                models
            }
        } else {
            let summaries = rollup::aggregate_daily_refs_in(&period_filtered, tz);
            let window_models = aggregate_summaries_to_models(&summaries, self.group_by);
            daily_summaries = Some(summaries);
            if self.scope == Scope::AllTime {
                merge_model_usages(&self.all_time_base_models, &window_models)
            } else {
                window_models
            }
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
        self.detail_total_unpriced = if self.no_cost {
            0
        } else {
            models.iter().map(|m| m.unpriced_requests).sum()
        };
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

        // Historical summaries for the history view
        if self.show_history {
            self.history_summaries = match self.scope {
                Scope::Today | Scope::Week => daily_summaries
                    .unwrap_or_else(|| rollup::aggregate_daily_refs_in(&period_filtered, tz)),
                Scope::Month => rollup::aggregate_weekly_refs_in(&filtered, tz),
                Scope::AllTime => {
                    let window_weekly = rollup::aggregate_weekly_refs_in(&filtered, tz);
                    merge_period_summaries(&self.all_time_base_weekly, &window_weekly)
                }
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
            let window_cutoff = Scope::Month.since_in(tz) - Duration::days(30);
            let needs_historical_cache = !self.sample_mode
                && match self.drill_period {
                    Some(ref period) => period.date < window_cutoff,
                    None => self.scope == Scope::AllTime,
                };
            let loaded_historical = if needs_historical_cache {
                load_historical_session_records(
                    &mut self.read_cache,
                    &self.config.providers,
                    self.no_cost,
                    self.pricing.as_ref(),
                    self.drill_period.as_ref(),
                    self.cached_records.is_empty(),
                )
            } else {
                None
            };
            let owned_records: Vec<Record>;
            let session_base: Vec<&Record> = if let Some(records) = loaded_historical {
                owned_records = records;
                if let Some(ref period) = self.drill_period {
                    owned_records
                        .iter()
                        .filter(|r| record_in_period(r, period, tz))
                        .collect()
                } else {
                    owned_records.iter().collect()
                }
            } else {
                period_filtered
            };

            // Filter raw records against exact DrillTarget BEFORE session aggregation
            // so multi-model sessions where the drilled model isn't dominant still show up.
            let target_records: Vec<&Record> = if let Some(ref target) = self.drill_target {
                session_base
                    .into_iter()
                    .filter(|r| matches_drill_target(r, target))
                    .collect()
            } else {
                session_base
            };

            let mut sessions = rollup::aggregate_by_session_refs_in(&target_records, tz);
            if let Some(ref fl) = filter_lower {
                sessions.retain(|s| matches_session_filter(s, fl));
            }
            sort_sessions(&mut sessions, self.sort_order);

            self.detail_total_cost = sessions.iter().map(|s| s.cost).sum();
            self.detail_total_unpriced = 0;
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

        self.cached_column_widths = ColumnWidths::from_app(self);
        self.validate_selection();
    }

    fn refresh_active_visual(&mut self) {
        match self.fullscreen {
            FullscreenView::None => {}
            FullscreenView::Heatmap => self.recompute_heatmap(),
            FullscreenView::SpikeChart => self.recompute_spike_chart(),
            FullscreenView::ActivityProfile => self.recompute_activity_profile(),
        }
        self.dirty |= self.fullscreen != FullscreenView::None;
    }

    fn move_heatmap_cursor(&mut self, delta_days: i64, terminal_area: Rect) -> bool {
        if self.heatmap_data.is_empty() {
            return false;
        }
        let today = timestamp::today_in(self.config.timezone);
        let content_area = dashboard::fullscreen_content_area(terminal_area);
        let (min_date, max_date) = heatmap::grid_bounds(content_area, today);
        let current = self
            .heatmap_selected_date
            .unwrap_or_else(|| heatmap::default_selected_date(&self.heatmap_data, today))
            .clamp(min_date, max_date);
        let next = heatmap::move_cursor(current, delta_days, min_date, max_date);
        if self.heatmap_selected_date == Some(next) {
            false
        } else {
            self.heatmap_selected_date = Some(next);
            true
        }
    }

    fn recompute_heatmap(&mut self) {
        let tz = self.config.timezone;
        let today = timestamp::today_in(tz);
        let min_date = heatmap::full_year_start(today);

        if self.sample_mode {
            self.heatmap_data =
                HeatmapBase::default().merge_records_in(&self.cached_records, tz, Some(min_date));
        } else {
            if self.heatmap_base.is_none() {
                let window_start = in_memory_window_start(tz);
                // Cover the full 53-week Monday start plus ±1 day UTC timezone margin.
                let query_since = today - Duration::days(372);
                match self.load_historical_records(Some(query_since), window_start.pred_opt()) {
                    Ok(records) => {
                        self.heatmap_base =
                            Some(HeatmapBase::from_records_in(&records, tz, Some(min_date)));
                    }
                    Err(error) => {
                        self.heatmap_data.clear();
                        self.heatmap_selected_date = None;
                        self.set_warning(format!("Contribution history unavailable: {error}"));
                        return;
                    }
                }
            }

            if let Some(base) = self.heatmap_base.as_ref() {
                self.heatmap_data = base.merge_records_in(&self.cached_records, tz, Some(min_date));
            }
        }
        if self.heatmap_data.is_empty() {
            self.heatmap_selected_date = None;
        } else if let Some(selected) = self.heatmap_selected_date {
            self.heatmap_selected_date = Some(selected.clamp(min_date, today));
        } else {
            self.heatmap_selected_date =
                Some(heatmap::default_selected_date(&self.heatmap_data, today));
        }
    }

    fn recompute_activity_profile(&mut self) {
        let tz = self.config.timezone;
        let today = timestamp::today_in(tz);
        let min_date = today - Duration::days(365);

        if self.sample_mode {
            self.activity_profile = Some(ActivityProfileBase::default().merge_records_in(
                &self.cached_records,
                tz,
                Some(min_date),
            ));
            return;
        }

        if self.activity_profile_base.is_none() {
            let window_start = in_memory_window_start(tz);
            // Apply -1 day margin for UTC+N local timezones, then filter in-memory by date_for.
            let query_since = min_date - Duration::days(1);
            match self.load_historical_records(Some(query_since), window_start.pred_opt()) {
                Ok(records) => {
                    self.activity_profile_base = Some(ActivityProfileBase::from_records_in(
                        &records,
                        tz,
                        Some(min_date),
                    ));
                }
                Err(error) => {
                    self.activity_profile = None;
                    self.set_warning(format!("Activity profile unavailable: {error}"));
                    return;
                }
            }
        }

        if let Some(base) = self.activity_profile_base.as_ref() {
            self.activity_profile =
                Some(base.merge_records_in(&self.cached_records, tz, Some(min_date)));
        }
    }

    fn recompute_spike_chart(&mut self) {
        let now = Utc::now();
        let start = timestamp::start_of_day_in(now, self.config.timezone);
        self.spike_data = Some(spike_chart::build_spike_data(
            &self.cached_records,
            start,
            now,
            5 * 60,
        ));
    }
}

#[derive(Debug, Serialize)]
struct ViewExport<'a> {
    exported_at: DateTime<Utc>,
    scope: &'static str,
    view: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    filter: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    breadcrumb: Option<&'a str>,
    total_cost: f64,
    total_tokens: u64,
    rows: ExportRows<'a>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum ExportRows<'a> {
    Sessions(&'a [SessionSummary]),
    History(&'a [PeriodSummary]),
    Models(&'a [ModelUsage]),
}

enum HistoryRow<'a> {
    Period(&'a PeriodSummary),
    Model(&'a PeriodSummary, &'a ModelUsage),
}

// ── Helpers ───────────────────────────────────────────────────────────────

/// Lazily load matching period or All-Time records from the read-only SQLite
/// cache so >60d `All Time` and History drill-downs aren't empty.
fn load_historical_session_records(
    read_cache: &mut Option<cache::Cache>,
    providers: &[String],
    no_cost: bool,
    pricing: Option<&cost::PricingEngine>,
    drill_period: Option<&DrillPeriod>,
    in_memory_empty: bool,
) -> Option<Vec<Record>> {
    let (since, until) = if let Some(period) = drill_period {
        let end = if period.is_weekly {
            period.date + Duration::days(6)
        } else {
            period.date
        };
        // Pad by +/-1 day for UTC vs local calendar boundary safety; exact
        // filtering in `tz` happens right after loading.
        (period.date.pred_opt(), end.succ_opt())
    } else {
        (None, None)
    };

    if read_cache.is_none() {
        if let Ok(c) = cache::Cache::open_read_only_with_busy_timeout(TUI_CACHE_BUSY_TIMEOUT) {
            *read_cache = Some(c);
        }
    }
    let cache = read_cache.as_ref()?;
    let mut records = cache.load_entries_filtered(since, until, providers).ok()?;
    if records.is_empty() && !in_memory_empty {
        return None;
    }
    if !no_cost {
        if let Some(engine) = pricing {
            engine.apply_costs(&mut records);
        }
    }
    Some(records)
}

fn record_in_period(record: &Record, period: &DrillPeriod, tz: TimezoneMode) -> bool {
    let d = timestamp::date_for(record.timestamp, tz);
    if period.is_weekly {
        d >= period.date && d <= period.date + Duration::days(6)
    } else {
        d == period.date
    }
}

fn matches_drill_target(record: &Record, target: &DrillTarget) -> bool {
    if let Some(ref client) = target.client {
        if record.provider.as_ref() != client.as_str() {
            return false;
        }
    }
    if let Some(ref model) = target.model {
        let raw = record.model.as_deref().unwrap_or("unknown");
        if display::normalize_model(raw) != *model {
            return false;
        }
    }
    true
}

/// Count distinct non-empty session IDs with non-zero activity within the last 10 minutes of `now`.
#[must_use]
pub(crate) fn count_active_sessions_at(records: &[Record], now: DateTime<Utc>) -> usize {
    let start = now - Duration::minutes(ACTIVE_SESSION_WINDOW_MINUTES);
    let mut sessions = HashSet::new();
    for record in records {
        if record.timestamp >= start
            && record.timestamp <= now
            && (record.total_tokens() > 0 || record.cost_usd.unwrap_or(0.0) > 0.0)
        {
            if let Some(sid) = record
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
        || s.raw_client.to_lowercase().contains(filter_lower)
        || s.dominant_model.to_lowercase().contains(filter_lower)
        || s.raw_dominant_model.to_lowercase().contains(filter_lower)
        || crate::display::infer_api_provider(s.effective_raw_dominant_model())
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
    rollup::recompute_summary_totals(summary);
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

#[must_use]
fn in_memory_window_start(tz: crate::config::TimezoneMode) -> NaiveDate {
    Scope::Month.since_in(tz) - Duration::days(30)
}

fn load_cached_range(
    read_cache: &mut Option<cache::Cache>,
    pricing: Option<&cost::PricingEngine>,
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
    providers: &[String],
) -> crate::error::Result<Vec<Record>> {
    if read_cache.is_none() {
        *read_cache = Some(cache::Cache::open_read_only_with_busy_timeout(
            TUI_CACHE_BUSY_TIMEOUT,
        )?);
    }

    if let Some(c) = read_cache.as_ref() {
        if let Ok(mut entries) = c.load_entries_filtered(since, until, providers) {
            if let Some(engine) = pricing {
                engine.apply_costs(&mut entries);
            }
            return Ok(entries);
        }
    }

    // Reopen once in case the database file was recreated externally.
    *read_cache = None;
    let c = cache::Cache::open_read_only_with_busy_timeout(TUI_CACHE_BUSY_TIMEOUT)?;
    let mut entries = c.load_entries_filtered(since, until, providers)?;
    if let Some(engine) = pricing {
        engine.apply_costs(&mut entries);
    }
    *read_cache = Some(c);
    Ok(entries)
}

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

fn load_records_from_cache(
    c: &cache::Cache,
    pricing: Option<&cost::PricingEngine>,
    providers: &[String],
    tz: crate::config::TimezoneMode,
) -> crate::error::Result<Vec<Record>> {
    // Load everything — the TUI filters in memory for card summaries.
    // We load the last ~60 days to keep things bounded.
    let since = in_memory_window_start(tz);
    let mut entries = c.load_entries_filtered(Some(since), None, providers)?;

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
            unpriced_requests: 0,
            total_cache_creation_override: None,
            total_cache_read_override: None,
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
        use chrono::TimeZone;

        let details = vec![ModelUsage::default(); 4];
        let records = vec![
            Record {
                timestamp: Utc.with_ymd_and_hms(2026, 6, 1, 10, 0, 0).unwrap(),
                provider: std::borrow::Cow::Borrowed("claude-code"),
                model: Some("claude-sonnet-4-6".to_string()),
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(0.01),
                message_id: None,
                request_id: None,
                session_id: Some("s1".to_string()),
            },
            Record {
                timestamp: Utc.with_ymd_and_hms(2026, 6, 2, 10, 0, 0).unwrap(),
                provider: std::borrow::Cow::Borrowed("codex"),
                model: Some("gpt-5".to_string()),
                input_tokens: 20,
                output_tokens: 10,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(0.02),
                message_id: None,
                request_id: None,
                session_id: Some("s2".to_string()),
            },
            Record {
                timestamp: Utc.with_ymd_and_hms(2026, 6, 3, 10, 0, 0).unwrap(),
                provider: std::borrow::Cow::Borrowed("opencode"),
                model: Some("vertexai.claude-opus-4-6".to_string()),
                input_tokens: 5,
                output_tokens: 5,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(0.005),
                message_id: None,
                request_id: None,
                session_id: Some("s3".to_string()),
            },
        ];
        let sessions = rollup::aggregate_by_session_in(&records, TimezoneMode::Utc);
        assert_eq!(table_row_count(&details, &[], &sessions, false, true), 4);

        let mut sorted = sessions;
        sort_sessions(&mut sorted, SortOrder::CostDesc);
        assert_eq!(sorted[0].session_id, "s2");
        assert!(matches_session_filter(&sorted[0], "codex"));
        assert!(matches_session_filter(&sorted[0], "openai"));
        assert!(!matches_session_filter(&sorted[0], "claude"));

        let s1 = sorted.iter().find(|s| s.session_id == "s1").expect("s1");
        assert!(matches_session_filter(s1, "claude-code"));
        assert!(matches_session_filter(s1, "claude code"));
        assert!(matches_session_filter(s1, "anthropic"));
        assert_eq!(
            display::infer_api_provider(s1.effective_raw_dominant_model()),
            "Anthropic"
        );

        let s3 = sorted.iter().find(|s| s.session_id == "s3").expect("s3");
        assert!(matches_session_filter(s3, "vertex"));
        assert_eq!(
            display::infer_api_provider(s3.effective_raw_dominant_model()),
            "Vertex AI"
        );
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
            unpriced_requests: 0,
            total_cache_creation_override: None,
            total_cache_read_override: None,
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
            unpriced_requests: 0,
            total_cache_creation_override: None,
            total_cache_read_override: None,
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
            unpriced_requests: 0,
            total_cache_creation_override: None,
            total_cache_read_override: None,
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
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(0.5),
            message_id: None,
            request_id: None,
            session_id: Some("sess-1".to_string()),
        };

        let mut app = make_test_app(cfg.clone(), vec![rec]);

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
        assert_eq!(app.active_session_count, 1);
    }

    fn make_test_app(cfg: Config, records: Vec<Record>) -> App {
        let mut app = App::empty_state(&cfg, Scope::Today, false);
        app.cached_records = records;
        app.initial_load_done = true;
        app.dirty = false;
        app.read_cache = Some(cache::Cache::open_in_memory());
        app
    }

    #[test]
    fn count_active_sessions_counts_distinct_non_empty_non_zero_within_10_minutes() {
        let now = Utc::now();
        let make = |mins_ago: i64, sid: Option<&str>, tokens: u64, cost: Option<f64>| Record {
            timestamp: now - Duration::minutes(mins_ago),
            provider: std::borrow::Cow::Borrowed("claude-code"),
            model: Some("claude-sonnet-4-6".to_string()),
            input_tokens: tokens,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: cost,
            message_id: None,
            request_id: None,
            session_id: sid.map(str::to_string),
        };
        let records = vec![
            make(1, Some("s1"), 15, Some(0.01)),
            make(3, Some("s1"), 15, Some(0.01)), // duplicate session
            make(9, Some("s2"), 0, Some(0.02)),  // non-zero cost counts
            make(2, Some("s-empty"), 0, Some(0.0)), // zero tokens & zero cost ignored
            make(2, Some("s-none"), 0, None),    // zero tokens & None cost ignored
            make(11, Some("s-old"), 50, Some(0.05)), // outside 10-minute window
            make(2, None, 15, Some(0.01)),
            make(2, Some("   "), 15, Some(0.01)),
        ];
        assert_eq!(count_active_sessions_at(&records, now), 2);
    }

    #[test]
    fn heatmap_cursor_keys_and_mouse_click_update_selection() {
        use crossterm::event::KeyModifiers;

        let mut app = make_test_app(Config::default(), Vec::new());
        let today = timestamp::today_in(app.config.timezone);
        app.fullscreen = FullscreenView::Heatmap;
        app.heatmap_data = vec![HeatmapDay {
            date: today,
            total_tokens: 1_000,
            total_cost: 0.25,
            request_count: 2,
            dominant_provider: "Anthropic".to_string(),
        }];
        app.heatmap_selected_date = Some(today);
        let term_area = Rect::new(0, 0, 120, 24);

        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(app.handle_key_in(key(KeyCode::Char('k')), term_area));
        assert_eq!(app.heatmap_selected_date, Some(today - Duration::days(1)));

        assert!(app.handle_key_in(key(KeyCode::Char('h')), term_area));
        assert_eq!(app.heatmap_selected_date, Some(today - Duration::days(8)));

        assert!(app.handle_key_in(key(KeyCode::Right), term_area));
        assert_eq!(app.heatmap_selected_date, Some(today - Duration::days(1)));

        assert!(app.handle_key_in(key(KeyCode::Down), term_area));
        assert_eq!(app.heatmap_selected_date, Some(today));

        // Clicking the top-left grid cell selects display_start
        let content_area = dashboard::fullscreen_content_area(term_area);
        let grid = heatmap::grid_geometry(content_area, today).expect("grid fits");
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: grid.inner.x + 4,
            row: grid.inner.y + 1,
            modifiers: KeyModifiers::NONE,
        };
        assert!(app.handle_mouse(click, term_area));
        assert_eq!(app.heatmap_selected_date, Some(grid.display_start));
    }

    #[test]
    fn empty_heatmap_ignores_cursor_keys_and_mouse_clicks() {
        use crossterm::event::KeyModifiers;

        let mut app = make_test_app(Config::default(), Vec::new());
        let today = timestamp::today_in(app.config.timezone);
        app.fullscreen = FullscreenView::Heatmap;
        let term_area = Rect::new(0, 0, 120, 24);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        assert!(!app.handle_key_in(key(KeyCode::Char('h')), term_area));
        assert!(!app.handle_key_in(key(KeyCode::Char('j')), term_area));
        assert!(!app.handle_key_in(key(KeyCode::Char('k')), term_area));
        assert!(!app.handle_key_in(key(KeyCode::Char('l')), term_area));
        assert_eq!(app.heatmap_selected_date, None);

        let content_area = dashboard::fullscreen_content_area(term_area);
        let grid = heatmap::grid_geometry(content_area, today).expect("grid fits");
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: grid.inner.x + 4,
            row: grid.inner.y + 1,
            modifiers: KeyModifiers::NONE,
        };
        assert!(!app.handle_mouse(click, term_area));
        assert_eq!(app.heatmap_selected_date, None);
    }

    #[test]
    fn heatmap_loads_week_zero_and_caches_historical_base_across_data_changes() {
        let tz = crate::config::TimezoneMode::Utc;
        let cfg = Config {
            timezone: tz,
            ..Default::default()
        };
        let today = timestamp::today_in(tz);
        let week0_monday = heatmap::full_year_start(today);
        let now = Utc::now();

        let historical_rec = Record {
            timestamp: week0_monday.and_hms_opt(12, 0, 0).unwrap().and_utc(),
            provider: std::borrow::Cow::Borrowed("claude-code"),
            model: Some("claude-sonnet-4-6".to_string()),
            input_tokens: 500,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(0.50),
            message_id: Some("hist-1".to_string()),
            request_id: None,
            session_id: Some("hist-sess".to_string()),
        };
        let recent_rec = Record {
            timestamp: now - Duration::minutes(2),
            provider: std::borrow::Cow::Borrowed("codex"),
            model: Some("gpt-5".to_string()),
            input_tokens: 300,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(0.30),
            message_id: Some("rec-1".to_string()),
            request_id: None,
            session_id: Some("rec-sess".to_string()),
        };

        let mut cache = cache::Cache::open_in_memory();
        cache
            .write_file_entries(&[(
                "claude-code",
                std::path::Path::new("/tmp/hist.jsonl"),
                1,
                vec![historical_rec],
            )])
            .expect("seed historical record");

        let mut app = make_test_app(cfg, vec![recent_rec]);
        app.read_cache = Some(cache);
        app.fullscreen = FullscreenView::Heatmap;

        // First open queries SQLite via self.read_cache and populates heatmap_base
        app.recompute_heatmap();
        assert!(app.heatmap_base.is_some());
        assert!(
            app.heatmap_data.iter().any(|d| d.date == week0_monday),
            "week-0 Monday ({week0_monday}) must be included in 53-week heatmap"
        );
        assert!(app.heatmap_data.iter().any(|d| d.date == today));

        // Replace read_cache with an EMPTY DB to prove subsequent refreshes reuse cached base!
        app.read_cache = Some(cache::Cache::open_in_memory());
        app.cached_records.push(Record {
            timestamp: now - Duration::minutes(1),
            provider: std::borrow::Cow::Borrowed("codex"),
            model: Some("gpt-5".to_string()),
            input_tokens: 700,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(0.70),
            message_id: Some("rec-2".to_string()),
            request_id: None,
            session_id: Some("rec-sess".to_string()),
        });
        app.recompute_heatmap();

        // Historical week-0 day is preserved from heatmap_base, and today's tokens merged live!
        assert!(app.heatmap_data.iter().any(|d| d.date == week0_monday));
        let today_day = app
            .heatmap_data
            .iter()
            .find(|d| d.date == today)
            .expect("today day present");
        assert_eq!(today_day.total_tokens, 1_000);

        // Changing timezone invalidates the cached base
        let old = app.config.clone();
        app.settings_state.draft.timezone = crate::config::TimezoneMode::Local;
        app.apply_saved_config(&old, false);
        assert!(app.heatmap_base.is_none());
        assert!(app.activity_profile_base.is_none());
    }

    #[test]
    fn reload_from_cache_returns_dirty_when_active_sessions_expire_and_rollover_refreshes_visual() {
        let mut cache = cache::Cache::open_in_memory();
        let now = Utc::now();
        let old_today_rec = Record {
            timestamp: now - Duration::minutes(15),
            provider: std::borrow::Cow::Borrowed("claude-code"),
            model: Some("claude-sonnet-4-6".to_string()),
            input_tokens: 200,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(0.20),
            message_id: Some("m1".to_string()),
            request_id: None,
            session_id: Some("sess-expired".to_string()),
        };
        cache
            .write_file_entries(&[(
                "claude-code",
                std::path::Path::new("/tmp/test.jsonl"),
                1,
                vec![old_today_rec],
            )])
            .expect("seed cache");

        let mut app = make_test_app(Config::default(), Vec::new());
        app.read_cache = Some(cache);
        // Seed initial state so cards & models already match, except active_session_count was 1
        assert!(app.reload_from_cache());
        app.active_session_count = 1;
        // Now reload_from_cache sees active_session_count drop 1 -> 0 and MUST return true!
        assert!(
            app.reload_from_cache(),
            "reload_from_cache must return dirty when active_session_count changes"
        );
        assert_eq!(app.active_session_count, 0);

        // Midnight rollover must invalidate visual bases and refresh active fullscreen visual
        app.fullscreen = FullscreenView::ActivityProfile;
        app.activity_profile_base = Some(ActivityProfileBase::default());
        app.activity_profile = None;
        app.last_today = timestamp::today_in(app.config.timezone) - Duration::days(1);
        app.dirty = false;
        assert!(app.handle_event(&Event::Tick, Rect::new(0, 0, 100, 24)));
        assert!(
            app.activity_profile.is_some(),
            "active fullscreen visual must refresh on midnight rollover"
        );
    }

    #[test]
    fn normalize_hotkey_maps_cyrillic_and_greek_layouts() {
        // Russian ЙЦУКЕН
        for (src, dst) in [
            ('е', 't'),
            ('ц', 'w'),
            ('ь', 'm'),
            ('ф', 'a'),
            ('ы', 's'),
            ('п', 'g'),
            ('р', 'h'),
            ('у', 'e'),
            ('с', 'c'),
            ('м', 'v'),
            ('о', 'j'),
            ('л', 'k'),
            ('й', 'q'),
            ('Ы', 'S'),
            ('З', 'P'),
            ('ч', 'x'),
            ('ш', 'i'),
            ('з', 'p'),
            ('в', 'd'),
            ('В', 'D'),
            ('н', 'y'),
            ('т', 'n'),
        ] {
            assert_eq!(normalize_hotkey(src), dst, "Russian '{src}' -> '{dst}'");
        }

        // Ukrainian ЙЦУКЕН specifics
        assert_eq!(normalize_hotkey('і'), 's');
        assert_eq!(normalize_hotkey('І'), 'S');

        // Greek QWERTY layout
        for (src, dst) in [
            ('τ', 't'),
            ('ς', 'w'),
            ('μ', 'm'),
            ('α', 'a'),
            ('σ', 's'),
            ('γ', 'g'),
            ('η', 'h'),
            ('ε', 'e'),
            ('ψ', 'c'),
            ('ω', 'v'),
            ('ξ', 'j'),
            ('κ', 'k'),
            ('\u{037E}', 'q'),
            ('Σ', 'S'),
            ('Π', 'P'),
            ('χ', 'x'),
            ('ι', 'i'),
            ('π', 'p'),
            ('δ', 'd'),
            ('Δ', 'D'),
            ('υ', 'y'),
            ('ν', 'n'),
        ] {
            assert_eq!(normalize_hotkey(src), dst, "Greek '{src}' -> '{dst}'");
        }

        // ASCII semicolon must NEVER be mapped to 'q' (or quit the app).
        assert_eq!(normalize_hotkey(';'), ';');

        // Latin chars pass through unchanged.
        assert_eq!(normalize_hotkey('q'), 'q');
        assert_eq!(normalize_hotkey('P'), 'P');
    }

    #[test]
    fn ascii_semicolon_never_quits_and_confirming_save_normalizes_hotkeys() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Today);

        // Pressing ASCII `;` in dashboard or fullscreen must NOT quit.
        assert!(!app.handle_key(KeyEvent::from(KeyCode::Char(';'))));
        assert!(!app.should_quit);
        app.fullscreen = FullscreenView::Heatmap;
        assert!(!app.handle_key(KeyEvent::from(KeyCode::Char(';'))));
        assert!(!app.should_quit);
        app.fullscreen = FullscreenView::None;

        // Inside `confirming_save`, Cyrillic 'т' ('n') cancels and Greek 'υ' ('y') confirms.
        app.show_settings = true;
        app.settings_state.unsaved = true;
        app.settings_state.confirming_save = true;
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('т'))));
        assert!(!app.settings_state.confirming_save);

        app.settings_state.confirming_save = true;
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('υ'))));
        assert!(!app.settings_state.confirming_save);
        assert!(!app.settings_state.unsaved);
    }

    #[test]
    fn hotkey_normalization_applies_in_command_mode_but_not_filter_or_settings_edit() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Today);

        // Russian 'ц' -> 'w' switches scope to Week in command mode.
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('ц'))));
        assert_eq!(app.scope, Scope::Week);

        // Greek 'З' / 'Π' -> 'P' cycles theme in command mode.
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('Π'))));
        assert_eq!(app.config.theme, crate::config::TuiTheme::Light);

        // Inside `/` filter input, Cyrillic stays raw (never normalized).
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('/'))));
        assert!(app.filter_active);
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('й'))));
        assert_eq!(app.filter_text, "й");
        assert!(app.handle_key(KeyEvent::from(KeyCode::Esc)));

        // Inside settings text edit, non-ASCII characters stay un-normalized.
        app.show_settings = true;
        app.settings_state.editing = true;
        app.settings_state.selected = SettingField::ALL
            .iter()
            .position(|f| *f == SettingField::Providers)
            .expect("providers field");
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('й'))));
        assert_eq!(app.settings_state.edit_buffer, "й");

        super::super::theme::set_theme(crate::config::TuiTheme::Dark);
    }

    #[test]
    fn enter_drills_from_models_to_sessions_and_esc_pops_while_q_quits() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Today);
        let initial_model_count = app.detail_models.len();
        assert!(initial_model_count >= 2);

        // Select row 1 via 'j' twice -> row 1.
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('j'))));
        assert_eq!(app.selected_row, Some(0));
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('j'))));
        assert_eq!(app.selected_row, Some(1));

        let target_mu = app.detail_models[1].clone();
        let expected_model = display::display_model(&target_mu.model);
        assert!(app.handle_key(KeyEvent::from(KeyCode::Enter)));
        assert!(app.show_sessions);
        assert!(!app.show_history);
        assert!(app.applied_filter.is_empty());
        assert_eq!(
            app.drill_target,
            Some(DrillTarget {
                model: Some(target_mu.model.clone()),
                client: Some(target_mu.provider.clone()),
            })
        );
        assert!(!app.detail_sessions.is_empty());
        assert!(app
            .drill_breadcrumb
            .as_deref()
            .is_some_and(|b| b.contains(&expected_model)));

        // Applying `/` filter inside drilled Sessions keeps breadcrumb intact;
        // first Esc clears the filter while staying drilled, second Esc pops drill.
        let breadcrumb_before = app.drill_breadcrumb.clone();
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('/'))));
        for ch in "sample".chars() {
            assert!(app.handle_key(KeyEvent::from(KeyCode::Char(ch))));
        }
        assert!(app.handle_key(KeyEvent::from(KeyCode::Enter)));
        assert_eq!(app.applied_filter, "sample");
        assert_eq!(app.drill_breadcrumb, breadcrumb_before);

        // First Esc clears applied_filter FIRST, staying in drilled Sessions.
        assert!(app.handle_key(KeyEvent::from(KeyCode::Esc)));
        assert!(app.applied_filter.is_empty());
        assert!(app.show_sessions);
        assert_eq!(app.drill_breadcrumb, breadcrumb_before);

        // Second Esc pops cleanly back to Models with prior selection restored.
        assert!(app.handle_key(KeyEvent::from(KeyCode::Esc)));
        assert!(!app.show_sessions);
        assert!(app.applied_filter.is_empty());
        assert!(app.drill_target.is_none());
        assert!(app.drill_breadcrumb.is_none());
        assert_eq!(app.selected_row, Some(1));
        assert_eq!(app.detail_models.len(), initial_model_count);
        assert!(!app.should_quit);

        // Drill again, then verify 'q' quits immediately without popping first.
        assert!(app.handle_key(KeyEvent::from(KeyCode::Enter)));
        assert!(app.show_sessions);
        assert!(!app.handle_key(KeyEvent::from(KeyCode::Char('q'))));
        assert!(app.should_quit);
    }

    #[test]
    fn enter_drills_from_history_to_period_models_with_breadcrumb_and_esc_pops() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Month);

        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('h'))));
        assert!(app.show_history);
        assert!(!app.history_summaries.is_empty());

        let expected_label = app.history_summaries[0].label.clone();
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('j'))));
        assert_eq!(app.selected_row, Some(0));

        assert!(app.handle_key(KeyEvent::from(KeyCode::Enter)));
        assert!(!app.show_history);
        assert!(!app.show_sessions);
        assert_eq!(
            app.drill_breadcrumb.as_deref(),
            Some(format!("This Month · History › {expected_label}").as_str())
        );
        assert!(!app.detail_models.is_empty());

        // Esc pops back to History view.
        assert!(app.handle_key(KeyEvent::from(KeyCode::Esc)));
        assert!(app.show_history);
        assert!(app.drill_breadcrumb.is_none());
        assert_eq!(app.selected_row, Some(0));
    }

    #[test]
    fn mouse_header_click_and_second_row_click_work() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Month);
        let area = Rect::new(0, 0, 80, 30);

        let initial_sort = app.sort_order;
        let header_click = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 10,
            row: 9,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(app.handle_event(&Event::Mouse(header_click), area));
        assert_eq!(app.sort_order, initial_sort.next());

        // First click on row 0 selects row 0.
        let row0_click = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 10,
            row: 10,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(app.handle_event(&Event::Mouse(row0_click), area));
        assert_eq!(app.selected_row, Some(0));
        assert!(!app.show_sessions);

        // Second click on already-selected row 0 triggers drill-down.
        assert!(app.handle_event(&Event::Mouse(row0_click), area));
        assert!(app.show_sessions);
    }

    #[test]
    fn p_cycles_theme_live_and_sets_confirmation_toast() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Today);
        assert_eq!(app.config.theme, crate::config::TuiTheme::Dark);
        assert_eq!(
            super::super::theme::current_theme(),
            crate::config::TuiTheme::Dark
        );

        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('P'))));
        assert_eq!(app.config.theme, crate::config::TuiTheme::Light);
        assert_eq!(
            super::super::theme::current_theme(),
            crate::config::TuiTheme::Light
        );
        assert_eq!(app.active_notice(), Some("Theme: Light"));

        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('P'))));
        assert_eq!(app.config.theme, crate::config::TuiTheme::Colorblind);
        assert_eq!(
            super::super::theme::current_theme(),
            crate::config::TuiTheme::Colorblind
        );
        assert_eq!(app.active_notice(), Some("Theme: Colorblind"));

        // Also works inside fullscreen heatmap/spike view.
        app.fullscreen = FullscreenView::Heatmap;
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('P'))));
        assert_eq!(app.config.theme, crate::config::TuiTheme::Dark);
        assert_eq!(
            super::super::theme::current_theme(),
            crate::config::TuiTheme::Dark
        );
    }

    #[test]
    fn export_view_to_dir_writes_valid_json_for_all_modes() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Week);
        let dir = tempfile::tempdir().expect("tempdir");

        // Models view export
        let models_path = app
            .export_view_to_dir(dir.path())
            .expect("export models view");
        let name = models_path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("filename");
        assert!(name.starts_with("tokemon-export-") && name.ends_with(".json"));
        let models_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&models_path).unwrap()).unwrap();
        assert_eq!(models_json["view"], "models");
        assert!(!models_json["rows"].as_array().unwrap().is_empty());

        // History view export
        app.handle_key(KeyEvent::from(KeyCode::Char('h')));
        let history_path = app
            .export_view_to_dir(dir.path())
            .expect("export history view");
        let history_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&history_path).unwrap()).unwrap();
        assert_eq!(history_json["view"], "history");
        assert!(!history_json["rows"].as_array().unwrap().is_empty());

        // Sessions view export
        app.handle_key(KeyEvent::from(KeyCode::Char('e')));
        let sessions_path = app
            .export_view_to_dir(dir.path())
            .expect("export sessions view");
        let sessions_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&sessions_path).unwrap()).unwrap();
        assert_eq!(sessions_json["view"], "sessions");
        assert!(!sessions_json["rows"].as_array().unwrap().is_empty());

        // Rapid same-second exports must produce 3 distinct files without overwriting.
        assert_ne!(models_path, history_path);
        assert_ne!(history_path, sessions_path);
        assert_ne!(models_path, sessions_path);
        assert!(models_path.exists());
        assert!(history_path.exists());
        assert!(sessions_path.exists());
        let models_still_intact: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&models_path).unwrap()).unwrap();
        assert_eq!(models_still_intact["view"], "models");
    }

    #[test]
    fn mouse_wheel_scrolls_rendered_rows_and_click_matches_visual_row() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Month);
        // Switch to History so there are many rows (> table body height).
        app.handle_key(KeyEvent::from(KeyCode::Char('h')));
        assert!(app.selectable_row_count() > 15);

        // Terminal height 18 -> cards hidden (height < 20), usage table is Rect(0, 1, 80, 16)
        // -> inner is (1, 2, 78, 14) -> header at y=2, body at y=3..16 (13 body rows).
        let area = Rect::new(0, 0, 80, 18);
        let click_row0 = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 5,
            row: 3,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(app.handle_event(&Event::Mouse(click_row0), area));
        assert_eq!(app.selected_row, Some(0));
        assert_eq!(app.scroll_offset, 0);

        let render_first_body_line = |app: &App| -> String {
            let backend = TestBackend::new(area.width, area.height);
            let mut terminal = Terminal::new(backend).expect("terminal");
            terminal
                .draw(|frame| dashboard::render(frame, app))
                .expect("draw");
            let buf = terminal.backend().buffer();
            (1..area.width - 1)
                .map(|x| buf[(x, 3)].symbol())
                .collect::<String>()
        };

        let before_scroll = render_first_body_line(&app);

        // Scroll wheel down over the table while row 0 is selected.
        let wheel_down = MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollDown,
            column: 10,
            row: 5,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(app.handle_event(&Event::Mouse(wheel_down), area));
        assert_eq!(app.scroll_offset, MOUSE_SCROLL_ROWS);
        assert_eq!(app.selected_row, Some(usize::from(MOUSE_SCROLL_ROWS)));

        let after_scroll = render_first_body_line(&app);
        assert_ne!(
            before_scroll, after_scroll,
            "scrolling wheel down with row 0 selected must advance the visually rendered first row"
        );

        // Clicking visual body row 2 (screen y = 3 + 2 = 5) selects data row scroll_offset + 2.
        let click_visual_row2 = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 5,
            row: 5,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(app.handle_event(&Event::Mouse(click_visual_row2), area));
        assert_eq!(app.selected_row, Some(usize::from(MOUSE_SCROLL_ROWS) + 2));
    }

    #[test]
    fn resize_and_card_toggle_keep_selected_row_visible() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Month);
        app.handle_key(KeyEvent::from(KeyCode::Char('h')));
        assert!(app.selectable_row_count() > 20);

        let tall = Rect::new(0, 0, 80, 34);
        app.handle_event(&Event::Resize(tall.width, tall.height), tall);
        // Select row 15 (visible on tall terminal).
        for _ in 0..=15 {
            app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char('j'))), tall);
        }
        assert_eq!(app.selected_row, Some(15));

        // Shrink terminal so row 15 would fall below viewport unless scroll_offset advances.
        let short = Rect::new(0, 0, 80, 14);
        app.handle_event(&Event::Resize(short.width, short.height), short);
        let start = usize::from(app.scroll_offset);
        let end = start + usize::from(app.table_body_rows);
        assert!(
            (start..end).contains(&15),
            "selected row 15 must remain in visible viewport {start}..{end} after resize"
        );

        // Hide all cards on a 30-row terminal, select deep row, then restore a card (shrinking table).
        let med = Rect::new(0, 0, 80, 30);
        for ch in ['T', 'W', 'M', 'A'] {
            app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char(ch))), med);
        }
        assert!(!app.card_visibility.any_visible());
        app.scroll_offset = 0;
        app.selected_row = Some(20);
        app.ensure_selected_visible();
        // Restore Today card -> table shrinks by 7 rows; selected row 20 must stay visible!
        app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char('T'))), med);
        let start = usize::from(app.scroll_offset);
        let end = start + usize::from(app.table_body_rows);
        assert!(
            (start..end).contains(&20),
            "selected row 20 must stay in viewport {start}..{end} after toggling card back on"
        );
    }

    #[test]
    fn drill_down_handles_multi_model_sessions_exact_matching_and_history_subrows() {
        use chrono::TimeZone;

        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Utc::now();
        let today = timestamp::start_of_day_in(now, TimezoneMode::Utc) + Duration::hours(1);
        let cfg = Config::default();
        let mut app = App::empty_state(&cfg, Scope::Today, true);
        app.cached_records = vec![
            // Multi-model session: dominant is opus-4-6 (100k), secondary is sonnet-4-6 (2k).
            Record {
                timestamp: today,
                provider: std::borrow::Cow::Borrowed("claude-code"),
                model: Some("claude-opus-4-6".to_string()),
                input_tokens: 90_000,
                output_tokens: 10_000,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(2.0),
                message_id: Some("m1".to_string()),
                request_id: Some("r1".to_string()),
                session_id: Some("multi-sess".to_string()),
            },
            Record {
                timestamp: today + Duration::minutes(1),
                provider: std::borrow::Cow::Borrowed("claude-code"),
                model: Some("claude-sonnet-4-6".to_string()),
                input_tokens: 1_500,
                output_tokens: 500,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(0.05),
                message_id: Some("m2".to_string()),
                request_id: Some("r2".to_string()),
                session_id: Some("multi-sess".to_string()),
            },
            // Same model on a different client (opencode via Vertex AI)
            Record {
                timestamp: today + Duration::minutes(2),
                provider: std::borrow::Cow::Borrowed("opencode"),
                model: Some("vertexai.claude-sonnet-4-6".to_string()),
                input_tokens: 3_000,
                output_tokens: 500,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(0.06),
                message_id: Some("m3".to_string()),
                request_id: Some("r3".to_string()),
                session_id: Some("opencode-sess".to_string()),
            },
            // Prefix-trap models: gpt-5 vs gpt-5.3-codex
            Record {
                timestamp: today + Duration::minutes(3),
                provider: std::borrow::Cow::Borrowed("codex"),
                model: Some("gpt-5".to_string()),
                input_tokens: 500,
                output_tokens: 100,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(0.01),
                message_id: Some("m4".to_string()),
                request_id: Some("r4".to_string()),
                session_id: Some("gpt5-only".to_string()),
            },
            Record {
                timestamp: today + Duration::minutes(4),
                provider: std::borrow::Cow::Borrowed("codex"),
                model: Some("gpt-5.3-codex".to_string()),
                input_tokens: 500,
                output_tokens: 100,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(0.02),
                message_id: Some("m5".to_string()),
                request_id: Some("r5".to_string()),
                session_id: Some("gpt53-only".to_string()),
            },
        ];
        app.recompute_detail();

        // 1. Drill into non-dominant model (sonnet-4-6 on claude-code) under GroupBy::ModelClient:
        // must find `multi-sess` with ONLY its sonnet-4-6 tokens (2000), and NOT `opencode-sess`!
        let sonnet_cc_idx = app
            .detail_models
            .iter()
            .position(|m| m.model == "claude-sonnet-4-6" && m.provider == "claude-code")
            .expect("sonnet claude-code row");
        app.selected_row = Some(sonnet_cc_idx);
        assert!(app.handle_key(KeyEvent::from(KeyCode::Enter)));
        assert!(app.show_sessions);
        assert_eq!(app.detail_sessions.len(), 1);
        assert_eq!(app.detail_sessions[0].session_id, "multi-sess");
        assert_eq!(app.detail_sessions[0].total_tokens, 2_000);
        assert!(app.handle_key(KeyEvent::from(KeyCode::Esc)));

        // 2. Drill into `gpt-5` must NOT include `gpt-5.3-codex` (exact normalized match).
        let gpt5_idx = app
            .detail_models
            .iter()
            .position(|m| m.model == "gpt-5")
            .expect("gpt-5 row");
        app.selected_row = Some(gpt5_idx);
        assert!(app.handle_key(KeyEvent::from(KeyCode::Enter)));
        assert_eq!(app.detail_sessions.len(), 1);
        assert_eq!(app.detail_sessions[0].session_id, "gpt5-only");
        assert!(app.handle_key(KeyEvent::from(KeyCode::Esc)));

        // 3. Pressing Enter on an indented model sub-row in History drills directly into
        // that period + model's Sessions!
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char('h'))));
        assert!(app.show_history);
        assert_eq!(app.history_summaries.len(), 1);
        let subrow_model = app.history_summaries[0].models[0].clone();
        // Row 0 = period header, Row 1 = first indented model sub-row.
        app.selected_row = Some(1);
        assert!(app.handle_key(KeyEvent::from(KeyCode::Enter)));
        assert!(app.show_sessions);
        assert!(!app.show_history);
        assert!(app.drill_period.is_some());
        assert_eq!(
            app.drill_target,
            Some(DrillTarget {
                model: Some(subrow_model.model),
                client: Some(subrow_model.provider),
            })
        );
        assert!(!app.detail_sessions.is_empty());

        // 4. All-Time >60d SQLite cache drill-down lazily loads older sessions!
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cache.db");
        let mut cache =
            cache::Cache::open_writable_path(&db_path, TUI_CACHE_BUSY_TIMEOUT).expect("open cache");
        let old_ts = Utc.with_ymd_and_hms(2025, 1, 15, 12, 0, 0).unwrap();
        let old_rec = Record {
            timestamp: old_ts,
            provider: std::borrow::Cow::Borrowed("claude-code"),
            model: Some("claude-opus-4-6".to_string()),
            input_tokens: 4_000,
            output_tokens: 1_000,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(0.15),
            message_id: Some("old-m1".to_string()),
            request_id: Some("old-r1".to_string()),
            session_id: Some("old-session-2025".to_string()),
        };
        let dummy_file = tmp.path().join("old.jsonl");
        cache
            .write_file_entries(&[("claude-code", dummy_file.as_path(), 1, vec![old_rec])])
            .expect("seed old record");
        drop(cache);

        let mut all_time_app = App::empty_state(&cfg, Scope::AllTime, false);
        all_time_app.read_cache = Some(
            cache::Cache::open_read_only_path(&db_path, TUI_CACHE_BUSY_TIMEOUT)
                .expect("open read cache"),
        );
        all_time_app.all_time_base_models = vec![ModelUsage {
            model: "claude-opus-4-6".to_string(),
            raw_model: "claude-opus-4-6".to_string(),
            provider: "claude-code".to_string(),
            input_tokens: 4_000,
            output_tokens: 1_000,
            cost_usd: 0.15,
            request_count: 1,
            ..Default::default()
        }];
        all_time_app.recompute_detail();
        assert_eq!(all_time_app.detail_models.len(), 1);
        all_time_app.selected_row = Some(0);
        assert!(all_time_app.handle_key(KeyEvent::from(KeyCode::Enter)));
        assert!(all_time_app.show_sessions);
        assert_eq!(all_time_app.detail_sessions.len(), 1);
        assert_eq!(
            all_time_app.detail_sessions[0].session_id,
            "old-session-2025"
        );
    }

    #[test]
    fn sample_mode_settings_changes_rebuild_providers_and_no_cost() {
        use chrono::TimeZone;

        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let anchor = Utc.with_ymd_and_hms(2026, 12, 15, 16, 30, 0).unwrap();
        let mut app = App::new_sample_at(&Config::default(), Scope::Month, anchor);
        assert!(app.detail_models.len() > 2);
        assert!(app.detail_total_cost > 0.0);

        // Filter providers to only "codex" and enable no_cost in settings draft.
        let old = app.config.clone();
        app.settings_state.draft.providers = vec!["codex".to_string()];
        app.settings_state.draft.no_cost = true;
        app.apply_saved_config(&old, false);

        assert!(!app.detail_models.is_empty());
        assert!(app.detail_models.iter().all(|m| m.provider == "codex"));
        assert!((app.detail_total_cost - 0.0).abs() < f64::EPSILON);

        // Clearing providers and disabling no_cost restores all sample providers + costs!
        let old2 = app.config.clone();
        app.settings_state.draft.providers.clear();
        app.settings_state.draft.no_cost = false;
        app.apply_saved_config(&old2, false);

        assert!(app.detail_models.len() > 2);
        assert!(app.detail_total_cost > 0.0);
    }

    #[test]
    fn budget_strip_respects_no_cost_and_fallback_period_spend() {
        let mut cfg = Config::default();
        cfg.budget.monthly = Some(200.0);
        let mut app = make_test_app(cfg, Vec::new());
        app.scope = Scope::Today;
        app.cards[Scope::Today.card_index()].cost = 5.0;
        app.cards[Scope::Month.card_index()].cost = 80.0;

        // Today has no daily/weekly budget -> falls back to Monthly budget using Month's spend!
        let active = budget_bar::active_budget(&app).expect("monthly fallback active");
        assert_eq!(active.label, "Monthly budget");
        assert!((active.spent - 80.0).abs() < 1e-9);
        assert!((active.limit - 200.0).abs() < 1e-9);
        assert!(budget_bar::has_active_budget(&app));

        // Under --no-cost, active_budget and has_active_budget are both suppressed!
        app.config.no_cost = true;
        app.no_cost = true;
        assert_eq!(budget_bar::active_budget(&app), None);
        assert!(!budget_bar::has_active_budget(&app));
    }

    #[test]
    fn activity_profile_key_toggles_and_esc_closes() {
        use crossterm::event::KeyModifiers;

        let mut app = make_test_app(Config::default(), Vec::new());
        let area = Rect::new(0, 0, 100, 30);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        assert!(app.handle_key_in(key(KeyCode::Char('i')), area));
        assert_eq!(app.fullscreen, FullscreenView::ActivityProfile);

        // Pressing 'i' again closes it
        assert!(app.handle_key_in(key(KeyCode::Char('i')), area));
        assert_eq!(app.fullscreen, FullscreenView::None);

        // Open again and close with Esc
        assert!(app.handle_key_in(key(KeyCode::Char('i')), area));
        assert_eq!(app.fullscreen, FullscreenView::ActivityProfile);
        assert!(app.handle_key_in(key(KeyCode::Esc), area));
        assert_eq!(app.fullscreen, FullscreenView::None);
    }

    #[test]
    fn dashboard_renders_header_active_pulse_budget_strip_and_80x24_views() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let mut cfg = Config::default();
        cfg.budget.daily = Some(20.0);
        let mut app = make_test_app(cfg, Vec::new());
        app.cards[0].cost = 10.0;
        app.active_session_count = 2;

        let backend = TestBackend::new(140, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| dashboard::render(frame, &app))
            .unwrap();

        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(rendered.contains("● 2 active"));
        assert!(rendered.contains("Daily budget"));
        assert!(rendered.contains("50.0%"));
        assert!(rendered.contains("$10.00 / $20.00"));
        assert!(rendered.contains("i profile"));

        // Verify heatmap status bar fits comfortably inside 80 cols without redundant `c calendar`
        app.fullscreen = FullscreenView::Heatmap;
        let backend_80 = TestBackend::new(80, 24);
        let mut term_80 = Terminal::new(backend_80).unwrap();
        term_80
            .draw(|frame| dashboard::render(frame, &app))
            .unwrap();
        let heatmap_80: String = term_80
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(heatmap_80.contains("h/j/k/l move"));
        assert!(heatmap_80.contains("click select"));
        assert!(!heatmap_80.contains("c calendar"));
        assert!(heatmap_80.contains("? help"));
        assert!(heatmap_80.contains("q quit"));

        // Verify tight 80-col header falls back to compact `● N` when burn rate text is long
        app.today_active_pace = pacemaker::BurnRate {
            cost_per_hour: 12.34,
            tokens_per_min: 123_400.0,
            window_tokens: 1_000_000,
            window_cost: 6.17,
            active_secs: 1800,
        };
        app.fullscreen = FullscreenView::None;
        term_80
            .draw(|frame| dashboard::render(frame, &app))
            .unwrap();
        let header_row: String = (0..80)
            .map(|x| term_80.backend().buffer()[(x, 0)].symbol())
            .collect();
        assert!(header_row.contains("● 2"), "header_row: {header_row:?}");
        assert!(
            !header_row.contains("● 2 active"),
            "expected compact badge on tight 80-col header: {header_row:?}"
        );

        // Verify help overlay includes activity profile hint
        app.fullscreen = FullscreenView::Heatmap;
        app.show_help = true;
        terminal
            .draw(|frame| dashboard::render(frame, &app))
            .unwrap();
        let heatmap_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(heatmap_rendered.contains("Open 24×7 activity profile"));
    }
}
