use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, Instant};

use crate::timestamp;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::layout::Rect;
use rayon::prelude::*;
use serde::Serialize;

use crate::config::{Config, TimezoneMode};
use crate::display;
use crate::render::{self, format_tokens_short};
use crate::source::SourceSet;
use crate::types::{GroupBy, ModelUsage, PeriodSummary, Record, SessionSummary};
use crate::update::{UpdateCheckInfo, UpdateOptions};
use crate::{cache, cost, dedup, pacemaker, rollup};

use super::command::{self, ExternalAction, ParsedCommand, ViewTarget};
use super::diff::{self, RowKey};
use super::event::Event;
use super::settings_state::{SettingField, SettingsState};
use super::views::dashboard::{self, FullscreenMouseAction, MouseAction, RightClickTarget};
use super::views::date_range::{
    self, CustomDateRange, DatePreset, DateRangeState, MouseAction as DateRangeMouseAction,
};
use super::views::help::{self, MouseAction as HelpMouseAction};
use super::views::provider_filter::{
    self, MouseAction as ProviderFilterMouseAction, ProviderFilterState, ProviderOption,
};
use super::views::settings::{self, MouseAction as SettingsMouseAction};
use super::widgets::activity_profile::{
    self, ActivityProfileBase, ActivityProfileClick, ActivityProfileData, ProfileHover,
};
use super::widgets::api_provider_label;
use super::widgets::bento::{
    self, BentoClick, BentoData, BentoTileId, BottomRightMode, BreakdownMode, InlineProfileMode,
    ProfileControl, TokenMixSegment, VelocityMode,
};
use super::widgets::filter_strip::FilterStripAction;
use super::widgets::header::HeaderAction;
use super::widgets::heatmap::{self, HeatmapBase, HeatmapClick, HeatmapDay, HeatmapHover};
use super::widgets::spike_chart::{self, SpikeClick, SpikeHover, SpikeSeries, SpikeViewMode};
use super::widgets::status_bar::StatusBarAction;
use super::widgets::usage_table::{ColumnWidths, SortColumn, TableTab};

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
        crate::config::TimezoneMode::Local | crate::config::TimezoneMode::Iana(_) => (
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
    Header(HeaderAction),
    BudgetBar,
    Card(Scope),
    TableBack,
    TableBreadcrumb(usize),
    TableTab(TableTab),
    TableColumn(SortColumn),
    TableRow(usize),
    TableGroupBy,
    TableHistoryFoldAll,
    Tile(BentoTileId),
    CacheMixSegment(TokenMixSegment),
    BreakdownTab(BreakdownMode),
    BreakdownClear,
    BreakdownRow(usize),
    BreakdownLogin,
    PaceBudget,
    PaceSessions,
    PaceStreak,
    PacePeak,
    VelocityTab(VelocityMode),
    VelocityExpand,
    VelocityBar(usize),
    BottomRightTab(BottomRightMode),
    BottomRightExpandHeader,
    BottomRightSession(usize),
    InspectorClear,
    InspectorDrill,
    MiniHeatmapCell(usize, usize),
    MiniRhythmCell(usize, usize),
    ProfileControl(ProfileControl),
    ProfileMatrixCell(usize, usize),
    ProfileStats,
    ProfileApiRow(usize),
    FilterStrip(FilterStripAction),
    StatusItem(StatusBarAction),
    FullscreenHeatmap(HeatmapHover),
    FullscreenSpike(SpikeHover),
    FullscreenProfile(ProfileHover),
}

/// Active period drilled into from History view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DrillPeriod {
    pub date: NaiveDate,
    pub label: String,
    pub is_weekly: bool,
}

/// Exact normalized model/client/session target when drilled down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DrillTarget {
    pub model: Option<String>,
    pub client: Option<String>,
    pub session_id: Option<String>,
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
}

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
    /// Live prompt-cache cliff countdown for the most urgent warm active session.
    pub cache_warmth: Option<pacemaker::CacheWarmth>,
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
    /// Collapsed period dates in History accordion mode.
    pub(crate) collapsed_history_periods: BTreeSet<NaiveDate>,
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
    /// Prior `applied_filter` saved when opening `/` so `Esc` cancels live edits cleanly.
    filter_backup: String,
    /// Applied filter (empty = no filter).
    pub applied_filter: String,
    /// Whether the in-app `:` command bar is active.
    pub command_active: bool,
    /// Current `:` command input text (without leading `:`).
    pub command_text: String,
    /// Recent submitted `:` commands for Up/Down history recall.
    command_history: Vec<String>,
    /// Current index into `command_history` while navigating with Up/Down.
    command_history_idx: Option<usize>,
    /// Latest background or explicit release check result for the header badge.
    pub(crate) available_update: Option<UpdateCheckInfo>,
    /// Whether the user dismissed the update header badge via `:update dismiss`.
    pub(crate) update_dismissed: bool,
    /// Queued explicit background update check triggered by `:update check`.
    pending_update_check: bool,
    /// Queued external action requiring TUI suspend or binary restart.
    pending_external_action: Option<ExternalAction>,
    /// Optional API provider filter set via Breakdown APIs or Profile Provider Share.
    pub api_filter: Option<String>,
    /// Current sort order.
    pub sort_order: SortOrder,
    /// Active table sort column.
    pub(crate) sort_column: SortColumn,
    /// Active table sort direction (`true` = descending).
    pub sort_descending: bool,
    /// Latest known terminal area synced every frame.
    pub terminal_area: Rect,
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
    /// Active mode for the fullscreen Velocity / Spikes view.
    pub(crate) spike_view_mode: SpikeViewMode,
    /// Pinned bar index in fullscreen 5m Spikes / Today Hourly view.
    pub(crate) spike_pinned_bucket: Option<usize>,
    /// Scroll offset for the Provider Share list inside fullscreen 24×7 Activity Profile.
    pub(crate) profile_provider_scroll: usize,
    /// Scroll offset for the Bento Breakdown tile.
    pub(crate) breakdown_scroll: usize,
    /// Scroll offset for the Bento Top Sessions view.
    pub(crate) top_sessions_scroll: usize,
    /// Whether the help overlay's `[×]` button is hovered.
    pub help_close_hovered: bool,
    /// Vertical scroll offset inside the help overlay.
    pub help_scroll: usize,
    /// Daily contribution data loaded on demand.
    pub heatmap_data: Vec<HeatmapDay>,
    /// Selected day cursor in the contribution heatmap.
    pub heatmap_selected_date: Option<NaiveDate>,
    /// Today's token activity loaded on demand.
    pub spike_data: Option<SpikeSeries>,
    /// 24×7 activity profile loaded on demand.
    pub activity_profile: Option<ActivityProfileData>,
    /// Whether adaptive multi-tile Bento panes are enabled on wide/tall terminals.
    pub bento_enabled: bool,
    /// Visibility preference for the toggleable inline 24×7 Activity Profile pane.
    pub inline_profile_mode: InlineProfileMode,
    /// Active breakdown mode for the right-sidebar Clients/APIs tile.
    pub breakdown_mode: BreakdownMode,
    /// Active timeline mode for the bottom-left Velocity tile.
    pub velocity_mode: VelocityMode,
    /// Active sub-view for the bottom-right Bento tile.
    pub bottom_right_mode: BottomRightMode,
    /// Precomputed multi-tile analytics backing the adaptive Bento dashboard.
    pub bento: BentoData,
    /// Latest subscription quota (5-hour / weekly limits) for detected tools.
    pub(crate) quota: crate::quota::QuotaReport,
    /// When the quota report was last refreshed (shown as a live age indicator).
    pub(crate) quota_updated_at: Option<chrono::DateTime<Utc>>,
    /// Scroll offset inside the standalone Quota pane.
    pub(crate) quota_scroll: usize,
    /// Pending one-shot background quota refresh triggered by user action or file change.
    pending_quota_refresh: bool,
    /// Throttle timestamp so bursty file watcher events never spam `agy usage`.
    last_auto_quota_refresh: Option<Instant>,
    /// Currently keyboard-focused dashboard pane (`Tab` / `Shift+Tab` / `:focus`).
    pub(crate) focused_pane: Option<crate::config::BentoPane>,
    /// Whether the interactive Bento Layout Editor overlay is shown (`:layout` / `L`).
    pub show_layout_editor: bool,
    /// Interactive state backing the Bento Layout Editor modal.
    pub layout_editor_state: super::views::layout_editor::LayoutEditorState,
    /// Last unfiltered table data-row count, kept stable during active filtering so
    /// reflowed tiles below the table never jump out from under the cursor.
    unfiltered_table_rows: usize,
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
    /// Cached historical (>in-memory window) base for the 53-week contribution heatmap.
    heatmap_base: Option<HeatmapBase>,
    /// Cached historical (>in-memory window) base for the 24×7 activity profile.
    activity_profile_base: Option<ActivityProfileBase>,
}

impl App {
    #[allow(clippy::too_many_lines)]
    #[must_use]
    fn empty_state(config: &Config, initial_scope: Scope, sample_mode: bool) -> Self {
        let (default_sort_order, default_sort_col) = if config.no_cost {
            (SortOrder::TokensDesc, SortColumn::Total)
        } else {
            (SortOrder::CostDesc, SortColumn::Cost)
        };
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
            cache_warmth: None,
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
            collapsed_history_periods: BTreeSet::new(),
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
            filter_backup: String::new(),
            applied_filter: String::new(),
            command_active: false,
            command_text: String::new(),
            command_history: Vec::new(),
            command_history_idx: None,
            available_update: None,
            update_dismissed: false,
            pending_update_check: false,
            pending_external_action: None,
            api_filter: None,
            sort_order: default_sort_order,
            sort_column: default_sort_col,
            sort_descending: true,
            terminal_area: Rect::new(0, 0, 120, 30),
            highlight_map: HashMap::new(),
            hovered: None,
            last_warning: None,
            last_notice: None,
            fullscreen: FullscreenView::None,
            spike_view_mode: SpikeViewMode::Spikes5m,
            spike_pinned_bucket: None,
            profile_provider_scroll: 0,
            breakdown_scroll: 0,
            top_sessions_scroll: 0,
            help_close_hovered: false,
            help_scroll: 0,
            heatmap_data: Vec::new(),
            heatmap_selected_date: None,
            spike_data: None,
            activity_profile: None,
            bento_enabled: config.bento.enabled,
            inline_profile_mode: config.bento.inline_profile,
            breakdown_mode: config.bento.breakdown,
            velocity_mode: config.bento.velocity,
            bottom_right_mode: config.bento.bottom_right,
            bento: BentoData::default(),
            quota: crate::quota::QuotaReport::default(),
            quota_updated_at: None,
            quota_scroll: 0,
            pending_quota_refresh: false,
            last_auto_quota_refresh: None,
            focused_pane: None,
            show_layout_editor: false,
            layout_editor_state: super::views::layout_editor::LayoutEditorState::default(),
            unfiltered_table_rows: 0,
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
            cache_enabled: !sample_mode,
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
            heatmap_base: None,
            activity_profile_base: None,
        }
    }

    /// Create a new app and perform the initial data load.
    pub fn new(config: &Config, initial_scope: Scope, offline: bool) -> Self {
        super::theme::set_theme(config.theme);
        crate::currency::set_active_from_config(
            Some(config.display_currency.as_str()),
            config.fx_rate,
            offline || config.offline,
        );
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
        app.try_refresh_all_time_base("History unavailable");
        app.reload_from_cache();
        if app.inline_profile_mode == InlineProfileMode::Shown {
            app.recompute_activity_profile();
        }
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
        crate::currency::set_active_from_config(
            Some(config.display_currency.as_str()),
            config.fx_rate,
            true,
        );
        let mut app = Self::empty_state(config, initial_scope, true);
        app.sample_anchor = Some(anchor);
        app.quota = crate::quota::sample_report(anchor);
        app.quota_updated_at = Some(anchor);
        app.rebuild_sample_records();
        app.recompute_cards();
        app.recompute_detail();
        if app.inline_profile_mode == InlineProfileMode::Shown {
            app.recompute_activity_profile();
        }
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
        self.rebuild_provider_options();
    }

    #[cfg(test)]
    pub(crate) fn handle_key_for_test(&mut self, key: KeyEvent) -> bool {
        self.handle_key_in(key, Rect::new(0, 0, 120, 30))
    }

    #[cfg(test)]
    fn handle_key(&mut self, key: KeyEvent) -> bool {
        self.handle_key_in(key, Rect::new(0, 0, 120, 30))
    }

    /// Stable table row count used by the dynamic Bento layout engine so active
    /// client/text filters don't shift tiles vertically underneath the pointer.
    #[must_use]
    pub(crate) fn layout_table_row_hint(&self) -> usize {
        if self.applied_filter.is_empty()
            && self.api_filter.is_none()
            && self.disabled_providers.is_empty()
            && self.custom_range.is_none()
        {
            self.selectable_row_count()
        } else {
            self.unfiltered_table_rows.max(self.selectable_row_count())
        }
    }

    fn update_table_body_rows(&mut self, terminal_area: Rect) -> bool {
        if terminal_area.height == 0 {
            return false;
        }
        self.terminal_area = terminal_area;
        let layout = dashboard::dashboard_layout_for_app(terminal_area, self);
        let next = super::widgets::usage_table::body_rows_capacity(layout.usage_table);
        let changed = next != self.table_body_rows;
        self.table_body_rows = next;
        changed
    }

    pub(crate) fn sync_table_viewport(&mut self, terminal_area: Rect) {
        self.terminal_area = terminal_area;
        if self.update_table_body_rows(terminal_area) {
            self.scroll_offset = self.scroll_offset.min(self.max_scroll_offset());
            self.ensure_selected_visible();
        }
        if self.fullscreen == FullscreenView::None
            && terminal_area.width > 0
            && terminal_area.height > 0
        {
            let layout = dashboard::dashboard_layout_for_app(terminal_area, self);
            let needs_profile = layout.bento_profile.is_some()
                || (layout.bento_bottom_right.is_some()
                    && self.bottom_right_mode == BottomRightMode::Rhythm24x7);
            if needs_profile && self.activity_profile.is_none() {
                self.recompute_activity_profile();
            }
            if layout.bento_bottom_right.is_some()
                && self.bottom_right_mode == BottomRightMode::Heatmap
                && self.heatmap_data.is_empty()
                && (!self.cached_records.is_empty() || self.cache_enabled)
            {
                self.recompute_heatmap();
            }
        }
    }

    /// Handle an incoming event. Returns `true` if the UI needs a redraw.
    pub fn handle_event(&mut self, event: &Event, terminal_area: Rect) -> bool {
        self.update_table_body_rows(terminal_area);
        match event {
            Event::Key(key) => {
                let changed = self.handle_key_in(*key, terminal_area);
                self.sync_table_viewport(terminal_area);
                self.dirty |= changed;
                changed
            }
            Event::Mouse(mouse) => {
                let changed = self.handle_mouse(*mouse, terminal_area);
                self.sync_table_viewport(terminal_area);
                self.dirty |= changed;
                changed
            }
            Event::Tick => self.handle_tick(),
            Event::DataChanged => {
                if self.sample_mode {
                    return false;
                }
                // The watcher already wrote to the cache — re-read and refresh visuals.
                let data_changed = self.reload_from_cache();
                if data_changed {
                    self.refresh_active_visual();
                    self.refresh_codex_quota_local();
                    self.request_quota_refresh_throttled();
                }
                self.dirty |= data_changed;
                self.dirty
            }
            Event::Warning(msg) => {
                self.set_warning(msg.clone());
                self.dirty = true;
                true
            }
            Event::UpdateCheckFinished { result, explicit } => {
                self.handle_update_check_finished(result, *explicit)
            }
            Event::QuotaUpdated(report) => {
                if self.sample_mode {
                    return false;
                }
                self.quota = report.clone();
                self.quota_updated_at = Some(Utc::now());
                self.dirty = true;
                true
            }
            Event::Resize(_, _) => {
                self.hovered = None;
                self.settings_state.clear_hover();
                self.provider_filter_state.clear_hover();
                self.date_range_state.clear_hover();
                self.help_close_hovered = false;
                if matches!(self.sort_column, SortColumn::Input | SortColumn::Output) {
                    self.recompute_detail();
                } else {
                    self.scroll_offset = self.scroll_offset.min(self.max_scroll_offset());
                    self.ensure_selected_visible();
                }
                self.dirty = true;
                true
            }
        }
    }

    fn handle_tick(&mut self) -> bool {
        // Background polling runs in `watcher`; on Tick we check whether a
        // calendar day rollover or another writer changed `PRAGMA data_version`.
        let today = timestamp::today_in(self.config.timezone);
        let day_rolled_over = self.check_day_rollover(today);
        let mut base_recovered = false;
        let had_inline_profile =
            self.activity_profile.is_some() || self.inline_profile_mode == InlineProfileMode::Shown;

        if day_rolled_over {
            self.invalidate_visual_bases();
            if self.cache_enabled && !self.sample_mode {
                self.try_refresh_all_time_base("History unavailable");
            }
        } else if self.all_time_base_dirty && self.cache_enabled && !self.sample_mode {
            self.try_refresh_all_time_base("History unavailable");
            base_recovered = !self.all_time_base_dirty;
        }

        if self.cache_enabled
            && !self.sample_mode
            && (day_rolled_over || self.check_cache_data_version_changed())
        {
            let data_changed = self.reload_from_cache();
            if data_changed || day_rolled_over {
                self.refresh_active_visual();
            }
            self.dirty |= data_changed || day_rolled_over;
        } else if day_rolled_over || base_recovered {
            self.recompute_cards();
            self.recompute_detail();
            self.refresh_active_visual();
            self.dirty = true;
        } else {
            let (next_rate, next_pace, next_active_sessions, next_warmth) =
                self.compute_live_pacemaker();
            if next_rate != self.burn_rate
                || next_pace != self.today_active_pace
                || next_active_sessions != self.active_session_count
                || next_warmth != self.cache_warmth
            {
                self.burn_rate = next_rate;
                self.today_active_pace = next_pace;
                self.active_session_count = next_active_sessions;
                self.cache_warmth = next_warmth;
                self.dirty = true;
            }
        }
        if had_inline_profile
            && self.fullscreen == FullscreenView::None
            && self.activity_profile.is_none()
        {
            self.recompute_activity_profile();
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
                let content_h =
                    Self::settings_content_height(self.terminal_area, &self.settings_state);
                let max = self.settings_state.max_scroll_offset(content_h);
                self.settings_state.scroll_offset = self.settings_state.scroll_offset.min(max);
                self.dirty = true;
            }
        }
        self.dirty
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, terminal_area: Rect) -> bool {
        self.terminal_area = terminal_area;
        if self.show_settings {
            return self.handle_settings_mouse(mouse, terminal_area);
        }
        if self.show_provider_filter {
            return self.handle_provider_filter_mouse(mouse, terminal_area);
        }
        if self.show_date_range {
            return self.handle_date_range_mouse(mouse, terminal_area);
        }
        if self.show_help {
            return self.handle_help_mouse(mouse, terminal_area);
        }
        if self.show_layout_editor {
            return self.handle_layout_editor_mouse(mouse, terminal_area);
        }
        if self.filter_active || self.command_active {
            return self.set_hover(None);
        }

        if matches!(mouse.kind, crossterm::event::MouseEventKind::Moved) {
            return self.set_hover(dashboard::hover_target(terminal_area, self, mouse));
        }

        let action_changed = match dashboard::mouse_action(terminal_area, self, mouse) {
            Some(MouseAction::Header(act)) => self.handle_header_action(act),
            Some(MouseAction::OpenBudgetSettings) => {
                let target = self.active_budget_field();
                self.open_settings_at(Some(target))
            }
            Some(MouseAction::SelectScope(scope)) => self.select_scope(scope),
            Some(MouseAction::TableBack) => self.pop_drill(),
            Some(MouseAction::TableBreadcrumb(depth)) => self.pop_drill_to(depth),
            Some(MouseAction::SwitchTableTab(TableTab::Profile)) => {
                self.toggle_inline_or_fullscreen_profile(terminal_area)
            }
            Some(MouseAction::SwitchTableTab(tab)) => self.switch_table_tab(tab),
            Some(MouseAction::SortColumn(col)) => self.sort_by_column(col),
            Some(MouseAction::ToggleHistoryPeriod(date)) => {
                self.toggle_history_period_collapse(date)
            }
            Some(MouseAction::ToggleHistoryFoldAll) => self.toggle_all_history_periods_collapsed(),
            Some(MouseAction::CycleGroupBy) => self.cycle_group_by_mode(),
            Some(MouseAction::SelectRow(row)) => self.click_row(row),
            Some(MouseAction::ScrollUp) => self.scroll_up(MOUSE_SCROLL_ROWS),
            Some(MouseAction::ScrollDown) => self.scroll_down(MOUSE_SCROLL_ROWS),
            Some(MouseAction::Bento(click)) => self.handle_bento_click(click),
            Some(MouseAction::BentoScroll { tile, up }) => {
                self.scroll_bento_tile(tile, up, terminal_area)
            }
            Some(MouseAction::RightClick(target)) => self.handle_right_click(target),
            Some(MouseAction::FilterStrip(act)) => self.handle_filter_strip_action(act),
            Some(MouseAction::StatusBar(act)) => self.handle_status_bar_action(act, terminal_area),
            Some(MouseAction::Fullscreen(fs_act)) => self.handle_fullscreen_mouse_action(fs_act),
            None => false,
        };
        let next_hover = if self.show_settings
            || self.show_provider_filter
            || self.show_date_range
            || self.show_help
            || self.filter_active
            || self.command_active
        {
            None
        } else {
            dashboard::hover_target(terminal_area, self, mouse)
        };
        let hover_changed = self.set_hover(next_hover);
        hover_changed || action_changed
    }

    fn scroll_bento_tile(&mut self, tile: BentoTileId, up: bool, terminal_area: Rect) -> bool {
        let layout = dashboard::dashboard_layout_for_app(terminal_area, self);
        match tile {
            BentoTileId::Breakdown => {
                let Some(rect) = layout.bento_breakdown else {
                    return false;
                };
                let total = match self.breakdown_mode {
                    BreakdownMode::Clients => self.bento.clients.len(),
                    BreakdownMode::ApiProviders => self.bento.api_providers.len(),
                    BreakdownMode::Quota => {
                        crate::quota::rows(&self.quota, chrono::Utc::now()).len()
                    }
                };
                let inner_h = rect.height.saturating_sub(2);
                let budget_h = match self.breakdown_mode {
                    BreakdownMode::Quota => {
                        super::widgets::bento::quota_rows_budget_height(&self.quota, inner_h)
                    }
                    BreakdownMode::Clients | BreakdownMode::ApiProviders => inner_h,
                };
                let max_rows = super::widgets::bento::breakdown_visible_rows(total, budget_h);
                let max_scroll = total.saturating_sub(max_rows);
                let next = if up {
                    self.breakdown_scroll.saturating_sub(1)
                } else {
                    self.breakdown_scroll.saturating_add(1).min(max_scroll)
                };
                if next == self.breakdown_scroll {
                    false
                } else {
                    self.breakdown_scroll = next;
                    true
                }
            }
            BentoTileId::Quota => {
                let Some(rect) = layout.bento_quota else {
                    return false;
                };
                self.scroll_quota_tile(rect, up)
            }
            BentoTileId::BottomRight => {
                let Some(rect) = layout.bento_bottom_right else {
                    return false;
                };
                let max_rows = super::widgets::bento::top_sessions_visible_rows(
                    self.bento.top_sessions.len(),
                    rect.height.saturating_sub(2),
                );
                let max_scroll = self.bento.top_sessions.len().saturating_sub(max_rows);
                let next = if up {
                    self.top_sessions_scroll.saturating_sub(1)
                } else {
                    self.top_sessions_scroll.saturating_add(1).min(max_scroll)
                };
                if next == self.top_sessions_scroll {
                    false
                } else {
                    self.top_sessions_scroll = next;
                    true
                }
            }
            BentoTileId::Velocity | BentoTileId::Profile => false,
        }
    }

    fn handle_right_click(&mut self, target: RightClickTarget) -> bool {
        match target {
            RightClickTarget::Fullscreen => {
                if self.fullscreen == FullscreenView::None {
                    false
                } else {
                    self.fullscreen = FullscreenView::None;
                    self.spike_pinned_bucket = None;
                    true
                }
            }
            RightClickTarget::Breakdown => {
                self.handle_bento_click(BentoClick::ClearBreakdownFilter)
            }
            RightClickTarget::UsageTable => {
                if self.pop_drill() {
                    true
                } else if !self.applied_filter.is_empty() {
                    self.applied_filter.clear();
                    self.filter_text.clear();
                    self.reset_view_state();
                    true
                } else if self.api_filter.is_some() {
                    self.api_filter = None;
                    self.reset_view_state();
                    true
                } else {
                    self.selected_row.take().is_some()
                }
            }
            RightClickTarget::InlineProfile => {
                if self.api_filter.is_some() {
                    self.api_filter = None;
                    self.reset_view_state();
                    true
                } else {
                    self.handle_bento_click(BentoClick::CloseInlineProfile)
                }
            }
            RightClickTarget::Other => self.clear_top_filter_or_drill(),
        }
    }

    fn settings_content_height(terminal_area: Rect, state: &SettingsState) -> usize {
        settings::content_height(terminal_area, state)
    }

    fn handle_settings_hover(&mut self, action: &SettingsMouseAction) -> Option<bool> {
        match action {
            SettingsMouseAction::HoverField(field) => {
                let changed = self.settings_state.hovered_field != *field
                    || self.settings_state.hovered_footer.is_some()
                    || self.settings_state.hovered_close;
                self.settings_state.hovered_field = *field;
                self.settings_state.hovered_footer = None;
                self.settings_state.hovered_close = false;
                Some(changed)
            }
            SettingsMouseAction::HoverFooter(btn) => {
                let changed = self.settings_state.hovered_footer != *btn
                    || self.settings_state.hovered_field.is_some()
                    || self.settings_state.hovered_close;
                self.settings_state.hovered_footer = *btn;
                self.settings_state.hovered_field = None;
                self.settings_state.hovered_close = false;
                Some(changed)
            }
            SettingsMouseAction::HoverClose(hovered) => {
                let changed = self.settings_state.hovered_close != *hovered
                    || self.settings_state.hovered_field.is_some()
                    || self.settings_state.hovered_footer.is_some();
                self.settings_state.hovered_close = *hovered;
                self.settings_state.hovered_field = None;
                self.settings_state.hovered_footer = None;
                Some(changed)
            }
            _ => None,
        }
    }

    fn apply_settings_edit(&mut self) -> bool {
        let field = self.settings_state.current_field();
        let res = field.apply_value(
            &mut self.settings_state.draft,
            &self.settings_state.edit_buffer,
        );
        match res {
            Ok(()) => self.settings_state.unsaved = true,
            Err(message) => {
                self.settings_state.flash_message = Some((message.to_string(), Instant::now()));
            }
        }
        self.settings_state.editing = false;
        self.settings_state.edit_buffer.clear();
        true
    }

    fn handle_settings_mouse(&mut self, mouse: MouseEvent, terminal_area: Rect) -> bool {
        let content_h = Self::settings_content_height(terminal_area, &self.settings_state);
        let Some(action) = settings::mouse_action(terminal_area, self, mouse) else {
            return false;
        };
        if let Some(changed) = self.handle_settings_hover(&action) {
            return changed;
        }
        match action {
            SettingsMouseAction::ActivateField(field) => {
                if self.settings_state.confirming_save
                    || self.settings_state.confirming_discard
                    || self.settings_state.editing
                {
                    return false;
                }
                self.settings_state.selected = field;
                self.settings_state.ensure_selected_visible(content_h);
                self.activate_current_setting()
            }
            SettingsMouseAction::ActivateFieldPrev(field) => {
                if self.settings_state.confirming_save
                    || self.settings_state.confirming_discard
                    || self.settings_state.editing
                {
                    return false;
                }
                self.settings_state.selected = field;
                self.settings_state.ensure_selected_visible(content_h);
                let sf = SettingField::ALL[field];
                if sf.is_enum() {
                    sf.cycle_enum_prev(&mut self.settings_state.draft);
                    self.settings_state.unsaved = true;
                    true
                } else {
                    self.activate_current_setting()
                }
            }
            SettingsMouseAction::ScrollUp => {
                let next = self.settings_state.scroll_offset.saturating_sub(1);
                if next == self.settings_state.scroll_offset {
                    false
                } else {
                    self.settings_state.scroll_offset = next;
                    true
                }
            }
            SettingsMouseAction::ScrollDown => {
                let max = self.settings_state.max_scroll_offset(content_h);
                let next = self.settings_state.scroll_offset.saturating_add(1).min(max);
                if next == self.settings_state.scroll_offset {
                    false
                } else {
                    self.settings_state.scroll_offset = next;
                    true
                }
            }
            SettingsMouseAction::ReviewSave => self.begin_settings_save_review(),
            SettingsMouseAction::ConfirmSave => self.save_settings(),
            SettingsMouseAction::CancelSave => {
                self.settings_state.confirming_save = false;
                true
            }
            SettingsMouseAction::ConfirmDiscard => {
                self.close_settings();
                true
            }
            SettingsMouseAction::CancelDiscard => {
                self.settings_state.confirming_discard = false;
                true
            }
            SettingsMouseAction::EditApply => self.apply_settings_edit(),
            SettingsMouseAction::EditCancel => {
                self.settings_state.editing = false;
                self.settings_state.edit_buffer.clear();
                true
            }
            SettingsMouseAction::EditToggle => {
                if self.settings_state.editing
                    || self.settings_state.confirming_save
                    || self.settings_state.confirming_discard
                {
                    return false;
                }
                self.activate_current_setting()
            }
            SettingsMouseAction::Discard | SettingsMouseAction::Close => {
                self.request_close_settings()
            }
            SettingsMouseAction::HoverField(_)
            | SettingsMouseAction::HoverFooter(_)
            | SettingsMouseAction::HoverClose(_) => unreachable!(),
        }
    }

    fn close_settings(&mut self) {
        self.show_settings = false;
        self.settings_state.clear_hover();
        self.settings_state.editing = false;
        self.settings_state.edit_buffer.clear();
        self.settings_state.confirming_save = false;
        self.settings_state.confirming_discard = false;
        if self.config_only {
            self.should_quit = true;
        }
    }

    fn request_close_settings(&mut self) -> bool {
        if self.settings_state.unsaved {
            self.settings_state.confirming_save = false;
            self.settings_state.confirming_discard = true;
        } else {
            self.close_settings();
        }
        true
    }

    fn begin_settings_save_review(&mut self) -> bool {
        if self.settings_state.editing {
            self.settings_state.flash_message = None;
            self.apply_settings_edit();
            if self.settings_state.flash_message.is_some() {
                return true;
            }
        }
        if self.settings_state.unsaved && self.settings_state.flash_message.is_none() {
            self.settings_state.confirming_discard = false;
            self.settings_state.confirming_save = true;
            true
        } else {
            false
        }
    }

    fn handle_provider_filter_hover(&mut self, action: &ProviderFilterMouseAction) -> Option<bool> {
        match action {
            ProviderFilterMouseAction::HoverRow(row) => {
                let changed = self.provider_filter_state.hovered_row != *row
                    || self.provider_filter_state.hovered_header.is_some()
                    || self.provider_filter_state.hovered_footer.is_some()
                    || self.provider_filter_state.hovered_close;
                self.provider_filter_state.hovered_row = *row;
                self.provider_filter_state.hovered_header = None;
                self.provider_filter_state.hovered_footer = None;
                self.provider_filter_state.hovered_close = false;
                Some(changed)
            }
            ProviderFilterMouseAction::HoverHeader(col) => {
                let changed = self.provider_filter_state.hovered_header != *col
                    || self.provider_filter_state.hovered_row.is_some()
                    || self.provider_filter_state.hovered_footer.is_some()
                    || self.provider_filter_state.hovered_close;
                self.provider_filter_state.hovered_header = *col;
                self.provider_filter_state.hovered_row = None;
                self.provider_filter_state.hovered_footer = None;
                self.provider_filter_state.hovered_close = false;
                Some(changed)
            }
            ProviderFilterMouseAction::HoverFooter(btn) => {
                let changed = self.provider_filter_state.hovered_footer != *btn
                    || self.provider_filter_state.hovered_row.is_some()
                    || self.provider_filter_state.hovered_header.is_some()
                    || self.provider_filter_state.hovered_close;
                self.provider_filter_state.hovered_footer = *btn;
                self.provider_filter_state.hovered_row = None;
                self.provider_filter_state.hovered_header = None;
                self.provider_filter_state.hovered_close = false;
                Some(changed)
            }
            ProviderFilterMouseAction::HoverClose(c) => {
                let changed = self.provider_filter_state.hovered_close != *c
                    || self.provider_filter_state.hovered_row.is_some()
                    || self.provider_filter_state.hovered_header.is_some()
                    || self.provider_filter_state.hovered_footer.is_some();
                self.provider_filter_state.hovered_close = *c;
                self.provider_filter_state.hovered_row = None;
                self.provider_filter_state.hovered_header = None;
                self.provider_filter_state.hovered_footer = None;
                Some(changed)
            }
            _ => None,
        }
    }

    fn handle_provider_filter_mouse(&mut self, mouse: MouseEvent, terminal_area: Rect) -> bool {
        let count = self.cached_provider_options.len();
        let visible_rows = provider_filter::visible_rows_capacity(terminal_area, count);
        let Some(action) = provider_filter::mouse_action(terminal_area, self, mouse) else {
            return false;
        };
        if let Some(changed) = self.handle_provider_filter_hover(&action) {
            return changed;
        }
        match action {
            ProviderFilterMouseAction::SortBy(col) => {
                if self.provider_filter_state.sort_column == col {
                    self.provider_filter_state.sort_desc = !self.provider_filter_state.sort_desc;
                } else {
                    self.provider_filter_state.sort_column = col;
                    self.provider_filter_state.sort_desc = col.default_desc();
                }
                provider_filter::sort_provider_options(
                    &mut self.cached_provider_options,
                    self.provider_filter_state.sort_column,
                    self.provider_filter_state.sort_desc,
                );
                self.provider_filter_state.selected = 0;
                self.provider_filter_state.scroll_offset = 0;
                true
            }
            ProviderFilterMouseAction::ToggleRow(idx) => {
                if idx >= count {
                    return false;
                }
                self.provider_filter_state.selected = idx;
                self.provider_filter_state
                    .ensure_selected_visible(visible_rows);
                let target_id = self.cached_provider_options[idx].id.clone();
                if !self.disabled_providers.remove(&target_id) {
                    self.disabled_providers.insert(target_id);
                }
                self.apply_provider_filter_change();
                true
            }
            ProviderFilterMouseAction::ToggleAllNone => {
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
            ProviderFilterMouseAction::ScrollUp => {
                let next = self.provider_filter_state.scroll_offset.saturating_sub(1);
                if next == self.provider_filter_state.scroll_offset {
                    false
                } else {
                    self.provider_filter_state.scroll_offset = next;
                    true
                }
            }
            ProviderFilterMouseAction::ScrollDown => {
                let max = count.saturating_sub(visible_rows);
                let next = self
                    .provider_filter_state
                    .scroll_offset
                    .saturating_add(1)
                    .min(max);
                if next == self.provider_filter_state.scroll_offset {
                    false
                } else {
                    self.provider_filter_state.scroll_offset = next;
                    true
                }
            }
            ProviderFilterMouseAction::Close => {
                self.show_provider_filter = false;
                self.provider_filter_state.clear_hover();
                true
            }
            ProviderFilterMouseAction::HoverRow(_)
            | ProviderFilterMouseAction::HoverHeader(_)
            | ProviderFilterMouseAction::HoverFooter(_)
            | ProviderFilterMouseAction::HoverClose(_) => unreachable!(),
        }
    }

    fn handle_date_range_hover(&mut self, action: &DateRangeMouseAction) -> Option<bool> {
        match action {
            DateRangeMouseAction::HoverItem(item) => {
                let changed = self.date_range_state.hovered_item != *item
                    || self.date_range_state.hovered_footer.is_some()
                    || self.date_range_state.hovered_close;
                self.date_range_state.hovered_item = *item;
                self.date_range_state.hovered_footer = None;
                self.date_range_state.hovered_close = false;
                Some(changed)
            }
            DateRangeMouseAction::HoverFooter(btn) => {
                let changed = self.date_range_state.hovered_footer != *btn
                    || self.date_range_state.hovered_item.is_some()
                    || self.date_range_state.hovered_close;
                self.date_range_state.hovered_footer = *btn;
                self.date_range_state.hovered_item = None;
                self.date_range_state.hovered_close = false;
                Some(changed)
            }
            DateRangeMouseAction::HoverClose(c) => {
                let changed = self.date_range_state.hovered_close != *c
                    || self.date_range_state.hovered_item.is_some()
                    || self.date_range_state.hovered_footer.is_some();
                self.date_range_state.hovered_close = *c;
                self.date_range_state.hovered_item = None;
                self.date_range_state.hovered_footer = None;
                Some(changed)
            }
            _ => None,
        }
    }

    fn handle_date_range_mouse(&mut self, mouse: MouseEvent, terminal_area: Rect) -> bool {
        let visible_rows = date_range::visible_body_rows(terminal_area);
        let max_scroll = date_range::max_scroll_offset(terminal_area);
        let Some(action) = date_range::mouse_action(terminal_area, self, mouse) else {
            return false;
        };
        if let Some(changed) = self.handle_date_range_hover(&action) {
            return changed;
        }
        match action {
            DateRangeMouseAction::SelectPreset(idx) => {
                if let Some(&preset) = DatePreset::ALL.get(idx) {
                    self.date_range_state.selected = idx;
                    self.date_range_state.editing = false;
                    let today = timestamp::today_in(self.config.timezone);
                    let range = preset.resolve(today);
                    self.show_date_range = false;
                    self.date_range_state.clear_hover();
                    self.apply_custom_range(range);
                    true
                } else {
                    false
                }
            }
            DateRangeMouseAction::FocusInput(idx) => {
                self.date_range_state.selected = idx;
                self.date_range_state.editing = true;
                self.date_range_state.ensure_selected_visible(visible_rows);
                true
            }
            DateRangeMouseAction::ApplyCustom => {
                self.date_range_state.selected = DateRangeState::APPLY_INDEX;
                self.date_range_state.editing = false;
                if let Ok(range) = self.date_range_state.validation() {
                    self.show_date_range = false;
                    self.date_range_state.clear_hover();
                    self.apply_custom_range(range);
                }
                true
            }
            DateRangeMouseAction::ClearRange => {
                self.show_date_range = false;
                self.date_range_state.clear_hover();
                self.clear_custom_range();
                true
            }
            DateRangeMouseAction::SelectScope(scope) => {
                self.show_date_range = false;
                self.date_range_state.clear_hover();
                self.select_scope(scope)
            }
            DateRangeMouseAction::EditNextOrApply => {
                if self.date_range_state.selected == DateRangeState::SINCE_INDEX {
                    self.date_range_state.selected = DateRangeState::UNTIL_INDEX;
                    true
                } else if let Ok(range) = self.date_range_state.validation() {
                    self.show_date_range = false;
                    self.date_range_state.editing = false;
                    self.date_range_state.clear_hover();
                    self.apply_custom_range(range);
                    true
                } else {
                    true
                }
            }
            DateRangeMouseAction::EditDone => {
                self.date_range_state.editing = false;
                true
            }
            DateRangeMouseAction::ScrollUp => {
                let next = self.date_range_state.scroll_offset.saturating_sub(1);
                if next == self.date_range_state.scroll_offset {
                    false
                } else {
                    self.date_range_state.scroll_offset = next;
                    true
                }
            }
            DateRangeMouseAction::ScrollDown => {
                let next = self
                    .date_range_state
                    .scroll_offset
                    .saturating_add(1)
                    .min(max_scroll);
                if next == self.date_range_state.scroll_offset {
                    false
                } else {
                    self.date_range_state.scroll_offset = next;
                    true
                }
            }
            DateRangeMouseAction::Close => {
                self.show_date_range = false;
                self.date_range_state.editing = false;
                self.date_range_state.clear_hover();
                true
            }
            DateRangeMouseAction::HoverItem(_)
            | DateRangeMouseAction::HoverFooter(_)
            | DateRangeMouseAction::HoverClose(_) => unreachable!(),
        }
    }

    fn handle_help_mouse(&mut self, mouse: MouseEvent, terminal_area: Rect) -> bool {
        match help::mouse_action(terminal_area, mouse) {
            Some(HelpMouseAction::HoverClose(hovered)) => {
                if self.help_close_hovered == hovered {
                    false
                } else {
                    self.help_close_hovered = hovered;
                    true
                }
            }
            Some(HelpMouseAction::ScrollUp) => {
                let next = self.help_scroll.saturating_sub(1);
                if next == self.help_scroll {
                    false
                } else {
                    self.help_scroll = next;
                    true
                }
            }
            Some(HelpMouseAction::ScrollDown) => {
                let max = help::max_scroll_offset(terminal_area);
                let next = self.help_scroll.saturating_add(1).min(max);
                if next == self.help_scroll {
                    false
                } else {
                    self.help_scroll = next;
                    true
                }
            }
            Some(HelpMouseAction::Close) => {
                self.show_help = false;
                self.help_close_hovered = false;
                self.help_scroll = 0;
                true
            }
            None => false,
        }
    }

    fn handle_filter_strip_action(&mut self, act: FilterStripAction) -> bool {
        match act {
            FilterStripAction::ClearTextFilter => {
                self.applied_filter.clear();
                self.filter_text.clear();
                self.reset_view_state();
                self.set_notice("Text filter cleared".to_string());
                true
            }
            FilterStripAction::OpenClientFilter => self.open_provider_filter_modal(),
            FilterStripAction::ClearApiFilter => {
                self.api_filter = None;
                self.reset_view_state();
                self.set_notice("API filter cleared".to_string());
                true
            }
            FilterStripAction::OpenDateRange => self.open_date_range_modal(),
            FilterStripAction::ToggleCompare => self.toggle_compare_mode(),
            FilterStripAction::ClearAll => {
                self.clear_drill_state();
                self.applied_filter.clear();
                self.filter_text.clear();
                self.disabled_providers.clear();
                self.api_filter = None;
                self.custom_range = None;
                self.custom_range_records = None;
                self.custom_range_loaded_bounds = None;
                self.show_compare = false;
                self.apply_provider_filter_change();
                self.set_notice("All filters cleared".to_string());
                true
            }
        }
    }

    fn open_provider_filter_modal(&mut self) -> bool {
        self.hovered = None;
        self.show_provider_filter = true;
        self.provider_filter_state.selected = 0;
        self.provider_filter_state.scroll_offset = 0;
        self.provider_filter_state.clear_hover();
        true
    }

    fn handle_header_action(&mut self, act: HeaderAction) -> bool {
        match act {
            HeaderAction::OpenUpdate => self.open_command_bar(Some("update")),
            HeaderAction::OpenSpikes => {
                self.recompute_spike_chart();
                self.spike_pinned_bucket = None;
                self.fullscreen = FullscreenView::SpikeChart;
                true
            }
            HeaderAction::OpenSessions => {
                self.fullscreen = FullscreenView::None;
                self.spike_pinned_bucket = None;
                self.switch_table_tab(TableTab::Sessions)
            }
            HeaderAction::OpenProviderFilter => self.open_provider_filter_modal(),
            HeaderAction::OpenDateRange => self.open_date_range_modal(),
            HeaderAction::Refresh => self.refresh_from_sources(false),
        }
    }

    fn open_fullscreen_view(&mut self, view: FullscreenView) {
        self.spike_pinned_bucket = None;
        self.profile_provider_scroll = 0;
        match view {
            FullscreenView::Heatmap => self.recompute_heatmap(),
            FullscreenView::SpikeChart => self.recompute_spike_chart(),
            FullscreenView::ActivityProfile => self.recompute_activity_profile(),
            FullscreenView::None => {}
        }
        self.fullscreen = view;
    }

    fn cycle_scope_forward(&mut self) -> bool {
        let next = match self.scope {
            Scope::Today => Scope::Week,
            Scope::Week => Scope::Month,
            Scope::Month => Scope::AllTime,
            Scope::AllTime => Scope::Today,
        };
        self.select_scope(next)
    }

    fn clear_top_filter_or_drill(&mut self) -> bool {
        if self.fullscreen != FullscreenView::None {
            self.fullscreen = FullscreenView::None;
            self.spike_pinned_bucket = None;
            true
        } else if !self.applied_filter.is_empty() {
            self.applied_filter.clear();
            self.reset_view_state();
            true
        } else if self.api_filter.is_some() {
            self.api_filter = None;
            self.reset_view_state();
            true
        } else {
            self.pop_drill()
        }
    }

    fn cycle_group_by_mode(&mut self) -> bool {
        self.group_by = self.group_by.next();
        if self.cache_enabled && !self.sample_mode {
            self.try_refresh_all_time_base("History refresh failed");
        }
        self.prev_models.clear();
        self.highlight_map.clear();
        self.recompute_detail();
        true
    }

    fn handle_status_bar_action(&mut self, act: StatusBarAction, terminal_area: Rect) -> bool {
        match act {
            StatusBarAction::DismissNotice => {
                self.last_notice = None;
                true
            }
            StatusBarAction::DismissWarning => {
                self.last_warning = None;
                true
            }
            StatusBarAction::ClearTextFilter => {
                self.applied_filter.clear();
                self.filter_text.clear();
                self.reset_view_state();
                self.set_notice("Text filter cleared".to_string());
                true
            }
            StatusBarAction::ClearApiFilter => {
                self.api_filter = None;
                self.reset_view_state();
                self.set_notice("API filter cleared".to_string());
                true
            }
            StatusBarAction::ToggleCompare => self.toggle_compare_mode(),
            StatusBarAction::OpenDateRange => self.open_date_range_modal(),
            StatusBarAction::BackOrClear => self.clear_top_filter_or_drill(),
            StatusBarAction::CycleScope => self.cycle_scope_forward(),
            StatusBarAction::DrillSelected => self.drill_selected(),
            StatusBarAction::ToggleHistory => self.switch_table_tab(if self.show_history {
                TableTab::Models
            } else {
                TableTab::History
            }),
            StatusBarAction::ToggleSessions => self.switch_table_tab(if self.show_sessions {
                TableTab::Models
            } else {
                TableTab::Sessions
            }),
            StatusBarAction::CycleSortOrder => self.cycle_sort_order(),
            StatusBarAction::StartFilter => {
                self.filter_active = true;
                self.filter_backup = self.applied_filter.clone();
                self.filter_text = self.applied_filter.clone();
                true
            }
            StatusBarAction::StartCommand => self.open_command_bar(None),
            StatusBarAction::OpenProviderFilter => self.open_provider_filter_modal(),
            StatusBarAction::ToggleProfile => {
                if self.fullscreen == FullscreenView::ActivityProfile {
                    self.fullscreen = FullscreenView::None;
                    true
                } else {
                    self.toggle_inline_or_fullscreen_profile(terminal_area)
                }
            }
            StatusBarAction::OpenSettings => self.open_settings_at(None),
            StatusBarAction::ExportView => self.export_current_view(),
            StatusBarAction::ToggleBento => {
                self.bento_enabled = !self.bento_enabled;
                let _ = self.persist_bento_prefs();
                true
            }
            StatusBarAction::CycleGroupBy => self.cycle_group_by_mode(),
            StatusBarAction::CycleTheme => self.cycle_theme(),
            StatusBarAction::OpenFullscreen(view) => {
                if self.fullscreen == view {
                    self.fullscreen = FullscreenView::None;
                    self.spike_pinned_bucket = None;
                } else {
                    self.open_fullscreen_view(view);
                }
                true
            }
            StatusBarAction::FilterHeatmapDay => {
                if let Some(date) = self.heatmap_selected_date {
                    self.fullscreen = FullscreenView::None;
                    self.select_bento_date(date)
                } else {
                    false
                }
            }
            StatusBarAction::ToggleCards => {
                self.card_visibility.toggle(self.scope);
                true
            }
            StatusBarAction::MoveSelectionDown => self.move_selection_down(),
            StatusBarAction::OpenHelp => self.open_help(),
            StatusBarAction::Quit => {
                self.should_quit = true;
                false
            }
        }
    }

    fn handle_fullscreen_mouse_action(&mut self, fs_act: FullscreenMouseAction) -> bool {
        use super::widgets::FullscreenControl;
        match fs_act {
            FullscreenMouseAction::Heatmap(HeatmapClick::Control(ctrl))
            | FullscreenMouseAction::Spike(SpikeClick::Control(ctrl))
            | FullscreenMouseAction::Profile(ActivityProfileClick::Control(ctrl)) => match ctrl {
                FullscreenControl::Close => {
                    self.fullscreen = FullscreenView::None;
                    self.spike_pinned_bucket = None;
                    true
                }
                FullscreenControl::Switch(view) => {
                    if self.fullscreen == view {
                        false
                    } else {
                        self.open_fullscreen_view(view);
                        true
                    }
                }
            },
            FullscreenMouseAction::Heatmap(HeatmapClick::SelectDate(date)) => {
                if self.heatmap_selected_date == Some(date) {
                    self.fullscreen = FullscreenView::None;
                    self.select_bento_date(date)
                } else {
                    self.heatmap_selected_date = Some(date);
                    true
                }
            }
            FullscreenMouseAction::HeatmapScroll { up } => {
                self.move_heatmap_cursor(if up { -7 } else { 7 }, self.terminal_area)
            }
            FullscreenMouseAction::Spike(SpikeClick::SetMode(mode)) => {
                if self.spike_view_mode == mode {
                    false
                } else {
                    self.spike_view_mode = mode;
                    self.spike_pinned_bucket = None;
                    true
                }
            }
            FullscreenMouseAction::Spike(SpikeClick::PinBucket(slot)) => {
                self.spike_pinned_bucket = if self.spike_pinned_bucket == Some(slot) {
                    None
                } else {
                    Some(slot)
                };
                true
            }
            FullscreenMouseAction::SpikeCycleMode { next } => {
                self.spike_view_mode = match (self.spike_view_mode, next) {
                    (SpikeViewMode::Spikes5m, true) | (SpikeViewMode::Daily14d, false) => {
                        SpikeViewMode::HourlyToday
                    }
                    (SpikeViewMode::HourlyToday, true) | (SpikeViewMode::Spikes5m, false) => {
                        SpikeViewMode::Daily14d
                    }
                    (SpikeViewMode::Daily14d, true) | (SpikeViewMode::HourlyToday, false) => {
                        SpikeViewMode::Spikes5m
                    }
                };
                self.spike_pinned_bucket = None;
                true
            }
            FullscreenMouseAction::Heatmap(HeatmapClick::FilterDashboard(date))
            | FullscreenMouseAction::Spike(SpikeClick::SelectDate(date)) => {
                self.fullscreen = FullscreenView::None;
                self.spike_pinned_bucket = None;
                self.select_bento_date(date)
            }
            FullscreenMouseAction::Profile(ActivityProfileClick::ToggleProvider(name)) => {
                self.apply_api_filter(&name)
            }
            FullscreenMouseAction::Profile(ActivityProfileClick::OpenSessions) => {
                self.fullscreen = FullscreenView::None;
                self.switch_table_tab(TableTab::Sessions)
            }
            FullscreenMouseAction::ProfileScroll { up } => self.scroll_fullscreen_profile(up),
        }
    }

    fn scroll_fullscreen_profile(&mut self, up: bool) -> bool {
        let Some(ref profile) = self.activity_profile else {
            return false;
        };
        let content = dashboard::fullscreen_content_area(self.terminal_area);
        let Some(prov_inner) = activity_profile::provider_list_inner(content) else {
            return false;
        };
        let max_scroll = profile
            .providers
            .len()
            .saturating_sub(usize::from(prov_inner.height));
        let next = if up {
            self.profile_provider_scroll.saturating_sub(1)
        } else {
            self.profile_provider_scroll
                .saturating_add(1)
                .min(max_scroll)
        };
        if next == self.profile_provider_scroll {
            false
        } else {
            self.profile_provider_scroll = next;
            true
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

        // Provider filter modal
        if self.show_provider_filter {
            return self.handle_provider_filter_key(key);
        }

        // Custom date range picker modal
        if self.show_date_range {
            return self.handle_date_range_key(key);
        }

        // Help overlay handles scroll navigation and close keys
        if self.show_help {
            return self.handle_help_key(key);
        }

        // Bento Layout Editor modal
        if self.show_layout_editor {
            return self.handle_layout_editor_key(key);
        }

        // Filter input mode (raw characters, no hotkey normalization)
        if self.filter_active {
            return self.handle_filter_key(key);
        }

        // Command bar input mode (raw characters, no hotkey normalization)
        if self.command_active {
            return self.handle_command_key(key);
        }

        let changed = self.handle_main_key_in(key, terminal_area);
        if changed {
            self.hovered = None;
        }
        changed
    }

    #[allow(clippy::too_many_lines)]
    fn handle_main_key_in(&mut self, key: KeyEvent, terminal_area: Rect) -> bool {
        let normalized_code = match key.code {
            KeyCode::Char(c) => KeyCode::Char(normalize_hotkey(c)),
            other => other,
        };

        if self.fullscreen != FullscreenView::None {
            return match normalized_code {
                KeyCode::Esc => {
                    self.fullscreen = FullscreenView::None;
                    self.spike_pinned_bucket = None;
                    true
                }
                KeyCode::Char(':') => self.open_command_bar(None),
                KeyCode::Char('q') => {
                    self.should_quit = true;
                    false
                }
                KeyCode::Char('?') => self.open_help(),
                KeyCode::Char('P') => self.cycle_theme(),
                KeyCode::Char('c') => {
                    if self.fullscreen == FullscreenView::Heatmap {
                        self.fullscreen = FullscreenView::None;
                    } else {
                        self.open_fullscreen_view(FullscreenView::Heatmap);
                    }
                    true
                }
                KeyCode::Char('v') => {
                    if self.fullscreen == FullscreenView::SpikeChart {
                        self.fullscreen = FullscreenView::None;
                        self.spike_pinned_bucket = None;
                    } else {
                        self.open_fullscreen_view(FullscreenView::SpikeChart);
                    }
                    true
                }
                KeyCode::Char('i' | 'I') => {
                    if self.fullscreen == FullscreenView::ActivityProfile {
                        self.fullscreen = FullscreenView::None;
                    } else {
                        self.open_fullscreen_view(FullscreenView::ActivityProfile);
                    }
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
                    self.filter_text.clear();
                    self.reset_view_state();
                    true
                } else if self.api_filter.is_some() {
                    self.api_filter = None;
                    self.reset_view_state();
                    true
                } else if self.pop_drill() {
                    true
                } else if self.custom_range.is_some() {
                    self.clear_custom_range();
                    true
                } else if !self.disabled_providers.is_empty() {
                    self.disabled_providers.clear();
                    self.apply_provider_filter_change();
                    true
                } else if self.selected_row.take().is_some() {
                    true
                } else if self.inline_profile_mode == InlineProfileMode::Shown {
                    self.inline_profile_mode = InlineProfileMode::Auto;
                    if dashboard::can_fit_inline_profile(terminal_area, self) {
                        self.inline_profile_mode = InlineProfileMode::Hidden;
                    } else {
                        self.activity_profile = None;
                    }
                    let _ = self.persist_bento_prefs();
                    true
                } else {
                    self.set_notice("Press q to quit".to_string());
                    true
                }
            }
            KeyCode::Enter => self.drill_selected(),
            KeyCode::Char('?') => self.open_help(),
            KeyCode::Char('S') => self.open_settings_at(None),
            KeyCode::Char('P') => self.cycle_theme(),
            KeyCode::Char('x') => self.export_current_view(),
            KeyCode::Char('p') => self.open_provider_filter_modal(),
            KeyCode::Char('D') => self.toggle_compare_mode(),
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.page_selection_down((self.table_body_rows / 2).max(1))
            }
            KeyCode::Char('d') => self.open_date_range_modal(),
            KeyCode::Char('/') => {
                self.filter_active = true;
                self.filter_backup = self.applied_filter.clone();
                self.filter_text = self.applied_filter.clone();
                true
            }
            KeyCode::Char(':') => self.open_command_bar(None),
            KeyCode::Char('t') => self.select_scope(Scope::Today),
            KeyCode::Char('w') => self.select_scope(Scope::Week),
            KeyCode::Char('m') => self.select_scope(Scope::Month),
            KeyCode::Char('a') => self.select_scope(Scope::AllTime),
            KeyCode::Char('s') => self.cycle_sort_order(),
            KeyCode::Char('g') => self.cycle_group_by_mode(),
            KeyCode::Char(' ') if self.show_history => self.toggle_selected_history_collapse(),
            KeyCode::Char('H') if self.show_history => self.toggle_all_history_periods_collapsed(),
            KeyCode::Char('h') => self.switch_table_tab(if self.show_history {
                TableTab::Models
            } else {
                TableTab::History
            }),
            KeyCode::Char('e') => self.switch_table_tab(if self.show_sessions {
                TableTab::Models
            } else {
                TableTab::Sessions
            }),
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
            KeyCode::Char('i') => self.toggle_inline_or_fullscreen_profile(terminal_area),
            KeyCode::Char('I') => {
                self.recompute_activity_profile();
                self.fullscreen = FullscreenView::ActivityProfile;
                true
            }
            KeyCode::Char('1') => self.cycle_breakdown_mode(),
            KeyCode::Char('2') => self.cycle_velocity_mode(),
            KeyCode::Char('3') => self.cycle_bottom_right_mode(),
            KeyCode::Char('L') => self.open_layout_editor(),
            KeyCode::Tab => self.cycle_focused_pane(terminal_area, true),
            KeyCode::BackTab => self.cycle_focused_pane(terminal_area, false),
            KeyCode::Char('z') => {
                self.bento_enabled = !self.bento_enabled;
                if self.persist_bento_prefs() {
                    self.set_notice(if self.bento_enabled {
                        "Multi-tile dashboard enabled".to_string()
                    } else {
                        "Zen mode (single pane)".to_string()
                    });
                }
                true
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if self.scroll_focused_bento_pane(terminal_area, false) {
                    true
                } else {
                    self.move_selection_down()
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if self.scroll_focused_bento_pane(terminal_area, true) {
                    true
                } else {
                    self.move_selection_up()
                }
            }
            KeyCode::PageDown => self.page_selection_down(self.table_body_rows.max(1)),
            KeyCode::PageUp => self.page_selection_up(self.table_body_rows.max(1)),
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.page_selection_up((self.table_body_rows / 2).max(1))
            }
            KeyCode::Home => self.move_selection_first(),
            KeyCode::End | KeyCode::Char('G') => self.move_selection_last(),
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
        self.clear_drill_state();
        self.scope = scope;
        self.custom_range = None;
        self.custom_range_records = None;
        self.custom_range_loaded_bounds = None;
        self.reset_view_state();
        true
    }

    fn toggle_compare_mode(&mut self) -> bool {
        self.show_compare = !self.show_compare;
        if !self.show_compare && self.sort_column == SortColumn::Delta {
            self.fallback_sort_from_hidden();
        }
        self.recompute_detail();
        true
    }

    fn fallback_sort_from_hidden(&mut self) {
        if self.no_cost {
            self.sort_column = SortColumn::Total;
            self.sort_order = SortOrder::TokensDesc;
        } else {
            self.sort_column = SortColumn::Cost;
            self.sort_order = SortOrder::CostDesc;
        }
        self.sort_descending = true;
    }

    fn cycle_sort_order(&mut self) -> bool {
        self.sort_order = self.sort_order.next();
        if self.no_cost && self.sort_order == SortOrder::CostDesc {
            self.sort_order = self.sort_order.next();
        }
        let (col, desc) = match self.sort_order {
            SortOrder::CostDesc => (SortColumn::Cost, true),
            SortOrder::TokensDesc => (SortColumn::Total, true),
            SortOrder::NameAsc => (SortColumn::Name, false),
            SortOrder::RequestsDesc => (SortColumn::Requests, true),
        };
        self.sort_column = col;
        self.sort_descending = desc;
        self.reset_view_state();
        true
    }

    fn sort_by_column(&mut self, col: SortColumn) -> bool {
        if self.sort_column == col {
            self.sort_descending = !self.sort_descending;
        } else {
            self.sort_column = col;
            self.sort_descending = col.default_descending();
        }
        self.sort_order = match col {
            SortColumn::Cost => SortOrder::CostDesc,
            SortColumn::Total => SortOrder::TokensDesc,
            SortColumn::Name => SortOrder::NameAsc,
            SortColumn::Requests => SortOrder::RequestsDesc,
            _ => self.sort_order,
        };
        self.reset_view_state();
        true
    }

    fn apply_api_filter(&mut self, api_name: &str) -> bool {
        let clearing = self
            .api_filter
            .as_deref()
            .is_some_and(|a| a.eq_ignore_ascii_case(api_name));
        if clearing {
            self.api_filter = None;
            self.set_notice("API filter cleared".to_string());
        } else {
            self.api_filter = Some(api_name.to_string());
            self.set_notice(format!(
                "API filter: {api_name} (click again or Esc to clear)"
            ));
        }
        self.selected_row = None;
        self.scroll_offset = 0;
        self.recompute_detail();
        true
    }

    #[must_use]
    fn active_budget_field(&self) -> SettingField {
        match super::widgets::budget_bar::active_budget_scope(self).unwrap_or(self.scope) {
            Scope::Today => SettingField::BudgetDaily,
            Scope::Week => SettingField::BudgetWeekly,
            Scope::Month | Scope::AllTime => SettingField::BudgetMonthly,
        }
    }

    fn open_settings_at(&mut self, target: Option<SettingField>) -> bool {
        self.hovered = None;
        self.show_settings = true;
        self.settings_state = SettingsState::new(&self.config);
        if let Some(field) = target {
            let content_h = Self::settings_content_height(self.terminal_area, &self.settings_state);
            self.settings_state.select_field(field, content_h);
        }
        true
    }

    fn open_date_range_modal(&mut self) -> bool {
        self.hovered = None;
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

    fn persist_bento_prefs(&mut self) -> bool {
        self.config.bento = crate::config::BentoConfig {
            enabled: self.bento_enabled,
            inline_profile: self.inline_profile_mode,
            breakdown: self.breakdown_mode,
            velocity: self.velocity_mode,
            bottom_right: self.bottom_right_mode,
            layout: self.config.bento.layout.clone(),
        };
        if self.persist_config {
            if let Err(err) = Config::save_bento(&self.config.bento) {
                self.set_warning(format!("Saved layout failed: {err}"));
                return false;
            }
        }
        true
    }

    fn cycle_breakdown_mode(&mut self) -> bool {
        self.breakdown_mode = match self.breakdown_mode {
            BreakdownMode::Clients => BreakdownMode::ApiProviders,
            BreakdownMode::ApiProviders | BreakdownMode::Quota => BreakdownMode::Clients,
        };
        if self.persist_bento_prefs() {
            self.set_notice(match self.breakdown_mode {
                BreakdownMode::Clients => "Tile [1]: Clients breakdown".to_string(),
                BreakdownMode::ApiProviders => "Tile [1]: APIs breakdown".to_string(),
                BreakdownMode::Quota => "Tile [1]: Subscription quota".to_string(),
            });
        }
        true
    }

    fn cycle_velocity_mode(&mut self) -> bool {
        self.velocity_mode = match self.velocity_mode {
            VelocityMode::Today => VelocityMode::Daily14d,
            VelocityMode::Daily14d => VelocityMode::Today,
        };
        if self.persist_bento_prefs() {
            self.set_notice(match self.velocity_mode {
                VelocityMode::Today => "Tile [2]: Today hourly".to_string(),
                VelocityMode::Daily14d => "Tile [2]: 14d Trend".to_string(),
            });
        }
        true
    }

    fn cycle_bottom_right_mode(&mut self) -> bool {
        self.bottom_right_mode = match self.bottom_right_mode {
            BottomRightMode::Sessions => BottomRightMode::Heatmap,
            BottomRightMode::Heatmap => BottomRightMode::Rhythm24x7,
            BottomRightMode::Rhythm24x7 => BottomRightMode::Sessions,
        };
        if self.persist_bento_prefs() {
            self.set_notice(match self.bottom_right_mode {
                BottomRightMode::Sessions => "Tile [3]: Top sessions".to_string(),
                BottomRightMode::Heatmap => "Tile [3]: Mini heatmap".to_string(),
                BottomRightMode::Rhythm24x7 => "Tile [3]: 24×7 rhythm".to_string(),
            });
        }
        true
    }

    fn select_bento_date(&mut self, date: NaiveDate) -> bool {
        let already_selected = self
            .custom_range
            .as_ref()
            .is_some_and(|r| !r.all_time && r.since == date && r.until == date);
        if already_selected {
            self.clear_custom_range();
            self.set_notice("Cleared day filter".to_string());
        } else {
            self.apply_custom_range(CustomDateRange {
                since: date,
                until: date,
                label: date.format("%Y-%m-%d").to_string(),
                all_time: false,
                preset: None,
            });
            self.set_notice(format!(
                "Scoped to {} (click again to clear)",
                date.format("%Y-%m-%d")
            ));
        }
        true
    }

    fn toggle_inline_or_fullscreen_profile(&mut self, terminal_area: Rect) -> bool {
        if dashboard::can_fit_inline_profile(terminal_area, self) {
            let currently_visible = dashboard::dashboard_layout_for_app(terminal_area, self)
                .bento_profile
                .is_some();
            if currently_visible {
                self.inline_profile_mode = InlineProfileMode::Hidden;
                if self.persist_bento_prefs() {
                    self.set_notice(
                        "Inline profile hidden (i to show · I for fullscreen)".to_string(),
                    );
                }
            } else {
                self.inline_profile_mode = InlineProfileMode::Shown;
                let saved = self.persist_bento_prefs();
                if self.activity_profile.is_none() {
                    self.recompute_activity_profile();
                }
                if saved {
                    self.set_notice(
                        "Inline 24×7 profile shown (i to hide · I for fullscreen)".to_string(),
                    );
                }
            }
            true
        } else {
            self.recompute_activity_profile();
            self.fullscreen = FullscreenView::ActivityProfile;
            true
        }
    }

    fn switch_table_tab(&mut self, tab: TableTab) -> bool {
        let already_active = match tab {
            TableTab::Models => !self.show_history && !self.show_sessions,
            TableTab::History => self.show_history,
            TableTab::Sessions => self.show_sessions,
            TableTab::Profile => return false,
        };
        if already_active && self.drill_stack.is_empty() {
            return false;
        }
        self.clear_drill_state();
        self.show_history = tab == TableTab::History;
        self.show_sessions = tab == TableTab::Sessions;
        if !self.show_sessions && self.sort_column == SortColumn::Date {
            self.fallback_sort_from_hidden();
        }
        self.selected_row = None;
        self.scroll_offset = 0;
        self.recompute_detail();
        true
    }

    fn toggle_client_solo(&mut self, provider_id: &str) -> bool {
        let mut all_ids: Vec<String> = self
            .cached_provider_options
            .iter()
            .map(|p| p.id.clone())
            .collect();
        for item in &self.bento.clients {
            if !all_ids.iter().any(|id| id == &item.filter_query) {
                all_ids.push(item.filter_query.clone());
            }
        }
        let others: BTreeSet<String> = all_ids.into_iter().filter(|id| id != provider_id).collect();
        if others.is_empty() {
            return false;
        }
        let label = display::display_client(provider_id);
        if self.disabled_providers == others {
            self.disabled_providers.clear();
            self.last_notice = Some(("Showing all clients".to_string(), Instant::now()));
        } else {
            self.disabled_providers = others;
            self.last_notice = Some((
                format!("Client filter: {label} (click again to clear)"),
                Instant::now(),
            ));
        }
        self.apply_provider_filter_change();
        true
    }

    fn clear_breakdown_filter(&mut self) -> bool {
        match self.breakdown_mode {
            BreakdownMode::Clients => {
                if self.disabled_providers.is_empty() {
                    false
                } else {
                    self.disabled_providers.clear();
                    self.set_notice("Showing all clients".to_string());
                    self.apply_provider_filter_change();
                    true
                }
            }
            BreakdownMode::Quota => false,
            BreakdownMode::ApiProviders => {
                if self.api_filter.take().is_some() {
                    self.selected_row = None;
                    self.scroll_offset = 0;
                    self.recompute_detail();
                    self.set_notice("API filter cleared".to_string());
                    true
                } else {
                    false
                }
            }
        }
    }

    fn handle_bento_click(&mut self, click: BentoClick) -> bool {
        match click {
            BentoClick::SetBreakdownMode(mode) => {
                if self.breakdown_mode == mode {
                    false
                } else {
                    self.breakdown_mode = mode;
                    self.breakdown_scroll = 0;
                    let _ = self.persist_bento_prefs();
                    true
                }
            }
            BentoClick::ToggleClientSolo(provider_id) => self.toggle_client_solo(&provider_id),
            BentoClick::ToggleApiFilter(api_name) => self.apply_api_filter(&api_name),
            BentoClick::ClearBreakdownFilter => self.clear_breakdown_filter(),
            BentoClick::OpenQuotaLogin(provider) => {
                let prefill = match provider {
                    Some(p) => format!("login {p}"),
                    None => "login".to_string(),
                };
                self.open_command_bar(Some(&prefill))
            }
            BentoClick::RefreshQuota => {
                self.request_quota_refresh_now();
                true
            }
            BentoClick::SortTable(col) => self.sort_by_column(col),
            BentoClick::OpenBudgetSettings => {
                let target = self.active_budget_field();
                self.open_settings_at(Some(target))
            }
            BentoClick::SetVelocityMode(mode) => {
                if self.velocity_mode == mode {
                    false
                } else {
                    self.velocity_mode = mode;
                    let _ = self.persist_bento_prefs();
                    true
                }
            }
            BentoClick::SetBottomRightMode(mode) => {
                if self.bottom_right_mode == mode {
                    false
                } else {
                    self.bottom_right_mode = mode;
                    let _ = self.persist_bento_prefs();
                    true
                }
            }
            BentoClick::OpenFullscreen(view) => {
                self.open_fullscreen_view(view);
                true
            }
            BentoClick::OpenSpikeChart {
                mode,
                pinned_bucket,
            } => {
                self.recompute_spike_chart();
                self.spike_view_mode = mode;
                self.spike_pinned_bucket = pinned_bucket;
                self.fullscreen = FullscreenView::SpikeChart;
                true
            }
            BentoClick::CloseInlineProfile => {
                self.inline_profile_mode = InlineProfileMode::Hidden;
                if self.persist_bento_prefs() {
                    self.set_notice(
                        "Inline profile hidden (i to show · I for fullscreen)".to_string(),
                    );
                }
                true
            }
            BentoClick::ShowSessionsView => self.switch_table_tab(TableTab::Sessions),
            BentoClick::OpenSession(idx) => {
                let target_id = self
                    .bento
                    .top_sessions
                    .get(idx)
                    .map(|s| s.session_id.clone());
                self.switch_table_tab(TableTab::Sessions);
                if let Some(id) = target_id {
                    if let Some(pos) = self.detail_sessions.iter().position(|s| s.session_id == id)
                    {
                        self.selected_row = Some(pos);
                        self.ensure_selected_visible();
                    }
                }
                true
            }
            BentoClick::SelectDate(date) => self.select_bento_date(date),
            BentoClick::ClearSelection => self.selected_row.take().is_some(),
            BentoClick::DrillSelected => self.drill_selected(),
        }
    }

    fn cycle_theme(&mut self) -> bool {
        let next = self.config.theme.cycle();
        self.apply_theme_preset(next)
    }

    fn apply_theme_preset(&mut self, next: crate::config::TuiTheme) -> bool {
        self.config.theme = next;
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

    pub(crate) fn export_view_to_dir(&self, dir: &Path) -> std::io::Result<PathBuf> {
        use std::fs::OpenOptions;
        use std::io::Write;

        let stamp = match self.config.timezone {
            TimezoneMode::Utc => Utc::now().format("%Y%m%d-%H%M%S").to_string(),
            TimezoneMode::Local => Local::now().format("%Y%m%d-%H%M%S").to_string(),
            TimezoneMode::Iana(iana) => Utc::now()
                .with_timezone(&iana)
                .format("%Y%m%d-%H%M%S")
                .to_string(),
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

    #[must_use]
    pub(crate) fn estimate_model_cache_savings(
        &self,
        raw_model: &str,
        cache_read_tokens: u64,
    ) -> Option<f64> {
        if self.no_cost {
            return None;
        }
        self.pricing
            .as_ref()
            .and_then(|p| p.estimate_model_cache_savings(raw_model, cache_read_tokens))
    }

    #[must_use]
    pub(crate) fn can_drill_selected(&self) -> bool {
        self.drill_target
            .as_ref()
            .is_none_or(|t| t.session_id.is_none())
    }

    fn click_row(&mut self, row: usize) -> bool {
        if row >= self.selectable_row_count() {
            return false;
        }
        if self.selected_row == Some(row) && self.can_drill_selected() {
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
                        session_id: None,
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
                        session_id: None,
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
                Some((
                    DrillTarget {
                        model,
                        client,
                        session_id: None,
                    },
                    label,
                ))
            }
        }
    }

    fn drill_selected(&mut self) -> bool {
        let Some(idx) = self.selected_row else {
            return false;
        };

        if !self.can_drill_selected() {
            return false;
        }

        if self.show_sessions {
            let Some(sess) = self.detail_sessions.get(idx).cloned() else {
                return false;
            };
            let sess_label = super::widgets::usage_table::format_session_label(
                &sess.session_id,
                &display::display_model(sess.effective_raw_dominant_model()),
            );
            self.push_drill_snapshot();
            self.show_sessions = false;
            self.show_history = false;
            if self.sort_column == SortColumn::Date {
                self.fallback_sort_from_hidden();
            }
            self.drill_target = Some(DrillTarget {
                model: None,
                client: None,
                session_id: Some(sess.session_id),
            });
            self.drill_breadcrumb = Some(match &self.drill_breadcrumb {
                Some(parent) => format!("{parent} › {sess_label}"),
                None => format!("{} · Sessions › {sess_label}", self.detail_scope_label()),
            });
            self.selected_row = None;
            self.scroll_offset = 0;
            self.recompute_detail();
            return true;
        }

        if self.show_history {
            return self.drill_history_row(idx);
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
            None => format!("{} › {target_label} · Sessions", self.detail_scope_label()),
        });
        self.selected_row = None;
        self.scroll_offset = 0;
        self.recompute_detail();
        true
    }

    fn drill_history_row(&mut self, idx: usize) -> bool {
        let row = match self.history_row_at(idx) {
            Some(HistoryRow::Period(summary)) => (summary.clone(), None),
            Some(HistoryRow::Model(summary, mu)) => (summary.clone(), Some(mu.clone())),
            None => return false,
        };
        let (summary, maybe_model) = row;
        let is_weekly = self.history_uses_weekly();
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
                self.detail_scope_label(),
                summary.label
            ));
        } else {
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
                self.detail_scope_label(),
                summary.label
            ));
        }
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
        if !self.show_sessions && self.sort_column == SortColumn::Date {
            self.fallback_sort_from_hidden();
        }
        self.selected_row = snapshot.selected_row;
        self.scroll_offset = snapshot.scroll_offset;
        self.drill_period = snapshot.drill_period;
        self.drill_target = snapshot.drill_target;
        self.drill_breadcrumb = snapshot.drill_breadcrumb;
        self.recompute_detail();
        true
    }

    fn pop_drill_to(&mut self, depth: usize) -> bool {
        if depth >= self.drill_stack.len() {
            return false;
        }
        while self.drill_stack.len() > depth + 1 {
            self.drill_stack.pop();
        }
        self.pop_drill()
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
    pub(crate) fn visible_models_len(&self, summary: &PeriodSummary) -> usize {
        if self.collapsed_history_periods.contains(&summary.date) {
            0
        } else {
            summary.models.len()
        }
    }

    #[must_use]
    pub(crate) fn history_row_at(&self, row_idx: usize) -> Option<HistoryRow<'_>> {
        let mut cursor = 0usize;
        for summary in &self.history_summaries {
            if row_idx == cursor {
                return Some(HistoryRow::Period(summary));
            }
            cursor = cursor.saturating_add(1);
            let sub_len = self.visible_models_len(summary);
            if row_idx < cursor.saturating_add(sub_len) {
                return Some(HistoryRow::Model(
                    summary,
                    &summary.models[row_idx - cursor],
                ));
            }
            cursor = cursor.saturating_add(sub_len);
        }
        None
    }

    #[must_use]
    fn history_period_row_index(&self, date: NaiveDate) -> Option<usize> {
        let mut cursor = 0usize;
        for summary in &self.history_summaries {
            if summary.date == date {
                return Some(cursor);
            }
            cursor = cursor
                .saturating_add(1)
                .saturating_add(self.visible_models_len(summary));
        }
        None
    }

    fn toggle_history_period_collapse(&mut self, date: NaiveDate) -> bool {
        if !self.show_history || self.history_summaries.is_empty() {
            return false;
        }
        if !self.collapsed_history_periods.remove(&date) {
            self.collapsed_history_periods.insert(date);
        }
        self.selected_row = self.history_period_row_index(date);
        self.cached_column_widths = ColumnWidths::from_app(self);
        self.validate_selection();
        true
    }

    fn toggle_selected_history_collapse(&mut self) -> bool {
        let Some(idx) = self.selected_row else {
            return false;
        };
        let Some(date) = self.history_row_at(idx).map(|row| match row {
            HistoryRow::Period(s) | HistoryRow::Model(s, _) => s.date,
        }) else {
            return false;
        };
        self.toggle_history_period_collapse(date)
    }

    fn toggle_all_history_periods_collapsed(&mut self) -> bool {
        if !self.show_history || self.history_summaries.is_empty() {
            return false;
        }
        let all_collapsed = self
            .history_summaries
            .iter()
            .all(|s| self.collapsed_history_periods.contains(&s.date));
        if all_collapsed {
            self.collapsed_history_periods.clear();
        } else {
            for s in &self.history_summaries {
                self.collapsed_history_periods.insert(s.date);
            }
        }
        self.cached_column_widths = ColumnWidths::from_app(self);
        self.validate_selection();
        true
    }

    #[must_use]
    pub(crate) fn selectable_row_count(&self) -> usize {
        if self.show_sessions {
            self.detail_sessions.len()
        } else if self.show_history {
            self.history_summaries
                .iter()
                .map(|summary| 1usize.saturating_add(self.visible_models_len(summary)))
                .sum()
        } else {
            self.detail_models.len()
        }
    }

    #[must_use]
    fn max_scroll_offset(&self) -> u16 {
        let selectable = self.selectable_row_count();
        let body_rows = usize::from(self.table_body_rows.max(1));
        u16::try_from(selectable.saturating_sub(body_rows)).unwrap_or(u16::MAX)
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

    fn page_selection_down(&mut self, step: u16) -> bool {
        let count = self.selectable_row_count();
        if count == 0 {
            return false;
        }
        let step_usize = usize::from(step.max(1));
        let next = match self.selected_row {
            None => step_usize.saturating_sub(1).min(count - 1),
            Some(idx) if idx + 1 < count => idx.saturating_add(step_usize).min(count - 1),
            Some(_) => return false,
        };
        self.selected_row = Some(next);
        self.ensure_selected_visible();
        true
    }

    fn page_selection_up(&mut self, step: u16) -> bool {
        let count = self.selectable_row_count();
        if count == 0 {
            return false;
        }
        let step_usize = usize::from(step.max(1));
        let next = match self.selected_row {
            None => {
                if self.scroll_offset > 0 {
                    return self.scroll_up(step);
                }
                return false;
            }
            Some(0) => return false,
            Some(idx) => idx.saturating_sub(step_usize),
        };
        self.selected_row = Some(next);
        self.ensure_selected_visible();
        true
    }

    fn move_selection_first(&mut self) -> bool {
        if self.selectable_row_count() == 0 {
            return false;
        }
        if self.selected_row == Some(0) && self.scroll_offset == 0 {
            return false;
        }
        self.selected_row = Some(0);
        self.scroll_offset = 0;
        true
    }

    fn move_selection_last(&mut self) -> bool {
        let count = self.selectable_row_count();
        if count == 0 {
            return false;
        }
        let last = count - 1;
        if self.selected_row == Some(last) {
            return false;
        }
        self.selected_row = Some(last);
        self.ensure_selected_visible();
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

    /// Compute live 60-minute burn rate, today's active pace, active session count,
    /// and live prompt-cache cliff countdown without cloning `cached_records`.
    fn compute_live_pacemaker(
        &self,
    ) -> (
        pacemaker::BurnRate,
        pacemaker::BurnRate,
        usize,
        Option<pacemaker::CacheWarmth>,
    ) {
        let tz = self.config.timezone;
        let now = if self.sample_mode {
            self.sample_anchor.unwrap_or_else(Utc::now)
        } else {
            Utc::now()
        };
        let slice_start = timestamp::start_of_day_in(now, tz).min(now - Duration::hours(1));
        let start_idx = self
            .cached_records
            .partition_point(|r| r.timestamp < slice_start);
        let recent = &self.cached_records[start_idx..];

        let rate = pacemaker::compute_burn_rate_refs_at(
            recent
                .iter()
                .filter(|r| self.provider_enabled(r.provider.as_ref())),
            now,
            Duration::minutes(pacemaker::BURN_RATE_WINDOW_MINUTES),
        );
        let pace = pacemaker::compute_active_pace_for_date_refs(
            recent
                .iter()
                .filter(|r| self.provider_enabled(r.provider.as_ref())),
            timestamp::date_for(now, tz),
            tz,
        );
        let active_sessions = count_active_sessions_refs_at(
            recent
                .iter()
                .filter(|r| self.provider_enabled(r.provider.as_ref())),
            now,
        );
        let cache_warmth = pacemaker::compute_cache_warmth_refs_at(
            recent
                .iter()
                .filter(|r| self.provider_enabled(r.provider.as_ref())),
            self.pricing.as_ref(),
            self.no_cost,
            now,
        );
        (rate, pace, active_sessions, cache_warmth)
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
        provider_filter::sort_provider_options(
            &mut self.cached_provider_options,
            self.provider_filter_state.sort_column,
            self.provider_filter_state.sort_desc,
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
        Some(format!("clients:{active}/{total}"))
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
            } else if range.preset == Some(DatePreset::ThisWeek) {
                Some("vs Last Wk TD")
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

    fn open_help(&mut self) -> bool {
        self.hovered = None;
        self.show_help = true;
        self.help_close_hovered = false;
        self.help_scroll = 0;
        true
    }

    fn handle_help_key(&mut self, key: KeyEvent) -> bool {
        let code = match key.code {
            KeyCode::Char(c) => KeyCode::Char(normalize_hotkey(c)),
            other => other,
        };
        let max_scroll = help::max_scroll_offset(self.terminal_area);
        let page = help::visible_rows_capacity(self.terminal_area).max(1);
        match code {
            KeyCode::Char('j') | KeyCode::Down => {
                let next = self.help_scroll.saturating_add(1).min(max_scroll);
                if next == self.help_scroll {
                    false
                } else {
                    self.help_scroll = next;
                    true
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let next = self.help_scroll.saturating_sub(1);
                if next == self.help_scroll {
                    false
                } else {
                    self.help_scroll = next;
                    true
                }
            }
            KeyCode::PageDown => {
                let next = self.help_scroll.saturating_add(page).min(max_scroll);
                if next == self.help_scroll {
                    false
                } else {
                    self.help_scroll = next;
                    true
                }
            }
            KeyCode::PageUp => {
                let next = self.help_scroll.saturating_sub(page);
                if next == self.help_scroll {
                    false
                } else {
                    self.help_scroll = next;
                    true
                }
            }
            KeyCode::Home => {
                if self.help_scroll == 0 {
                    false
                } else {
                    self.help_scroll = 0;
                    true
                }
            }
            KeyCode::End => {
                if self.help_scroll == max_scroll {
                    false
                } else {
                    self.help_scroll = max_scroll;
                    true
                }
            }
            KeyCode::Esc | KeyCode::Char('?' | 'q' | ' ') | KeyCode::Enter => {
                self.show_help = false;
                self.help_close_hovered = false;
                self.help_scroll = 0;
                true
            }
            _ => false,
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
        let visible_rows = provider_filter::visible_rows_capacity(self.terminal_area, count);
        let code = match key.code {
            KeyCode::Char(c) => KeyCode::Char(normalize_hotkey(c)),
            other => other,
        };
        match code {
            KeyCode::Esc | KeyCode::Char('p') => {
                self.show_provider_filter = false;
                self.provider_filter_state.clear_hover();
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
                    self.provider_filter_state
                        .ensure_selected_visible(visible_rows);
                    true
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let next = self.provider_filter_state.selected.saturating_sub(1);
                if next == self.provider_filter_state.selected {
                    false
                } else {
                    self.provider_filter_state.selected = next;
                    self.provider_filter_state
                        .ensure_selected_visible(visible_rows);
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
        let had_inline_profile =
            self.activity_profile.is_some() || self.inline_profile_mode == InlineProfileMode::Shown;
        self.invalidate_visual_bases();
        if self.cache_enabled && !self.sample_mode {
            self.try_refresh_all_time_base("History refresh failed");
        }
        self.recompute_cards();
        self.reset_view_state();
        self.refresh_active_visual();
        if had_inline_profile
            && self.fullscreen == FullscreenView::None
            && self.activity_profile.is_none()
        {
            self.recompute_activity_profile();
        }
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

        let visible_rows = date_range::visible_body_rows(self.terminal_area);
        let code = match key.code {
            KeyCode::Char(c) => KeyCode::Char(normalize_hotkey(c)),
            other => other,
        };
        match code {
            KeyCode::Esc | KeyCode::Char('d') => {
                self.show_date_range = false;
                self.date_range_state.clear_hover();
                true
            }
            KeyCode::Char('r') => {
                self.show_date_range = false;
                self.date_range_state.clear_hover();
                self.clear_custom_range();
                true
            }
            KeyCode::Char('t') => {
                self.show_date_range = false;
                self.date_range_state.clear_hover();
                self.select_scope(Scope::Today)
            }
            KeyCode::Char('w') => {
                self.show_date_range = false;
                self.date_range_state.clear_hover();
                self.select_scope(Scope::Week)
            }
            KeyCode::Char('m') => {
                self.show_date_range = false;
                self.date_range_state.clear_hover();
                self.select_scope(Scope::Month)
            }
            KeyCode::Char('a') => {
                self.show_date_range = false;
                self.date_range_state.clear_hover();
                self.select_scope(Scope::AllTime)
            }
            KeyCode::Char('j') | KeyCode::Down => {
                let next = (self.date_range_state.selected + 1).min(DateRangeState::ITEM_COUNT - 1);
                if next == self.date_range_state.selected {
                    false
                } else {
                    self.date_range_state.selected = next;
                    self.date_range_state.ensure_selected_visible(visible_rows);
                    true
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let next = self.date_range_state.selected.saturating_sub(1);
                if next == self.date_range_state.selected {
                    false
                } else {
                    self.date_range_state.selected = next;
                    self.date_range_state.ensure_selected_visible(visible_rows);
                    true
                }
            }
            KeyCode::Tab => {
                self.date_range_state.selected = match self.date_range_state.selected {
                    idx if idx < DatePreset::ALL.len() => DateRangeState::SINCE_INDEX,
                    DateRangeState::SINCE_INDEX => DateRangeState::UNTIL_INDEX,
                    DateRangeState::UNTIL_INDEX => DateRangeState::APPLY_INDEX,
                    _ => 0,
                };
                self.date_range_state.ensure_selected_visible(visible_rows);
                true
            }
            KeyCode::BackTab => {
                self.date_range_state.selected = match self.date_range_state.selected {
                    idx if idx < DatePreset::ALL.len() => DateRangeState::APPLY_INDEX,
                    DateRangeState::SINCE_INDEX => 0,
                    DateRangeState::UNTIL_INDEX => DateRangeState::SINCE_INDEX,
                    _ => DateRangeState::UNTIL_INDEX,
                };
                self.date_range_state.ensure_selected_visible(visible_rows);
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
        self.clear_drill_state();
        self.custom_range = Some(range);
        self.custom_range_loaded_bounds = None;
        self.refresh_custom_range_records(true);
        self.reset_view_state();
    }

    fn clear_custom_range(&mut self) {
        self.clear_drill_state();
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
                if self.applied_filter != self.filter_text {
                    self.applied_filter = self.filter_text.clone();
                    self.reset_view_state();
                }
                true
            }
            KeyCode::Esc => {
                self.filter_active = false;
                self.filter_text.clear();
                if self.applied_filter != self.filter_backup {
                    self.applied_filter = self.filter_backup.clone();
                    self.reset_view_state();
                }
                true
            }
            KeyCode::Char(c) => {
                self.filter_text.push(c);
                self.applied_filter = self.filter_text.clone();
                self.reset_view_state();
                true
            }
            KeyCode::Backspace => {
                self.filter_text.pop();
                self.applied_filter = self.filter_text.clone();
                self.reset_view_state();
                true
            }
            _ => false,
        }
    }

    fn open_command_bar(&mut self, prefill: Option<&str>) -> bool {
        self.hovered = None;
        self.command_active = true;
        self.command_text = prefill.unwrap_or("").to_string();
        self.command_history_idx = None;
        true
    }

    pub(crate) fn take_pending_update_check(&mut self) -> bool {
        std::mem::replace(&mut self.pending_update_check, false)
    }

    pub(crate) fn take_pending_quota_refresh(&mut self) -> bool {
        std::mem::replace(&mut self.pending_quota_refresh, false)
    }

    fn request_quota_refresh_now(&mut self) {
        self.refresh_codex_quota_local();
        if self.sample_mode {
            self.quota_updated_at = Some(Utc::now());
            self.set_notice("Sample quota refreshed".to_string());
        } else {
            self.pending_quota_refresh = true;
            self.last_auto_quota_refresh = Some(Instant::now());
            self.set_notice("Refreshing subscription quota…".to_string());
        }
    }

    fn request_quota_refresh_throttled(&mut self) {
        if self.sample_mode {
            return;
        }
        let due = self
            .last_auto_quota_refresh
            .is_none_or(|last| last.elapsed() >= std::time::Duration::from_secs(10));
        if due {
            self.pending_quota_refresh = true;
            self.last_auto_quota_refresh = Some(Instant::now());
        }
    }

    fn refresh_codex_quota_local(&mut self) {
        if self.sample_mode || crate::quota::is_sandboxed() {
            return;
        }
        if let Some(snap) = crate::quota::codex_snapshot(&crate::quota::codex_home_dir()) {
            if let Some(existing) = self
                .quota
                .snapshots
                .iter_mut()
                .find(|s| s.source == "codex")
            {
                if *existing != snap {
                    *existing = snap;
                    self.quota_updated_at = Some(Utc::now());
                    self.dirty = true;
                }
            } else {
                self.quota.snapshots.insert(0, snap);
                self.quota_updated_at = Some(Utc::now());
                self.dirty = true;
            }
        }
    }

    fn scroll_quota_tile(&mut self, rect: Rect, up: bool) -> bool {
        let total = crate::quota::rows(&self.quota, Utc::now()).len();
        let inner_h = rect.height.saturating_sub(2);
        let budget_h = super::widgets::bento::quota_rows_budget_height(&self.quota, inner_h);
        let max_rows = super::widgets::bento::breakdown_visible_rows(total, budget_h);
        let max_scroll = total.saturating_sub(max_rows);
        let next = if up {
            self.quota_scroll.saturating_sub(1)
        } else {
            self.quota_scroll.saturating_add(1).min(max_scroll)
        };
        if next == self.quota_scroll {
            false
        } else {
            self.quota_scroll = next;
            true
        }
    }

    fn cycle_focused_pane(&mut self, terminal_area: Rect, forward: bool) -> bool {
        let layout = dashboard::dashboard_layout_for_app(terminal_area, self);
        let panes = layout.visible_panes(&self.config.bento.layout);
        if panes.len() <= 1 {
            self.focused_pane = None;
            return false;
        }
        let cur_idx = self
            .focused_pane
            .and_then(|p| panes.iter().position(|&cand| cand == p))
            .unwrap_or(0);
        let next_idx = if forward {
            (cur_idx + 1) % panes.len()
        } else {
            (cur_idx + panes.len() - 1) % panes.len()
        };
        let next = panes[next_idx];
        self.focused_pane = Some(next);
        self.set_notice(format!("Focused: {} (Tab cycle · Esc table)", next.label()));
        true
    }

    fn scroll_focused_bento_pane(&mut self, terminal_area: Rect, up: bool) -> bool {
        let tile = match self.focused_pane {
            Some(crate::config::BentoPane::Breakdown) => BentoTileId::Breakdown,
            Some(crate::config::BentoPane::Quota) => BentoTileId::Quota,
            Some(crate::config::BentoPane::BottomRight)
                if self.bottom_right_mode == BottomRightMode::Sessions =>
            {
                BentoTileId::BottomRight
            }
            _ => return false,
        };
        self.scroll_bento_tile(tile, up, terminal_area)
    }

    fn focus_pane_or_enable(&mut self, pane: crate::config::BentoPane) -> bool {
        self.fullscreen = FullscreenView::None;
        self.bento_enabled = true;
        if pane == crate::config::BentoPane::Profile
            && self.inline_profile_mode == InlineProfileMode::Hidden
        {
            self.inline_profile_mode = InlineProfileMode::Shown;
        }
        self.focused_pane = Some(pane);
        let _ = self.persist_bento_prefs();
        self.set_notice(format!("Focused: {}", pane.label()));
        true
    }

    fn open_layout_editor(&mut self) -> bool {
        self.show_layout_editor = true;
        self.layout_editor_state =
            super::views::layout_editor::LayoutEditorState::open_from(&self.config.bento.layout);
        true
    }

    #[allow(clippy::too_many_lines)]
    fn handle_layout_editor_key(&mut self, key: KeyEvent) -> bool {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc => {
                self.config.bento.layout = self.layout_editor_state.snapshot.clone();
                self.show_layout_editor = false;
                self.set_notice("Layout changes discarded".to_string());
                true
            }
            KeyCode::Enter => {
                self.config.bento.layout = self.layout_editor_state.effective_layout();
                self.show_layout_editor = false;
                if self.persist_bento_prefs() {
                    self.set_notice(if self.config.bento.layout.is_empty() {
                        "Reset to built-in responsive layout".to_string()
                    } else {
                        "Saved custom Bento layout".to_string()
                    });
                }
                true
            }
            KeyCode::Char('j') => {
                self.layout_editor_state.move_cursor(1);
                true
            }
            KeyCode::Char('k') => {
                self.layout_editor_state.move_cursor(-1);
                true
            }
            KeyCode::Down if !shift => {
                self.layout_editor_state.move_cursor(1);
                true
            }
            KeyCode::Up if !shift => {
                self.layout_editor_state.move_cursor(-1);
                true
            }
            KeyCode::Char('J' | 'd') => {
                if self.layout_editor_state.reorder_selected(false) {
                    self.config.bento.layout = self.layout_editor_state.effective_layout();
                    true
                } else {
                    false
                }
            }
            KeyCode::Char('K' | 'u') => {
                if self.layout_editor_state.reorder_selected(true) {
                    self.config.bento.layout = self.layout_editor_state.effective_layout();
                    true
                } else {
                    false
                }
            }
            KeyCode::Down if shift => {
                if self.layout_editor_state.reorder_selected(false) {
                    self.config.bento.layout = self.layout_editor_state.effective_layout();
                    true
                } else {
                    false
                }
            }
            KeyCode::Up if shift => {
                if self.layout_editor_state.reorder_selected(true) {
                    self.config.bento.layout = self.layout_editor_state.effective_layout();
                    true
                } else {
                    false
                }
            }
            KeyCode::Char(' ') => {
                if self.layout_editor_state.toggle_selected_visible() {
                    self.config.bento.layout = self.layout_editor_state.effective_layout();
                    true
                } else {
                    false
                }
            }
            KeyCode::Right | KeyCode::Tab => {
                if self.layout_editor_state.cycle_selected_span(true) {
                    self.config.bento.layout = self.layout_editor_state.effective_layout();
                    true
                } else {
                    false
                }
            }
            KeyCode::Left | KeyCode::BackTab => {
                if self.layout_editor_state.cycle_selected_span(false) {
                    self.config.bento.layout = self.layout_editor_state.effective_layout();
                    true
                } else {
                    false
                }
            }
            KeyCode::Char('s') => {
                self.layout_editor_state.stack_all_full();
                self.config.bento.layout = self.layout_editor_state.effective_layout();
                true
            }
            KeyCode::Char('r') => {
                self.layout_editor_state.reset_default();
                self.config.bento.layout.clear();
                true
            }
            _ => false,
        }
    }

    fn handle_layout_editor_mouse(&mut self, mouse: MouseEvent, area: Rect) -> bool {
        use super::views::layout_editor::{hit_test, LayoutEditorClick};
        if !matches!(
            mouse.kind,
            crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left)
        ) {
            return false;
        }
        match hit_test(area, &self.layout_editor_state, mouse.column, mouse.row) {
            LayoutEditorClick::Outside | LayoutEditorClick::Close => {
                self.config.bento.layout = self.layout_editor_state.snapshot.clone();
                self.show_layout_editor = false;
                true
            }
            LayoutEditorClick::Row(idx) => {
                self.layout_editor_state.selected = idx;
                true
            }
            LayoutEditorClick::ToggleVisible(idx) => {
                self.layout_editor_state.selected = idx;
                self.layout_editor_state.toggle_selected_visible();
                self.config.bento.layout = self.layout_editor_state.effective_layout();
                true
            }
            LayoutEditorClick::CycleSpan(idx) => {
                self.layout_editor_state.selected = idx;
                self.layout_editor_state.cycle_selected_span(true);
                self.config.bento.layout = self.layout_editor_state.effective_layout();
                true
            }
            LayoutEditorClick::MoveUp(idx) => {
                self.layout_editor_state.selected = idx;
                self.layout_editor_state.reorder_selected(true);
                self.config.bento.layout = self.layout_editor_state.effective_layout();
                true
            }
            LayoutEditorClick::MoveDown(idx) => {
                self.layout_editor_state.selected = idx;
                self.layout_editor_state.reorder_selected(false);
                self.config.bento.layout = self.layout_editor_state.effective_layout();
                true
            }
        }
    }

    pub(crate) fn take_pending_external_action(&mut self) -> Option<ExternalAction> {
        self.pending_external_action.take()
    }

    pub(crate) fn handle_update_applied(&mut self, from: &str, to: &str) {
        self.available_update = None;
        self.update_dismissed = false;
        self.set_notice(format!("Updated v{from} -> v{to} · run :restart to load"));
        self.dirty = true;
    }

    pub(crate) fn handle_update_up_to_date(&mut self, version: &str) {
        self.available_update = None;
        self.update_dismissed = false;
        self.set_notice(format!("tokemon v{version} is already up to date"));
        self.dirty = true;
    }

    pub(crate) fn handle_update_failed(&mut self, message: &str) {
        self.set_warning(format!("Command failed: {message}"));
        self.dirty = true;
    }

    pub(crate) fn mark_cli_subcommand_finished(&mut self, subcommand: &str) {
        self.set_notice(format!("Returned from `{subcommand}`"));
        self.dirty = true;
    }

    fn handle_update_check_finished(
        &mut self,
        result: &Result<UpdateCheckInfo, String>,
        explicit: bool,
    ) -> bool {
        match result {
            Ok(info) => {
                if info.update_available {
                    if explicit {
                        self.update_dismissed = false;
                        self.set_notice(format!(
                            "Update available: v{} -> v{} (run :update)",
                            info.current_version, info.latest_version
                        ));
                    }
                    self.available_update = Some(info.clone());
                } else {
                    self.available_update = None;
                    if explicit {
                        self.set_notice(format!("tokemon v{} is up to date", info.current_version));
                    }
                }
                self.dirty = true;
                true
            }
            Err(err) => {
                if explicit {
                    self.set_warning(format!("Update check failed: {err}"));
                    true
                } else {
                    false
                }
            }
        }
    }

    fn handle_command_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Enter => {
                let raw = self.command_text.clone();
                self.command_active = false;
                self.command_text.clear();
                self.command_history_idx = None;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return true;
                }
                if self.command_history.last().map(String::as_str) != Some(trimmed) {
                    self.command_history.push(trimmed.to_string());
                    if self.command_history.len() > 50 {
                        self.command_history.remove(0);
                    }
                }
                match command::parse_command(trimmed) {
                    Ok(cmd) => self.execute_command(cmd),
                    Err(err) => {
                        self.set_warning(err);
                        true
                    }
                }
            }
            KeyCode::Esc => {
                self.command_active = false;
                self.command_text.clear();
                self.command_history_idx = None;
                true
            }
            KeyCode::Tab => {
                if let Some(completed) = command::complete_input(&self.command_text) {
                    self.command_text = completed;
                }
                true
            }
            KeyCode::Up => self.navigate_command_history(true),
            KeyCode::Down => self.navigate_command_history(false),
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.command_text.push(c);
                self.command_history_idx = None;
                true
            }
            KeyCode::Backspace => {
                self.command_text.pop();
                self.command_history_idx = None;
                true
            }
            _ => false,
        }
    }

    fn navigate_command_history(&mut self, up: bool) -> bool {
        if self.command_history.is_empty() {
            return false;
        }
        let next_idx = if up {
            match self.command_history_idx {
                Some(idx) => Some(idx.saturating_sub(1)),
                None => Some(self.command_history.len() - 1),
            }
        } else {
            match self.command_history_idx {
                Some(idx) if idx + 1 < self.command_history.len() => Some(idx + 1),
                Some(_) => {
                    self.command_history_idx = None;
                    self.command_text.clear();
                    return true;
                }
                None => return false,
            }
        };
        if let Some(idx) = next_idx {
            self.command_history_idx = Some(idx);
            self.command_text = self.command_history[idx].clone();
            true
        } else {
            false
        }
    }

    #[allow(clippy::too_many_lines)]
    fn execute_command(&mut self, cmd: ParsedCommand) -> bool {
        match cmd {
            ParsedCommand::UpdateApply {
                version,
                prerelease,
                force,
            } => self.execute_update_command(version, prerelease, force),
            ParsedCommand::UpdateCheck => {
                if self.config.offline {
                    self.set_warning(
                        "Offline mode is enabled; disable `offline` to check updates".to_string(),
                    );
                    return true;
                }
                self.pending_update_check = true;
                self.set_notice("Checking GitHub Releases for updates…".to_string());
                true
            }
            ParsedCommand::UpdateDismiss => {
                self.update_dismissed = true;
                self.set_notice("Update badge dismissed for this session".to_string());
                true
            }
            ParsedCommand::QuotaLogin {
                provider,
                no_browser,
            } => {
                if self.config.offline {
                    self.set_warning(
                        "Offline mode is enabled; disable `offline` to run :login".to_string(),
                    );
                    return true;
                }
                let mut args = vec!["quota".to_string(), "login".to_string()];
                if let Some(p) = provider {
                    args.push(p.as_str().to_string());
                }
                if no_browser {
                    args.push("--no-browser".to_string());
                }
                self.pending_external_action = Some(ExternalAction::RunCliSubcommand(args));
                true
            }
            ParsedCommand::QuotaStatus => {
                self.pending_external_action = Some(ExternalAction::RunCliSubcommand(vec![
                    "quota".to_string(),
                    "status".to_string(),
                ]));
                true
            }
            ParsedCommand::QuotaRefresh => {
                self.request_quota_refresh_now();
                true
            }
            ParsedCommand::ShowQuotaTab => {
                self.focus_pane_or_enable(crate::config::BentoPane::Quota)
            }
            ParsedCommand::FocusPane(pane) => self.focus_pane_or_enable(pane),
            ParsedCommand::LayoutEdit => self.open_layout_editor(),
            ParsedCommand::LayoutStackAll => {
                let mut slots = crate::config::normalized_bento_layout(&self.config.bento.layout);
                for slot in &mut slots {
                    slot.span = crate::config::PaneSpan::Full;
                }
                self.config.bento.layout = slots;
                self.bento_enabled = true;
                if self.persist_bento_prefs() {
                    self.set_notice("Stacked all panes full-width".to_string());
                }
                true
            }
            ParsedCommand::LayoutReset => {
                self.config.bento.layout.clear();
                self.bento_enabled = true;
                if self.persist_bento_prefs() {
                    self.set_notice("Reset to built-in responsive layout".to_string());
                }
                true
            }
            ParsedCommand::FocusBreakdown(mode) => {
                if let Some(m) = mode {
                    self.breakdown_mode = m;
                    self.breakdown_scroll = 0;
                }
                self.focus_pane_or_enable(crate::config::BentoPane::Breakdown)
            }
            ParsedCommand::FocusVelocity(mode) => {
                if let Some(m) = mode {
                    self.velocity_mode = m;
                }
                self.focus_pane_or_enable(crate::config::BentoPane::Velocity)
            }
            ParsedCommand::FocusHeatmap { fullscreen } => {
                if fullscreen {
                    self.open_fullscreen_view(FullscreenView::Heatmap);
                    true
                } else {
                    self.bottom_right_mode = BottomRightMode::Heatmap;
                    self.focus_pane_or_enable(crate::config::BentoPane::BottomRight)
                }
            }
            ParsedCommand::FocusRhythm => {
                self.bottom_right_mode = BottomRightMode::Rhythm24x7;
                self.focus_pane_or_enable(crate::config::BentoPane::BottomRight)
            }
            ParsedCommand::FocusProfile { fullscreen, hide } => {
                if fullscreen {
                    self.open_fullscreen_view(FullscreenView::ActivityProfile);
                    true
                } else if hide {
                    self.inline_profile_mode = InlineProfileMode::Hidden;
                    if self.focused_pane == Some(crate::config::BentoPane::Profile) {
                        self.focused_pane = None;
                    }
                    let _ = self.persist_bento_prefs();
                    self.set_notice("Inline profile hidden".to_string());
                    true
                } else {
                    self.inline_profile_mode = InlineProfileMode::Shown;
                    self.focus_pane_or_enable(crate::config::BentoPane::Profile)
                }
            }
            ParsedCommand::Restart => {
                self.pending_external_action = Some(ExternalAction::Restart);
                false
            }
            ParsedCommand::Refresh => self.refresh_from_sources(false),
            ParsedCommand::Reparse => self.refresh_from_sources(true),
            ParsedCommand::Currency { code, fx_rate } => {
                self.apply_currency_command(&code, fx_rate)
            }
            ParsedCommand::Theme(None) => self.cycle_theme(),
            ParsedCommand::Theme(Some(theme)) => self.apply_theme_preset(theme),
            ParsedCommand::Scope(scope) => {
                let _ = self.select_scope(scope);
                self.set_notice(format!("Scope: {}", scope.label()));
                true
            }
            ParsedCommand::View(target) => self.execute_view_command(target),
            ParsedCommand::Provider(filters) => self.apply_provider_command_filter(&filters),
            ParsedCommand::Export => self.export_current_view(),
            ParsedCommand::Doctor => self.queue_cli_subcommand("doctor"),
            ParsedCommand::Discover => self.queue_cli_subcommand("discover"),
            ParsedCommand::Budget => self.queue_cli_subcommand("budget"),
            ParsedCommand::Settings => self.open_settings_at(None),
            ParsedCommand::Help(None) => {
                self.show_help = true;
                self.help_close_hovered = false;
                true
            }
            ParsedCommand::Help(Some(topic)) => {
                if let Some(spec) = command::find_spec(&topic) {
                    self.set_notice(format!("{} — {}", spec.usage, spec.summary));
                } else {
                    self.set_warning(format!("Unknown command ':{topic}' (try :help)"));
                }
                true
            }
            ParsedCommand::Quit => {
                self.should_quit = true;
                false
            }
        }
    }

    fn execute_update_command(
        &mut self,
        version: Option<String>,
        prerelease: bool,
        force: bool,
    ) -> bool {
        if self.config.offline {
            self.set_warning(
                "Offline mode is enabled; disable `offline` to run :update".to_string(),
            );
            return true;
        }
        self.pending_external_action = Some(ExternalAction::RunUpdate(UpdateOptions {
            check: false,
            version,
            prerelease,
            force,
            allow_unverified: false,
            json: false,
            offline: false,
        }));
        true
    }

    fn execute_view_command(&mut self, target: ViewTarget) -> bool {
        match target {
            ViewTarget::Models | ViewTarget::History | ViewTarget::Sessions => {
                let was_fs = self.fullscreen != FullscreenView::None;
                self.fullscreen = FullscreenView::None;
                let tab = match target {
                    ViewTarget::Models => TableTab::Models,
                    ViewTarget::History => TableTab::History,
                    ViewTarget::Sessions => TableTab::Sessions,
                    _ => unreachable!(),
                };
                self.switch_table_tab(tab) || was_fs
            }
            ViewTarget::Heatmap => {
                self.open_fullscreen_view(FullscreenView::Heatmap);
                true
            }
            ViewTarget::Spikes => {
                self.open_fullscreen_view(FullscreenView::SpikeChart);
                true
            }
            ViewTarget::Profile => {
                self.open_fullscreen_view(FullscreenView::ActivityProfile);
                true
            }
        }
    }

    fn queue_cli_subcommand(&mut self, subcommand: &str) -> bool {
        self.pending_external_action = Some(ExternalAction::RunCliSubcommand(
            self.build_cli_subcommand_args(subcommand),
        ));
        true
    }

    fn refresh_from_sources(&mut self, force_reparse: bool) -> bool {
        if self.sample_mode {
            self.rebuild_sample_records();
            self.invalidate_visual_bases();
            self.recompute_cards();
            self.recompute_detail();
            self.refresh_active_visual();
            self.set_notice("Sample data refreshed".to_string());
            return true;
        }
        match self.poll_sources_with_reparse(force_reparse) {
            Ok(()) => {
                if force_reparse {
                    self.invalidate_visual_bases();
                    self.custom_range_loaded_bounds = None;
                }
                let _ = self.reload_from_cache();
                self.refresh_active_visual();
                self.refresh_codex_quota_local();
                self.pending_quota_refresh = true;
                self.set_notice(if force_reparse {
                    "Reparsed all sources".to_string()
                } else {
                    "Refreshed usage data".to_string()
                });
            }
            Err(err) => self.set_warning(format!("Refresh failed: {err}")),
        }
        true
    }

    fn apply_currency_command(&mut self, code: &str, fx_rate: Option<f64>) -> bool {
        self.config.display_currency = code.to_string();
        self.config.fx_rate = fx_rate;
        self.settings_state.draft.display_currency = code.to_string();
        self.settings_state.draft.fx_rate = fx_rate;
        crate::currency::set_active_from_config(
            Some(self.config.display_currency.as_str()),
            self.config.fx_rate,
            self.config.offline || self.sample_mode,
        );
        self.dirty = true;
        if self.persist_config {
            if let Err(err) = self.config.set_key("display_currency", code) {
                self.set_warning(format!("Currency set to {code} (save failed: {err})"));
                return true;
            }
            let rate_str = match fx_rate {
                Some(r) => r.to_string(),
                None => "unset".to_string(),
            };
            if let Err(err) = self.config.set_key("fx_rate", &rate_str) {
                self.set_warning(format!("Currency {code} saved, FX save failed: {err}"));
                return true;
            }
        }
        let symbol = crate::currency::active_symbol();
        if let Some(r) = fx_rate {
            self.set_notice(format!("Currency: {code} ({symbol}, fx {r})"));
        } else {
            self.set_notice(format!("Currency: {code} ({symbol})"));
        }
        true
    }

    fn apply_provider_command_filter(&mut self, filters: &[String]) -> bool {
        if filters.is_empty() {
            self.disabled_providers.clear();
            self.apply_provider_filter_change();
            self.set_notice("Showing all providers".to_string());
            return true;
        }

        let mut all_ids: Vec<String> = self
            .cached_provider_options
            .iter()
            .map(|p| p.id.clone())
            .collect();
        if all_ids.is_empty() {
            for src in self.registry.all() {
                all_ids.push(src.name().to_string());
            }
        }

        let matched: HashSet<String> = all_ids
            .iter()
            .filter(|id| {
                let label = display::display_client(id);
                let id_l = id.to_ascii_lowercase();
                let label_l = label.to_ascii_lowercase();
                filters.iter().any(|q| {
                    let q_l = q.to_ascii_lowercase();
                    id_l == q_l || label_l == q_l || id_l.contains(&q_l) || label_l.contains(&q_l)
                })
            })
            .cloned()
            .collect();

        if matched.is_empty() {
            self.set_warning(format!("No matching provider for '{}'", filters.join(", ")));
            return true;
        }

        self.disabled_providers = all_ids
            .into_iter()
            .filter(|id| !matched.contains(id))
            .collect();
        self.apply_provider_filter_change();
        let active_labels: Vec<String> = matched
            .iter()
            .map(|id| display::display_client(id).into_owned())
            .collect();
        self.set_notice(format!("Provider filter: {}", active_labels.join(", ")));
        true
    }

    #[must_use]
    fn build_cli_subcommand_args(&self, subcommand: &str) -> Vec<String> {
        let mut args = vec![subcommand.to_string()];
        if self.config.offline {
            args.push("--offline".to_string());
        }
        if !self.config.display_currency.eq_ignore_ascii_case("USD") {
            args.push("--currency".to_string());
            args.push(self.config.display_currency.clone());
            if let Some(rate) = self.config.fx_rate {
                args.push("--fx-rate".to_string());
                args.push(rate.to_string());
            }
        }
        args
    }

    #[allow(clippy::too_many_lines)]
    fn handle_settings_key(&mut self, key: KeyEvent) -> bool {
        if self.settings_state.confirming_discard {
            let confirm_code = match key.code {
                KeyCode::Char(c) => KeyCode::Char(normalize_hotkey(c)),
                other => other,
            };
            return match confirm_code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    self.close_settings();
                    true
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                    self.settings_state.confirming_discard = false;
                    true
                }
                _ => false,
            };
        }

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

        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('s' | 'S'))
        {
            return self.begin_settings_save_review();
        }

        let settings_content_h =
            Self::settings_content_height(self.terminal_area, &self.settings_state);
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
            KeyCode::Esc | KeyCode::Char('S') => self.request_close_settings(),
            KeyCode::Char('j') | KeyCode::Down => {
                state.selected = (state.selected + 1).min(SettingField::COUNT - 1);
                state.ensure_selected_visible(settings_content_h);
                true
            }
            KeyCode::Char('k') | KeyCode::Up => {
                state.selected = state.selected.saturating_sub(1);
                state.ensure_selected_visible(settings_content_h);
                true
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.activate_current_setting(),
            KeyCode::Left => {
                let field = state.current_field();
                if field.is_enum() {
                    field.cycle_enum_prev(&mut state.draft);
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
            KeyCode::Char('s' | 'W') if self.settings_state.unsaved => {
                self.settings_state.confirming_save = true;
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
        self.settings_state.confirming_save = false;
        self.settings_state.confirming_discard = false;
        if self.sample_mode {
            self.apply_saved_config(&old_config, false);
            self.settings_state.unsaved = false;
            self.settings_state.flash_message =
                Some(("Applied (sample mode)".to_string(), Instant::now()));
            return true;
        }
        match self.settings_state.draft.save() {
            Ok(()) => {
                self.apply_saved_config(&old_config, true);
                self.settings_state.unsaved = false;
                self.settings_state.flash_message = Some(("Saved!".to_string(), Instant::now()));
            }
            Err(error) => {
                self.settings_state.flash_message =
                    Some((format!("Failed to save config: {error}"), Instant::now()));
            }
        }
        true
    }

    fn apply_saved_config(&mut self, old_config: &Config, load_io: bool) {
        self.config = self.settings_state.draft.clone();
        super::theme::set_theme(self.config.theme);
        crate::currency::set_active_from_config(
            Some(self.config.display_currency.as_str()),
            self.config.fx_rate,
            self.config.offline || !load_io || self.sample_mode,
        );
        let currency_changed = self.config.display_currency != old_config.display_currency
            || self.config.fx_rate != old_config.fx_rate;
        self.no_cost = self.settings_state.draft.no_cost;
        self.last_today = timestamp::today_in(self.config.timezone);
        let allow_io = load_io && self.cache_enabled && !self.sample_mode;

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
            self.try_refresh_all_time_base("History refresh failed");
        }

        let cache_filter_changed = self.config.timezone != old_config.timezone
            || self.config.providers != old_config.providers
            || self.no_cost != old_config.no_cost
            || self.config.reparse != old_config.reparse;

        let had_inline_profile =
            self.activity_profile.is_some() || self.inline_profile_mode == InlineProfileMode::Shown;
        if cache_filter_changed {
            self.invalidate_visual_bases();
            self.custom_range_loaded_bounds = None;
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
        self.dirty |= currency_changed;
        if allow_io || self.sample_mode {
            if self.fullscreen != FullscreenView::None {
                self.refresh_active_visual();
            } else if cache_filter_changed && had_inline_profile {
                self.recompute_activity_profile();
            }
        }
    }

    fn invalidate_visual_bases(&mut self) {
        self.heatmap_base = None;
        self.activity_profile_base = None;
        self.activity_profile = None;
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

        let (sql_since, sql_until) = sqlite_date_bounds(None, Some(cutoff_pred), tz);
        let mut historical = self.load_historical_records(sql_since, sql_until)?;
        // Enforce exact local/UTC cutoff partition so boundary records are never
        // dropped or double-counted against `cached_records` (`date_for >= cutoff`).
        historical.retain(|r| timestamp::date_for(r.timestamp, tz) < cutoff);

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
        let force_reparse = self.config.reparse && !self.initial_load_done;
        self.poll_sources_with_reparse(force_reparse)
    }

    fn poll_sources_with_reparse(&mut self, force_reparse: bool) -> crate::error::Result<()> {
        let mut cache = cache::Cache::open_with_busy_timeout(TUI_CACHE_BUSY_TIMEOUT)?;
        for provider in self.registry.all() {
            let _ = cache.sync_parser_version(provider.name(), provider.parser_version());
        }
        let cached_mtimes = if force_reparse {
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
        if !self.no_cost
            && cache
                .preserved_stats()
                .is_ok_and(|s| s.unfrozen_preserved_entries > 0)
        {
            if let Ok(engine) = crate::cost::PricingEngine::load(true) {
                if engine.has_prices() {
                    let _ = cache.freeze_preserved_costs(&engine);
                }
            }
        }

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
        let prev_cache_warmth = self.cache_warmth.clone();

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
            || self.active_session_count != prev_active_session_count
            || self.cache_warmth != prev_cache_warmth;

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

        let (rate, pace, active_sessions, cache_warmth) = self.compute_live_pacemaker();
        self.burn_rate = rate;
        self.today_active_pace = pace;
        self.active_session_count = active_sessions;
        self.cache_warmth = cache_warmth;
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
        self.breakdown_scroll = 0;
        self.top_sessions_scroll = 0;
        self.selected_row = None;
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

        // When drilled into a period from History view, restrict records to that period.
        let period_filtered_no_api: Vec<&Record> = if let Some(ref period) = self.drill_period {
            filtered
                .iter()
                .copied()
                .filter(|r| record_in_period(r, period, tz))
                .collect()
        } else {
            filtered.clone()
        };

        let period_filtered: Vec<&Record> = if let Some(ref api) = self.api_filter {
            period_filtered_no_api
                .iter()
                .copied()
                .filter(|r| record_matches_api(r, api))
                .collect()
        } else {
            period_filtered_no_api.clone()
        };
        let filtered_for_base: Vec<&Record> = if let Some(ref api) = self.api_filter {
            filtered
                .iter()
                .copied()
                .filter(|r| record_matches_api(r, api))
                .collect()
        } else {
            filtered
        };

        // For All Time, merge historical base models with current window unless dirty or single-session drilled.
        let session_drill_target = self
            .drill_target
            .as_ref()
            .filter(|t| t.session_id.is_some());
        let use_base =
            include_all_time_base && !self.all_time_base_dirty && session_drill_target.is_none();

        // Aggregate into model-level breakdown for the selected scope (or drilled period/session).
        let mut daily_summaries: Option<Vec<PeriodSummary>> = None;
        let mut models = if let Some(target) = session_drill_target {
            let mut in_mem: Vec<&Record> = period_filtered
                .iter()
                .copied()
                .filter(|r| matches_drill_target(r, target))
                .collect();
            let owned_hist: Vec<Record>;
            if in_mem.is_empty()
                && !self.sample_mode
                && self.cache_enabled
                && (self.drill_period.is_some()
                    || (self.custom_range.is_none() && self.scope == Scope::AllTime))
            {
                if let Some(records) = load_historical_session_records(
                    &mut self.read_cache,
                    &self.config.providers,
                    self.no_cost,
                    self.pricing.as_ref(),
                    self.drill_period.as_ref(),
                    self.cached_records.is_empty(),
                ) {
                    owned_hist = records;
                    in_mem = owned_hist
                        .iter()
                        .filter(|r| {
                            self.provider_enabled(r.provider.as_ref())
                                && match self.api_filter.as_deref() {
                                    Some(api) => record_matches_api(r, api),
                                    None => true,
                                }
                                && {
                                    let d = timestamp::date_for(r.timestamp, tz);
                                    d >= since && until.is_none_or(|u| d <= u)
                                }
                                && self
                                    .drill_period
                                    .as_ref()
                                    .is_none_or(|p| record_in_period(r, p, tz))
                                && matches_drill_target(r, target)
                        })
                        .collect();
                }
            }
            let summaries = rollup::aggregate_daily_refs_in(&in_mem, tz);
            aggregate_summaries_to_models(&summaries, self.group_by)
        } else if let Some(ref period) = self.drill_period {
            if use_base && period.is_weekly {
                let window_weekly = rollup::aggregate_weekly_refs_in(&filtered_for_base, tz);
                let base_weekly = match self.api_filter.as_deref() {
                    Some(api) => filter_summaries_by_api(&self.all_time_base_weekly, api, |p| {
                        self.cache_enabled || self.provider_enabled(p)
                    }),
                    None => self.all_time_base_weekly.clone(),
                };
                let merged_weekly = merge_period_summaries(&base_weekly, &window_weekly);
                merged_weekly
                    .into_iter()
                    .find(|s| s.date == period.date)
                    .map_or_else(Vec::new, |matched| {
                        aggregate_summaries_to_models(&[matched], self.group_by)
                    })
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
            if use_base {
                if let Some(ref api) = self.api_filter {
                    let filtered_base = if self.all_time_base_weekly.is_empty() {
                        self.all_time_base_models
                            .iter()
                            .filter(|m| {
                                (m.provider.is_empty() || self.provider_enabled(&m.provider))
                                    && ((m.model.is_empty() && m.raw_model.is_empty())
                                        || api_provider_label(m.effective_raw_model())
                                            .eq_ignore_ascii_case(api))
                            })
                            .cloned()
                            .collect()
                    } else {
                        let base_weekly =
                            filter_summaries_by_api(&self.all_time_base_weekly, api, |p| {
                                self.cache_enabled || self.provider_enabled(p)
                            });
                        aggregate_summaries_to_models(&base_weekly, self.group_by)
                    };
                    merge_model_usages(&filtered_base, &window_models)
                } else if self.cache_enabled || self.disabled_providers.is_empty() {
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
            }
        };

        // Apply provider/model filter if set
        let filter_lower =
            (!self.applied_filter.is_empty()).then(|| self.applied_filter.to_lowercase());
        if let Some(ref fl) = filter_lower {
            models.retain(|m| matches_model_filter(m, fl));
        }

        // Compute previous-period per-model comparison map BEFORE delta sorting so sorting by Δ% sees current deltas.
        // Skip comparison when drilled into a specific period, model/client, or session.
        self.prev_model_costs.clear();
        self.prev_model_tokens.clear();
        let prev_range = if self.drill_period.is_some() || self.drill_target.is_some() {
            None
        } else {
            match &self.custom_range {
                Some(range) => previous_custom_range(range),
                None => previous_period_range(self.scope, today),
            }
        };
        if let Some((prev_since, prev_until)) = prev_range {
            let prev_filtered: Vec<&Record> = source_slice
                .iter()
                .filter(|r| {
                    if !self.provider_enabled(r.provider.as_ref()) {
                        return false;
                    }
                    if let Some(ref api) = self.api_filter {
                        if !record_matches_api(r, api) {
                            return false;
                        }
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

        // Assign aggregate totals BEFORE sorting/column folding check so `ColumnWidths::from_app`
        // sees accurate `detail_total_*` when computing active folding and Share%.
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
            self.history_summaries = if use_base {
                let window_weekly = rollup::aggregate_weekly_refs_in(&filtered_for_base, tz);
                let base_weekly = match self.api_filter.as_deref() {
                    Some(api) => filter_summaries_by_api(&self.all_time_base_weekly, api, |p| {
                        self.cache_enabled || self.provider_enabled(p)
                    }),
                    None => self.all_time_base_weekly.clone(),
                };
                merge_period_summaries(&base_weekly, &window_weekly)
            } else if self.history_uses_weekly() {
                rollup::aggregate_weekly_refs_in(&filtered_for_base, tz)
            } else {
                daily_summaries
                    .unwrap_or_else(|| rollup::aggregate_daily_refs_in(&period_filtered, tz))
            };

            let folding = super::widgets::usage_table::active_folding(self.terminal_area, self);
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
                sort_models_by(
                    &mut summary.models,
                    self.sort_column,
                    self.sort_descending,
                    self.group_by,
                    self.no_cost,
                    folding,
                    &self.prev_model_costs,
                    &self.prev_model_tokens,
                );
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

        // Precompute multi-tile Bento analytics from already-loaded records (zero extra I/O).
        self.bento = bento::build_bento_data(
            &period_filtered,
            source_slice,
            &self.cached_records,
            &self.disabled_providers,
            self.pricing.as_ref(),
            tz,
            self.scope,
            since,
            until,
            today,
            self.no_cost,
            self.config.budget.workdays_only,
            self.sample_anchor.unwrap_or_else(Utc::now),
            self.custom_range.is_some() || self.drill_period.is_some(),
            self.detail_total_cost,
            self.detail_total_tokens,
            self.detail_total_requests,
            self.detail_total_unpriced,
            self.detail_total_input,
            self.detail_total_output,
            self.detail_total_cache_read,
            self.detail_total_cache_write,
            self.detail_total_thinking,
        );
        if self.api_filter.is_some() {
            self.bento.api_providers =
                bento::build_api_breakdown(&period_filtered_no_api, self.no_cost);
        }

        if self.show_sessions {
            let window_cutoff = Scope::Month.since_in(tz) - Duration::days(30);
            let needs_historical_cache = !self.sample_mode
                && match self.drill_period {
                    Some(ref period) => period.date < window_cutoff,
                    None => self
                        .custom_range
                        .as_ref()
                        .map_or(self.scope == Scope::AllTime, CustomDateRange::is_all_time),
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
                let iter = owned_records.iter().filter(|r| {
                    self.provider_enabled(r.provider.as_ref())
                        && match self.api_filter.as_deref() {
                            Some(api) => record_matches_api(r, api),
                            None => true,
                        }
                        && {
                            let d = timestamp::date_for(r.timestamp, tz);
                            d >= since && until.is_none_or(|u| d <= u)
                        }
                });
                if let Some(ref period) = self.drill_period {
                    iter.filter(|r| record_in_period(r, period, tz)).collect()
                } else {
                    iter.collect()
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
            self.detail_total_cost = sessions.iter().map(|s| s.cost).sum();
            self.detail_total_unpriced = if self.no_cost {
                0
            } else {
                sessions.iter().map(|s| s.unpriced_requests).sum()
            };
            self.detail_total_tokens = sessions.iter().map(|s| s.total_tokens).sum();
            self.detail_total_requests = sessions.iter().map(|s| s.request_count).sum();
            self.detail_total_input = sessions.iter().map(|s| s.input_tokens).sum();
            self.detail_total_output = sessions.iter().map(|s| s.output_tokens).sum();
            self.detail_total_cache_read = sessions.iter().map(|s| s.cache_read_tokens).sum();
            self.detail_total_cache_write = sessions.iter().map(|s| s.cache_creation_tokens).sum();
            self.detail_total_thinking = sessions.iter().map(|s| s.thinking_tokens).sum();
            self.detail_sessions = sessions;
            self.cached_column_widths = ColumnWidths::from_app(self);
            let folding = super::widgets::usage_table::active_folding(self.terminal_area, self);
            sort_sessions_by(
                &mut self.detail_sessions,
                self.sort_column,
                self.sort_descending,
                self.no_cost,
                folding,
            );
        } else {
            self.detail_sessions.clear();
            self.cached_column_widths = ColumnWidths::from_app(self);
            if !self.show_history {
                let folding = super::widgets::usage_table::active_folding(self.terminal_area, self);
                sort_models_by(
                    &mut self.detail_models,
                    self.sort_column,
                    self.sort_descending,
                    self.group_by,
                    self.no_cost,
                    folding,
                    &self.prev_model_costs,
                    &self.prev_model_tokens,
                );
            }
        }
        if self.applied_filter.is_empty()
            && self.api_filter.is_none()
            && self.disabled_providers.is_empty()
            && self.custom_range.is_none()
        {
            self.unfiltered_table_rows = self.selectable_row_count();
        }
        self.validate_selection();
    }

    fn refresh_active_visual(&mut self) {
        match self.fullscreen {
            FullscreenView::None => {
                if self.activity_profile.is_some() {
                    self.recompute_activity_profile();
                }
                if !self.heatmap_data.is_empty() {
                    self.recompute_heatmap();
                }
            }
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

        if self.sample_mode || !self.cache_enabled {
            let live_records =
                filter_records_by_providers(&self.cached_records, &self.disabled_providers);
            self.heatmap_data =
                HeatmapBase::default().merge_records_in(&live_records, tz, Some(min_date));
        } else {
            if self.heatmap_base.is_none() {
                let window_start = in_memory_window_start(tz);
                // Cover the full 53-week Monday start plus ±1 day UTC timezone margin.
                let query_since = today - Duration::days(372);
                let (sql_since, sql_until) =
                    sqlite_date_bounds(Some(query_since), window_start.pred_opt(), tz);
                match self.load_historical_records(sql_since, sql_until) {
                    Ok(mut records) => {
                        records.retain(|r| {
                            timestamp::date_for(r.timestamp, tz) < window_start
                                && self.provider_enabled(r.provider.as_ref())
                        });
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
                let live_records =
                    filter_records_by_providers(&self.cached_records, &self.disabled_providers);
                self.heatmap_data = base.merge_records_in(&live_records, tz, Some(min_date));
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

        if self.sample_mode || !self.cache_enabled {
            let live_records =
                filter_records_by_providers(&self.cached_records, &self.disabled_providers);
            self.activity_profile = Some(ActivityProfileBase::default().merge_records_in(
                &live_records,
                tz,
                Some(min_date),
            ));
            return;
        }

        if self.activity_profile_base.is_none() {
            let window_start = in_memory_window_start(tz);
            // Apply -1 day margin for UTC+N local timezones, then filter in-memory by date_for.
            let query_since = min_date - Duration::days(1);
            let (sql_since, sql_until) =
                sqlite_date_bounds(Some(query_since), window_start.pred_opt(), tz);
            match self.load_historical_records(sql_since, sql_until) {
                Ok(mut records) => {
                    records.retain(|r| {
                        timestamp::date_for(r.timestamp, tz) < window_start
                            && self.provider_enabled(r.provider.as_ref())
                    });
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
            let live_records =
                filter_records_by_providers(&self.cached_records, &self.disabled_providers);
            self.activity_profile = Some(base.merge_records_in(&live_records, tz, Some(min_date)));
        }
    }

    fn recompute_spike_chart(&mut self) {
        let now = if self.sample_mode {
            self.sample_anchor.unwrap_or_else(Utc::now)
        } else {
            Utc::now()
        };
        let start = timestamp::start_of_day_in(now, self.config.timezone);
        let active = filter_records_by_providers(&self.cached_records, &self.disabled_providers);
        self.spike_data = Some(spike_chart::build_spike_data(&active, start, now, 5 * 60));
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

pub(crate) enum HistoryRow<'a> {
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
    if let Some(ref sid) = target.session_id {
        if record.session_id.as_deref() != Some(sid.as_str()) {
            return false;
        }
    }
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
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub(crate) fn count_active_sessions_at(records: &[Record], now: DateTime<Utc>) -> usize {
    count_active_sessions_refs_at(records.iter(), now)
}

fn count_active_sessions_refs_at<'a, I>(records: I, now: DateTime<Utc>) -> usize
where
    I: IntoIterator<Item = &'a Record>,
{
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
fn record_matches_api(r: &Record, api: &str) -> bool {
    if let Some(m) = r.model.as_deref() {
        api_provider_label(m).eq_ignore_ascii_case(api)
    } else {
        api_provider_label("").eq_ignore_ascii_case(api)
    }
}

fn filter_summaries_by_api(
    summaries: &[PeriodSummary],
    api: &str,
    keep_provider: impl Fn(&str) -> bool,
) -> Vec<PeriodSummary> {
    summaries
        .iter()
        .filter_map(|s| {
            let models: Vec<ModelUsage> = s
                .models
                .iter()
                .filter(|m| {
                    (m.provider.is_empty() || keep_provider(&m.provider))
                        && api_provider_label(m.effective_raw_model()).eq_ignore_ascii_case(api)
                })
                .cloned()
                .collect();
            if models.is_empty() {
                None
            } else {
                let mut cloned = s.clone();
                cloned.models = models;
                recompute_summary_totals(&mut cloned);
                Some(cloned)
            }
        })
        .collect()
}

fn matches_model_filter(m: &ModelUsage, filter_lower: &str) -> bool {
    let api_label = if m.model.is_empty() && m.raw_model.is_empty() {
        ""
    } else {
        api_provider_label(m.effective_raw_model())
    };
    m.model.to_lowercase().contains(filter_lower)
        || m.provider.to_lowercase().contains(filter_lower)
        || crate::display::display_client(&m.provider)
            .to_lowercase()
            .contains(filter_lower)
        || api_label.to_lowercase().contains(filter_lower)
}

fn matches_session_filter(s: &SessionSummary, filter_lower: &str) -> bool {
    let api_label = api_provider_label(s.effective_raw_dominant_model());
    s.session_id.to_lowercase().contains(filter_lower)
        || s.client.to_lowercase().contains(filter_lower)
        || s.raw_client.to_lowercase().contains(filter_lower)
        || s.dominant_model.to_lowercase().contains(filter_lower)
        || s.raw_dominant_model.to_lowercase().contains(filter_lower)
        || api_label.to_lowercase().contains(filter_lower)
}

#[cfg(test)]
fn sort_sessions(sessions: &mut [SessionSummary], order: SortOrder) {
    let (col, desc) = match order {
        SortOrder::CostDesc => (SortColumn::Cost, true),
        SortOrder::TokensDesc => (SortColumn::Total, true),
        SortOrder::NameAsc => (SortColumn::Name, false),
        SortOrder::RequestsDesc => (SortColumn::Requests, true),
    };
    sort_sessions_by(sessions, col, desc, false, (false, false, false));
}

fn cmp_opt_f64_none_last(a: Option<f64>, b: Option<f64>, desc: bool) -> std::cmp::Ordering {
    match (a, b) {
        (Some(x), Some(y)) => {
            let ord = x.total_cmp(&y);
            if desc {
                ord.reverse()
            } else {
                ord
            }
        }
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn sort_sessions_by(
    sessions: &mut [SessionSummary],
    col: SortColumn,
    desc: bool,
    no_cost: bool,
    (fold_cache_read, fold_cache_write, fold_thinking): (bool, bool, bool),
) {
    let folded_in = |s: &SessionSummary| {
        s.input_tokens
            .saturating_add(if fold_cache_read {
                s.cache_read_tokens
            } else {
                0
            })
            .saturating_add(if fold_cache_write {
                s.cache_creation_tokens
            } else {
                0
            })
    };
    let folded_out = |s: &SessionSummary| {
        s.output_tokens
            .saturating_add(if fold_thinking { s.thinking_tokens } else { 0 })
    };
    let avg_req = |s: &SessionSummary| -> Option<f64> {
        if s.request_count == 0 {
            None
        } else if no_cost {
            Some(s.total_tokens as f64 / s.request_count as f64)
        } else {
            Some(s.cost / s.request_count as f64)
        }
    };
    sessions.sort_by(|a, b| {
        let primary = match col {
            SortColumn::CacheHit => cmp_opt_f64_none_last(
                crate::render::helpers::cache_hit_pct(
                    a.input_tokens,
                    a.cache_read_tokens,
                    a.cache_creation_tokens,
                ),
                crate::render::helpers::cache_hit_pct(
                    b.input_tokens,
                    b.cache_read_tokens,
                    b.cache_creation_tokens,
                ),
                desc,
            ),
            SortColumn::AvgPerReq => cmp_opt_f64_none_last(avg_req(a), avg_req(b), desc),
            other => {
                let ord = match other {
                    SortColumn::Name => {
                        let la = super::widgets::usage_table::format_session_label(
                            &a.session_id,
                            &display::display_model(a.effective_raw_dominant_model()),
                        );
                        let lb = super::widgets::usage_table::format_session_label(
                            &b.session_id,
                            &display::display_model(b.effective_raw_dominant_model()),
                        );
                        la.cmp(&lb)
                    }
                    SortColumn::Date => a.date.cmp(&b.date),
                    SortColumn::Api => api_provider_label(a.effective_raw_dominant_model())
                        .cmp(api_provider_label(b.effective_raw_dominant_model())),
                    SortColumn::Client => a.client.cmp(&b.client),
                    SortColumn::Requests => a.request_count.cmp(&b.request_count),
                    SortColumn::Input => folded_in(a).cmp(&folded_in(b)),
                    SortColumn::Output => folded_out(a).cmp(&folded_out(b)),
                    SortColumn::CacheRead => a.cache_read_tokens.cmp(&b.cache_read_tokens),
                    SortColumn::CacheWrite => a.cache_creation_tokens.cmp(&b.cache_creation_tokens),
                    SortColumn::Thinking => a.thinking_tokens.cmp(&b.thinking_tokens),
                    SortColumn::Total => a.total_tokens.cmp(&b.total_tokens),
                    SortColumn::Share => {
                        if no_cost {
                            a.total_tokens.cmp(&b.total_tokens)
                        } else {
                            a.cost.total_cmp(&b.cost)
                        }
                    }
                    SortColumn::Cost | SortColumn::Delta => a.cost.total_cmp(&b.cost),
                    SortColumn::CacheHit | SortColumn::AvgPerReq => unreachable!(),
                };
                if desc {
                    ord.reverse()
                } else {
                    ord
                }
            }
        };
        primary
            .then_with(|| b.cost.total_cmp(&a.cost))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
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

fn model_sort_delta(
    mu: &ModelUsage,
    group_by: GroupBy,
    no_cost: bool,
    prev_costs: &HashMap<String, f64>,
    prev_tokens: &HashMap<String, u64>,
) -> f64 {
    let key = model_compare_key(mu, group_by);
    let pct = if no_cost {
        let prev = prev_tokens.get(&key).copied().unwrap_or(0);
        compute_tokens_delta_pct(mu.total_tokens(), prev)
    } else {
        let prev = prev_costs.get(&key).copied().unwrap_or(0.0);
        compute_cost_delta_pct(mu.cost_usd, prev)
    };
    match pct {
        Some(v) => v,
        None => {
            if (no_cost && mu.total_tokens() > 0) || (!no_cost && mu.cost_usd > 1e-9) {
                f64::MAX
            } else {
                f64::MIN
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sort_models_by(
    models: &mut [ModelUsage],
    col: SortColumn,
    desc: bool,
    group_by: GroupBy,
    no_cost: bool,
    (fold_cache_read, fold_cache_write, fold_thinking): (bool, bool, bool),
    prev_costs: &HashMap<String, f64>,
    prev_tokens: &HashMap<String, u64>,
) {
    let folded_in = |m: &ModelUsage| {
        m.input_tokens
            .saturating_add(if fold_cache_read {
                m.cache_read_tokens
            } else {
                0
            })
            .saturating_add(if fold_cache_write {
                m.cache_creation_tokens
            } else {
                0
            })
    };
    let folded_out = |m: &ModelUsage| {
        m.output_tokens
            .saturating_add(if fold_thinking { m.thinking_tokens } else { 0 })
    };
    let avg_req = |m: &ModelUsage| -> Option<f64> {
        if m.request_count == 0 {
            None
        } else if no_cost {
            Some(m.total_tokens() as f64 / m.request_count as f64)
        } else {
            Some(m.cost_usd / m.request_count as f64)
        }
    };
    models.sort_by(|a, b| {
        let primary = match col {
            SortColumn::CacheHit => cmp_opt_f64_none_last(
                crate::render::helpers::cache_hit_pct(
                    a.input_tokens,
                    a.cache_read_tokens,
                    a.cache_creation_tokens,
                ),
                crate::render::helpers::cache_hit_pct(
                    b.input_tokens,
                    b.cache_read_tokens,
                    b.cache_creation_tokens,
                ),
                desc,
            ),
            SortColumn::AvgPerReq => cmp_opt_f64_none_last(avg_req(a), avg_req(b), desc),
            other => {
                let ord = match other {
                    SortColumn::Name => {
                        if group_by == GroupBy::Client {
                            display::display_client(&a.provider)
                                .cmp(&display::display_client(&b.provider))
                        } else {
                            display::display_model(&a.model).cmp(&display::display_model(&b.model))
                        }
                    }
                    SortColumn::Api => api_provider_label(a.effective_raw_model())
                        .cmp(api_provider_label(b.effective_raw_model())),
                    SortColumn::Client => display::display_client(&a.provider)
                        .cmp(&display::display_client(&b.provider)),
                    SortColumn::Requests => a.request_count.cmp(&b.request_count),
                    SortColumn::Input => folded_in(a).cmp(&folded_in(b)),
                    SortColumn::Output => folded_out(a).cmp(&folded_out(b)),
                    SortColumn::CacheRead => a.cache_read_tokens.cmp(&b.cache_read_tokens),
                    SortColumn::CacheWrite => a.cache_creation_tokens.cmp(&b.cache_creation_tokens),
                    SortColumn::Thinking => a.thinking_tokens.cmp(&b.thinking_tokens),
                    SortColumn::Total => a.total_tokens().cmp(&b.total_tokens()),
                    SortColumn::Share | SortColumn::Cost | SortColumn::Date => {
                        if no_cost {
                            a.total_tokens().cmp(&b.total_tokens())
                        } else {
                            a.cost_usd.total_cmp(&b.cost_usd)
                        }
                    }
                    SortColumn::Delta => {
                        let da = model_sort_delta(a, group_by, no_cost, prev_costs, prev_tokens);
                        let db = model_sort_delta(b, group_by, no_cost, prev_costs, prev_tokens);
                        da.total_cmp(&db)
                    }
                    SortColumn::CacheHit | SortColumn::AvgPerReq => unreachable!(),
                };
                if desc {
                    ord.reverse()
                } else {
                    ord
                }
            }
        };
        primary
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.provider.cmp(&b.provider))
    });
}

// ── Data loading ──────────────────────────────────────────────────────────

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

#[cfg(test)]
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
        let mut app = Self::empty_state(&config, scope, false);
        app.cache_enabled = false;
        app.dirty = false;
        app.cached_records = records;
        app.initial_load_done = true;
        app.rebuild_provider_options();
        app.recompute_cards();
        app.recompute_detail();
        app
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::widgets::budget_bar;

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
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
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
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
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
                session_id: None,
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
        let layout = dashboard::dashboard_layout_for_app(area, &app);
        let header_y = layout.usage_table.y + 1;
        let row0_y = layout.usage_table.y + 2;

        let header_click = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 10,
            row: header_y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert_eq!(app.sort_column, SortColumn::Cost);
        assert!(app.handle_event(&Event::Mouse(header_click), area));
        assert_eq!(app.sort_column, SortColumn::Name);
        assert!(!app.sort_descending);
        assert_eq!(app.sort_order, SortOrder::NameAsc);
        // Clicking the same active column header flips sort direction.
        assert!(app.handle_event(&Event::Mouse(header_click), area));
        assert_eq!(app.sort_column, SortColumn::Name);
        assert!(app.sort_descending);

        // First click on row 0 selects row 0.
        let row0_click = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 10,
            row: row0_y,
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
                session_id: None,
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
        assert!(heatmap_80.contains("Enter filter day"));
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
        assert!(heatmap_rendered.contains("24×7 Profile (inline / full)"));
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
            cache_creation_1h_tokens: 0,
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
        assert_eq!(app.provider_filter_badge().as_deref(), Some("clients:1/2"));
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
        assert_eq!(app.provider_filter_badge().as_deref(), Some("clients:0/2"));
        assert!(app.all_providers_disabled());
        assert!((app.cards[0].cost - 0.0).abs() < 1e-9);
        assert!(!app.burn_rate.is_active());

        // Move down & re-enable codex, then close with Esc
        assert!(app.handle_key(key_event(KeyCode::Char('j'))));
        assert_eq!(app.provider_filter_state.selected, 1);
        assert!(app.handle_key(key_event(KeyCode::Enter)));
        assert_eq!(app.provider_filter_badge().as_deref(), Some("clients:1/2"));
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
        assert!(dashboard_txt.contains("clients"), "{dashboard_txt}");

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
            help_txt.contains("Filter clients (multi-select)"),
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
        assert_eq!(app.provider_filter_badge().as_deref(), Some("clients:2/3"));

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

        // 1) 80x24 header, Active Filter Strip & status bar: active filters consolidated in Filter Strip cleanly without duplicating in header or status bar.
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
        assert!(!first_line.contains("clients:1/2"), "header: {first_line}");
        assert!(
            !last_line.contains("clients:1/2")
                && !last_line.contains("cmp")
                && !last_line.contains("2026-12-01..12-15"),
            "status bar must not duplicate Filter Strip chips: {last_line}"
        );
        assert!(rendered_80x24.contains("clients:1/2"), "{rendered_80x24}");
        assert!(rendered_80x24.contains("compare ×"), "{rendered_80x24}");
        assert!(
            rendered_80x24.contains("2026-12-01..12-15 ×"),
            "{rendered_80x24}"
        );
        assert!(rendered_80x24.contains("[Clear all]"), "{rendered_80x24}");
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

    #[test]
    fn end_to_end_mouse_workflows_other_api_sort_modals_and_fullscreen() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Utc::now();
        let records = vec![
            record_at(now, "opencode", "my-custom-local", 40_000, 3.0, "s-other"),
            record_at(
                now,
                "opencode",
                "another-provider-model",
                10_000,
                1.0,
                "s-another",
            ),
            record_at(
                now,
                "claude-code",
                "claude-sonnet-4-6",
                25_000,
                5.0,
                "s-claude",
            ),
        ];
        let mut cfg = Config::default();
        cfg.budget.daily = Some(25.0);
        let mut app = App::from_records_for_test(cfg, Scope::Today, records);
        let area = Rect::new(0, 0, 140, 42);
        app.sync_table_viewport(area);

        // 1) "Other" API filter matches unmapped models strictly (not "another-*") & respects GroupBy::Client.
        assert_eq!(app.detail_models.len(), 3);
        assert!(app.apply_api_filter("Other"));
        assert_eq!(app.api_filter.as_deref(), Some("Other"));
        // Both unmapped custom models map to "Other", while claude-sonnet-4-6 (Anthropic) is excluded.
        assert!(app.detail_models.iter().all(|m| {
            crate::tui::widgets::api_provider_label(m.effective_raw_model()) == "Other"
        }));
        assert_eq!(app.detail_models.len(), 2);
        // Typing text filter `/other` respects GroupBy::Client (does not leak empty-model Client rows unless matching)
        assert!(app.apply_api_filter("Other")); // clears
        assert!(app.api_filter.is_none());

        // 2) Clicking Budget Bar opens Settings directly on BudgetDaily.
        let layout = dashboard::dashboard_layout_for_app(area, &app);
        let bar = layout.budget_bar.expect("budget bar");
        let click_bar = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: bar.x + 4,
            row: bar.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(app.handle_event(&Event::Mouse(click_bar), area));
        assert!(app.show_settings);
        assert_eq!(
            app.settings_state.current_field(),
            SettingField::BudgetDaily
        );

        // Hovering inside Settings NEVER jumps scroll_offset or changes selected!
        let prev_scroll = app.settings_state.scroll_offset;
        let prev_sel = app.settings_state.selected;
        let hover_top = MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column: 45,
            row: 12,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        let _ = app.handle_event(&Event::Mouse(hover_top), area);
        assert_eq!(app.settings_state.scroll_offset, prev_scroll);
        assert_eq!(app.settings_state.selected, prev_sel);
        assert!(app.handle_key(key_event(KeyCode::Esc)));
        assert!(!app.show_settings);

        // 3) Clicking Help [×] opens & closes cleanly, and sample spike chart uses sample_anchor.
        assert!(app.handle_key(key_event(KeyCode::Char('?'))));
        assert!(app.show_help);
        let help_popup = crate::tui::views::help::popup_rect(area);
        let click_help_close = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: help_popup.x + help_popup.width - 4,
            row: help_popup.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(app.handle_event(&Event::Mouse(click_help_close), area));
        assert!(!app.show_help);

        // 4) Column header click sorts by Total and flips direction, then drill & click [← Back].
        let table_header_row = layout.usage_table.y + 1;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(area.width, area.height))
                .unwrap();
        terminal.draw(|f| dashboard::render(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let hdr: String = (0..area.width)
            .map(|x| buf[(x, table_header_row)].symbol())
            .collect();
        let total_col = u16::try_from(hdr[..hdr.find("Total").unwrap()].chars().count()).unwrap();
        let click_total = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: total_col,
            row: table_header_row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(app.handle_event(&Event::Mouse(click_total), area));
        assert_eq!(app.sort_column, SortColumn::Total);
        assert!(app.sort_descending);
        assert!(app.detail_models[0].total_tokens() >= app.detail_models[1].total_tokens());
        assert!(app.handle_event(&Event::Mouse(click_total), area));
        assert!(!app.sort_descending);
        assert!(app.detail_models[0].total_tokens() <= app.detail_models[1].total_tokens());

        // Drill into row 0, then click rendered [← Back] pill.
        let click_row0 = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: layout.usage_table.x + 4,
            row: layout.usage_table.y + 2,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(app.handle_event(&Event::Mouse(click_row0), area));
        assert!(app.handle_event(&Event::Mouse(click_row0), area));
        assert!(app.drill_breadcrumb.is_some());
        terminal.draw(|f| dashboard::render(f, &app)).unwrap();
        let buf2 = terminal.backend().buffer();
        let top_tbl: String = (0..area.width)
            .map(|x| buf2[(x, layout.usage_table.y)].symbol())
            .collect();
        let back_col = u16::try_from(top_tbl[..top_tbl.find("[← Back]").unwrap()].chars().count())
            .unwrap()
            + 2;
        let click_back = MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: back_col,
            row: layout.usage_table.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(app.handle_event(&Event::Mouse(click_back), area));
        assert!(app.drill_breadcrumb.is_none());

        // 5) Fullscreen navigation & sample_anchor parity.
        use chrono::TimeZone;
        let fixed = Utc.with_ymd_and_hms(2026, 7, 15, 14, 0, 0).unwrap();
        let mut anchored = App::new_sample_at(&Config::default(), Scope::Month, fixed);
        anchored.recompute_spike_chart();
        let series = anchored.spike_data.expect("spike data");
        assert_eq!(
            series.start.date_naive(),
            NaiveDate::from_ymd_opt(2026, 7, 15).unwrap()
        );
    }

    #[test]
    fn apply_saved_config_updates_active_display_currency() {
        let _guard = super::super::theme::TEST_THEME_LOCK.lock().unwrap();
        let initial = Config::default();
        let mut app = App::new_sample(&initial, Scope::Today);
        assert_eq!(crate::currency::active_code(), "USD");

        let old = app.config.clone();
        app.settings_state.draft.display_currency = "EUR".to_string();
        app.settings_state.draft.fx_rate = Some(0.9);
        app.dirty = false;
        app.apply_saved_config(&old, false);

        assert_eq!(crate::currency::active_code(), "EUR");
        assert_eq!(crate::currency::active_symbol(), "€");
        assert!((crate::currency::active_rate() - 0.9).abs() < f64::EPSILON);
        assert_eq!(crate::currency::format_cost_active(10.0), "€9.00");
        assert!(app.dirty);

        crate::currency::reset_to_usd();
    }

    #[test]
    fn command_bar_handles_typing_completion_history_and_commands() {
        let _guard = super::super::theme::TEST_THEME_LOCK.lock().unwrap();
        let mut app = App::new_sample(&Config::default(), Scope::Today);
        let area = Rect::new(0, 0, 120, 32);

        // `:` opens raw command bar without hotkey normalization, Tab completes.
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char(':'))));
        assert!(app.command_active);
        for ch in "them".chars() {
            assert!(app.handle_key(KeyEvent::from(KeyCode::Char(ch))));
        }
        assert!(app.handle_key(KeyEvent::from(KeyCode::Tab)));
        assert_eq!(app.command_text, "theme");
        assert!(app.handle_key(KeyEvent::from(KeyCode::Tab)));
        assert_eq!(app.command_text, "theme dark");
        assert!(app.handle_key(KeyEvent::from(KeyCode::Tab)));
        assert_eq!(app.command_text, "theme light");
        assert!(app.handle_key(KeyEvent::from(KeyCode::Enter)));
        assert!(!app.command_active);
        assert_eq!(app.config.theme, crate::config::TuiTheme::Light);

        // History recall via Up/Down inside `:` mode.
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char(':'))));
        assert!(app.handle_key(KeyEvent::from(KeyCode::Up)));
        assert_eq!(app.command_text, "theme light");
        assert!(app.handle_key(KeyEvent::from(KeyCode::Esc)));
        assert!(!app.command_active);
        assert!(app.command_text.is_empty());

        // `:currency EUR 0.91` updates active display currency cleanly.
        assert!(app.handle_key(KeyEvent::from(KeyCode::Char(':'))));
        for ch in "currency EUR 0.91".chars() {
            assert!(app.handle_key(KeyEvent::from(KeyCode::Char(ch))));
        }
        assert!(app.handle_key(KeyEvent::from(KeyCode::Enter)));
        assert_eq!(crate::currency::active_code(), "EUR");
        assert_eq!(crate::currency::format_cost_active(10.0), "€9.10");

        // `:scope week`, `:view heatmap`, and `:` from fullscreen work smoothly.
        app.execute_command(ParsedCommand::Scope(Scope::Week));
        assert_eq!(app.scope, Scope::Week);
        app.execute_command(ParsedCommand::View(ViewTarget::Heatmap));
        assert_eq!(app.fullscreen, FullscreenView::Heatmap);
        assert!(app.handle_key_in(KeyEvent::from(KeyCode::Char(':')), area));
        assert!(app.command_active);
        assert!(app.handle_key_in(KeyEvent::from(KeyCode::Esc), area));

        // `:doctor` and `:restart` queue clean ExternalActions; `:q` quits.
        app.execute_command(ParsedCommand::Doctor);
        assert!(matches!(
            app.take_pending_external_action(),
            Some(ExternalAction::RunCliSubcommand(ref a)) if a.first().map(String::as_str) == Some("doctor")
        ));
        app.execute_command(ParsedCommand::ShowQuotaTab);
        assert_eq!(app.focused_pane, Some(crate::config::BentoPane::Quota));
        app.execute_command(ParsedCommand::FocusPane(crate::config::BentoPane::Pace));
        assert_eq!(app.focused_pane, Some(crate::config::BentoPane::Pace));
        app.execute_command(ParsedCommand::LayoutStackAll);
        assert!(app
            .config
            .bento
            .layout
            .iter()
            .all(|s| s.span == crate::config::PaneSpan::Full));
        let wide_area = Rect::new(0, 0, 180, 60);
        let stacked_layout = dashboard::dashboard_layout_for_app(wide_area, &app);
        // Forced Full stacking places Quota and Breakdown full-width, not side-by-side.
        let q_rect = stacked_layout.bento_quota.expect("stacked quota pane");
        assert_eq!(q_rect.width, wide_area.width);
        app.execute_command(ParsedCommand::LayoutReset);
        assert!(app.config.bento.layout.is_empty());
        // Tab / Shift+Tab cycle focus across visible panes cleanly.
        assert!(app.handle_key_in(KeyEvent::from(KeyCode::Tab), wide_area));
        let first_focus = app.focused_pane;
        assert!(first_focus.is_some());
        assert!(app.handle_key_in(KeyEvent::from(KeyCode::Tab), wide_area));
        assert_ne!(app.focused_pane, first_focus);
        assert!(app.handle_key_in(KeyEvent::from(KeyCode::BackTab), wide_area));
        assert_eq!(app.focused_pane, first_focus);
        app.execute_command(ParsedCommand::QuotaLogin {
            provider: Some(crate::quota::QuotaAuthProvider::Antigravity),
            no_browser: true,
        });
        assert!(matches!(
            app.take_pending_external_action(),
            Some(ExternalAction::RunCliSubcommand(ref a))
                if a == &vec![
                    "quota".to_string(),
                    "login".to_string(),
                    "antigravity".to_string(),
                    "--no-browser".to_string()
                ]
        ));
        app.execute_command(ParsedCommand::QuotaStatus);
        assert!(matches!(
            app.take_pending_external_action(),
            Some(ExternalAction::RunCliSubcommand(ref a))
                if a == &vec!["quota".to_string(), "status".to_string()]
        ));
        app.handle_bento_click(BentoClick::OpenQuotaLogin(Some(
            crate::quota::QuotaAuthProvider::Antigravity,
        )));
        assert!(app.command_active);
        assert_eq!(app.command_text, "login antigravity");
        assert!(app.handle_key_in(KeyEvent::from(KeyCode::Esc), area));
        app.execute_command(ParsedCommand::Restart);
        assert!(matches!(
            app.take_pending_external_action(),
            Some(ExternalAction::Restart)
        ));
        app.execute_command(ParsedCommand::Quit);
        assert!(app.should_quit);

        crate::currency::reset_to_usd();
        super::super::theme::set_theme(crate::config::TuiTheme::Dark);
    }

    #[test]
    fn update_check_events_header_click_and_update_commands_behave_cleanly() {
        let _guard = super::super::theme::TEST_THEME_LOCK.lock().unwrap();
        let mut app = App::new_sample(&Config::default(), Scope::Today);
        let area = Rect::new(0, 0, 120, 32);

        // Silent background failure must not emit warning toast.
        assert!(!app.handle_event(
            &Event::UpdateCheckFinished {
                result: Err("timeout".to_string()),
                explicit: false,
            },
            area
        ));
        assert!(app.active_warning().is_none());

        // Background check with new release populates header badge without noisy toast.
        let info = UpdateCheckInfo {
            current_version: "0.10.0".to_string(),
            latest_version: "0.11.0".to_string(),
            update_available: true,
            install_method: crate::update::InstallMethod::Cargo,
            release_url: "https://example.invalid/v0.11.0".to_string(),
        };
        assert!(app.handle_event(
            &Event::UpdateCheckFinished {
                result: Ok(info.clone()),
                explicit: false,
            },
            area
        ));
        assert_eq!(app.available_update, Some(info));
        assert!(!app.update_dismissed);
        assert!(app.active_notice().is_none());

        // Clicking HeaderAction::OpenUpdate prefills `:update` cleanly.
        assert!(app.handle_header_action(HeaderAction::OpenUpdate));
        assert!(app.command_active);
        assert_eq!(app.command_text, "update");
        assert!(app.handle_key_in(KeyEvent::from(KeyCode::Esc), area));

        // `:update check` queues explicit refresh; `:update dismiss` hides banner; `:update` queues RunUpdate.
        app.execute_command(ParsedCommand::UpdateCheck);
        assert!(app.take_pending_update_check());
        app.execute_command(ParsedCommand::UpdateDismiss);
        assert!(app.update_dismissed);
        app.execute_command(ParsedCommand::UpdateApply {
            version: None,
            prerelease: false,
            force: false,
        });
        assert!(matches!(
            app.take_pending_external_action(),
            Some(ExternalAction::RunUpdate(_))
        ));

        // Explicit check error surfaces warning toast cleanly.
        assert!(app.handle_event(
            &Event::UpdateCheckFinished {
                result: Err("offline".to_string()),
                explicit: true,
            },
            area
        ));
        assert!(app
            .active_warning()
            .is_some_and(|w| w.contains("Update check failed")));
    }

    #[test]
    fn wave1_history_accordion_session_drill_and_breadcrumbs() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = Config::default();
        let mut app = App::new_sample(&cfg, Scope::Month);

        // 1) History accordion collapse/expand via Space, H, and chevron click.
        app.switch_table_tab(TableTab::History);
        let expanded_rows = app.selectable_row_count();
        assert!(expanded_rows > app.history_summaries.len());

        // Collapse first period with Space on row 0.
        app.selected_row = Some(0);
        let p0_models = app.history_summaries[0].models.len();
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::Char(' '))));
        assert_eq!(app.selectable_row_count(), expanded_rows - p0_models);
        // Pressing Space again expands it back.
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::Char(' '))));
        assert_eq!(app.selectable_row_count(), expanded_rows);

        // 'H' folds all periods down to 1 row per period; second 'H' expands all.
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::Char('H'))));
        assert_eq!(app.selectable_row_count(), app.history_summaries.len());
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::Char('H'))));
        assert_eq!(app.selectable_row_count(), expanded_rows);

        // Chevron click on row 0 toggles collapse.
        let area = Rect::new(0, 0, 120, 40);
        let layout = dashboard::dashboard_layout_for_app(area, &app);
        let chev_date = crate::tui::widgets::usage_table::history_chevron_at(
            layout.usage_table,
            &app,
            layout.usage_table.x + 1,
            layout.usage_table.y + 2,
        )
        .expect("chevron hit");
        assert_eq!(chev_date, app.history_summaries[0].date);
        assert!(app.toggle_history_period_collapse(chev_date));
        assert!(app.collapsed_history_periods.contains(&chev_date));

        // 2) Multi-level drill from Sessions -> per-model breakdown, then clickable breadcrumb pop.
        app.switch_table_tab(TableTab::Models);
        app.selected_row = Some(0);
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::Enter)));
        assert!(app.show_sessions);
        assert!(app.can_drill_selected());

        app.selected_row = Some(0);
        let sess_id = app.detail_sessions[0].session_id.clone();
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::Enter)));
        assert!(!app.show_sessions);
        assert!(!app.can_drill_selected());
        assert_eq!(
            app.drill_target
                .as_ref()
                .and_then(|t| t.session_id.as_deref()),
            Some(sess_id.as_str())
        );
        assert!(!app.detail_models.is_empty());

        // Clicking breadcrumb depth 0 pops all the way back to root Models view.
        assert!(app.pop_drill_to(0));
        assert!(app.drill_breadcrumb.is_none());
        assert!(!app.show_sessions);
        assert!(app.can_drill_selected());
    }

    #[test]
    fn wave1_live_filter_fast_nav_and_sorting_fixes() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let today = timestamp::today_in(TimezoneMode::Utc);
        let now_ts = today.and_hms_opt(12, 0, 0).unwrap().and_utc();

        // --no-cost starts sorted by Total descending instead of Cost.
        let no_cost_cfg = Config {
            no_cost: true,
            timezone: TimezoneMode::Utc,
            ..Default::default()
        };
        let app_nc = App::from_records_for_test(
            no_cost_cfg,
            Scope::Today,
            vec![record_at(
                now_ts,
                "claude-code",
                "claude-sonnet-4-6",
                100,
                0.0,
                "s",
            )],
        );
        assert_eq!(app_nc.sort_column, SortColumn::Total);

        // Build custom records testing display name sort, folded Input sort, CacheHit `--` vs `0%`,
        // Sessions real Reqs & Date sort, and custom_range fixes.
        let mut r_gpt = record_at(now_ts, "codex", "gpt-5", 500, 0.50, "s-gpt");
        r_gpt.cache_read_tokens = 100;
        let mut r_opus_old = record_at(
            now_ts - Duration::days(3),
            "claude-code",
            "claude-opus-4-6",
            10,
            0.10,
            "s-opus",
        );
        r_opus_old.cache_read_tokens = 50_000;

        let mut r_unprompted =
            record_at(now_ts, "opencode", "gemini-2.5-flash", 0, 0.01, "s-empty");
        r_unprompted.output_tokens = 100;
        r_unprompted.input_tokens = 0;

        let mut r_zero_cache =
            record_at(now_ts, "opencode", "gemini-2.5-pro", 1_000, 0.20, "s-zero");
        r_zero_cache.cache_read_tokens = 0;

        let cfg = Config {
            timezone: TimezoneMode::Utc,
            ..Default::default()
        };
        let mut app = App::from_records_for_test(
            cfg,
            Scope::AllTime,
            vec![r_gpt, r_opus_old, r_unprompted, r_zero_cache],
        );

        // Sort Name asc compares displayed model names: gemini-2.5-flash < gemini-2.5-pro < gpt-5 < opus-4-6.
        assert!(app.sort_by_column(SortColumn::Name));
        let names: Vec<String> = app
            .detail_models
            .iter()
            .map(|m| display::display_model(&m.model))
            .collect();
        assert_eq!(
            names,
            vec!["gemini-2.5-flash", "gemini-2.5-pro", "gpt-5", "opus-4-6"]
        );

        // CacheHit asc puts 0.0% BEFORE `--` (zero prompt tokens always sink to bottom!).
        assert!(app.sort_by_column(SortColumn::CacheHit));
        assert!(app.sort_by_column(SortColumn::CacheHit)); // flip to asc
        assert_eq!(
            display::display_model(&app.detail_models[0].model),
            "gemini-2.5-pro"
        );
        assert_eq!(
            display::display_model(&app.detail_models.last().unwrap().model),
            "gemini-2.5-flash"
        );

        // Folded Input sort (width 80 Bento: C.Read/C.Write folded into Input) ranks opus-4-6 (50k+10) #1!
        app.terminal_area = Rect::new(0, 0, 120, 30);
        assert!(app.sort_by_column(SortColumn::Input));
        assert_eq!(
            display::display_model(&app.detail_models[0].model),
            "opus-4-6"
        );

        // Live `/` filter updates applied_filter on keystrokes and Esc restores prior filter!
        app.applied_filter = "gemini".to_string();
        app.recompute_detail();
        assert_eq!(app.detail_models.len(), 2);
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::Char('/'))));
        for _ in 0..6 {
            assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::Backspace)));
        }
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::Char('g'))));
        assert_eq!(app.applied_filter, "g");
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::Esc)));
        assert_eq!(app.applied_filter, "gemini");
        assert_eq!(app.detail_models.len(), 2);
        app.applied_filter.clear();
        app.recompute_detail();

        // Fast keyboard navigation: Home / End / PageDown / PageUp.
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::Home)));
        assert_eq!(app.selected_row, Some(0));
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::End)));
        assert_eq!(app.selected_row, Some(app.selectable_row_count() - 1));
        assert!(app.handle_key_for_test(KeyEvent::from(KeyCode::PageUp)));
        assert_eq!(app.selected_row, Some(0));

        // History is_weekly under Today scope + 30d custom_range uses history_uses_weekly() == true!
        app.switch_table_tab(TableTab::History);
        app.select_scope(Scope::Today);
        app.switch_table_tab(TableTab::History);
        app.apply_custom_range(CustomDateRange {
            since: today - Duration::days(29),
            until: today,
            all_time: false,
            label: "Last 30 Days".to_string(),
            preset: Some(DatePreset::Last30Days),
        });
        assert!(app.history_uses_weekly());
        app.selected_row = Some(0);
        assert!(app.drill_selected());
        assert!(app.drill_period.as_ref().is_some_and(|p| p.is_weekly));
        // Compare mode Δ% is hidden when drilled into a period.
        app.show_compare = true;
        app.recompute_detail();
        assert!(app.detail_prev_total_cost.is_none());

        // Switching to Sessions shows real Reqs and respects Date sort + custom_range even on AllTime.
        app.select_scope(Scope::AllTime);
        app.switch_table_tab(TableTab::Sessions);
        assert!(app.detail_total_requests >= 4);
        assert!(app.sort_by_column(SortColumn::Date));
        assert!(app.detail_sessions[0].date >= app.detail_sessions.last().unwrap().date);

        let today_str = today.format("%Y-%m-%d").to_string();
        app.apply_custom_range(date_range::validate_custom_dates(&today_str, &today_str).unwrap());
        assert!(!app.detail_sessions.iter().any(|s| s.session_id == "s-opus"));
    }

    #[test]
    fn wave2_right_click_scroll_resize_and_budget_fallback_work() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let records: Vec<Record> = (0..10_u32)
            .map(|i| Record {
                timestamp: Utc::now(),
                provider: std::borrow::Cow::Borrowed("claude-code"),
                model: Some(format!("claude-sonnet-4-{i}")),
                input_tokens: 1_000,
                output_tokens: 200,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(1.0 + f64::from(i)),
                message_id: None,
                request_id: None,
                session_id: Some(format!("wave2-sess-{i:02}")),
            })
            .collect();
        let mut cfg = Config::default();
        cfg.budget.daily = Some(15.0);
        cfg.budget.weekly = None;
        cfg.budget.monthly = None;
        let mut app = App::from_records_for_test(cfg, Scope::Month, records);
        let area = Rect::new(0, 0, 140, 34);
        let layout = dashboard::dashboard_layout_for_app(area, &app);

        // Event::Resize clears stale pointer hover.
        app.hovered = Some(HoverTarget::BudgetBar);
        assert!(app.handle_event(&Event::Resize(100, 30), Rect::new(0, 0, 100, 30)));
        assert_eq!(app.hovered, None);

        // Wheel scroll inside Top Sessions shifts top_sessions_scroll cleanly.
        app.bottom_right_mode = bento::BottomRightMode::Sessions;
        let br = layout
            .bento_bottom_right
            .expect("bottom-right tile at 140x34");
        let scroll_ev = |kind, column, row| {
            Event::Mouse(crossterm::event::MouseEvent {
                kind,
                column,
                row,
                modifiers: crossterm::event::KeyModifiers::NONE,
            })
        };
        assert!(app.handle_event(
            &scroll_ev(
                crossterm::event::MouseEventKind::ScrollDown,
                br.x + 2,
                br.y + 2
            ),
            area,
        ));
        assert_eq!(app.top_sessions_scroll, 1);

        // Right-click unwinds Fullscreen -> Breakdown filter -> UsageTable selection in order.
        app.fullscreen = FullscreenView::Heatmap;
        app.breakdown_mode = bento::BreakdownMode::ApiProviders;
        app.api_filter = Some("anthropic".to_string());
        app.selected_row = Some(0);
        let rclk = |col, row| {
            scroll_ev(
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Right),
                col,
                row,
            )
        };
        assert!(app.handle_event(&rclk(30, 10), area));
        assert_eq!(app.fullscreen, FullscreenView::None);
        assert!(app.api_filter.is_some());

        let bd = layout.bento_breakdown.expect("breakdown tile at 140x34");
        assert!(app.handle_event(&rclk(bd.x + 2, bd.y + 2), area));
        assert_eq!(app.api_filter, None);
        assert_eq!(app.selected_row, None);

        app.selected_row = Some(0);
        assert!(app.handle_event(
            &rclk(layout.usage_table.x + 4, layout.usage_table.y + 3),
            area
        ));
        assert_eq!(app.selected_row, None);

        // Budget bar click resolves active_budget_field via active_budget_scope fallback.
        app.select_scope(Scope::Today);
        let bbar = layout
            .budget_bar
            .expect("budget bar with daily budget configured");
        assert!(app.handle_event(
            &scroll_ev(
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                bbar.x + 4,
                bbar.y,
            ),
            area,
        ));
        assert!(app.show_settings);
        let today_budget_field = app.settings_state.selected;
        app.show_settings = false;

        app.select_scope(Scope::AllTime);
        assert!(app.handle_event(
            &scroll_ev(
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                bbar.x + 4,
                bbar.y,
            ),
            area,
        ));
        assert_eq!(app.settings_state.selected, today_budget_field);
    }

    #[test]
    fn wave2_modal_prev_enum_and_active_edit_commit_work() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let area = Rect::new(0, 0, 100, 34);
        let mut app = App::new_sample(&Config::default(), Scope::Month);
        app.show_settings = true;

        let theme_idx = SettingField::ALL
            .iter()
            .position(|&f| f == SettingField::Theme)
            .expect("Theme field");
        app.settings_state.selected = theme_idx;
        let expected_prev = app.settings_state.draft.theme.prev();
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Left)), area));
        assert_eq!(app.settings_state.draft.theme, expected_prev);

        // Active Settings numeric edit commits cleanly when clicking "s / Ctrl+S: Save".
        app.settings_state.selected = 0; // TickInterval
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Enter)), area));
        assert!(app.settings_state.editing);
        app.settings_state.edit_buffer = "120".to_string();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(area.width, area.height))
                .unwrap();
        terminal
            .draw(|f| crate::tui::views::settings::render(f, &app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let (save_x, save_y) = (0..area.height)
            .find_map(|y| {
                let row: String = (0..area.width).map(|x| buf[(x, y)].symbol()).collect();
                row.find("s / Ctrl+S: Save")
                    .map(|idx| (u16::try_from(row[..idx].chars().count()).unwrap() + 1, y))
            })
            .expect("rendered Save button");
        let lclk = |column, row| {
            Event::Mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column,
                row,
                modifiers: crossterm::event::KeyModifiers::NONE,
            })
        };
        assert!(app.handle_event(&lclk(save_x, save_y), area));
        assert!(!app.settings_state.editing);
        assert!(app.settings_state.confirming_save);
        assert_eq!(app.settings_state.draft.tick_interval, 120);

        // Invalid custom DateRange submit via ApplyCustom clears editing = false.
        app.show_settings = false;
        app.show_date_range = true;
        app.date_range_state.since_input = "not-a-date".to_string();
        app.date_range_state.editing = true;
        terminal
            .draw(|f| crate::tui::views::date_range::render(f, &app))
            .unwrap();
        let dbuf = terminal.backend().buffer();
        let (apply_x, apply_y) = (0..area.height)
            .find_map(|y| {
                let row: String = (0..area.width).map(|x| dbuf[(x, y)].symbol()).collect();
                row.find("Apply")
                    .map(|idx| (u16::try_from(row[..idx].chars().count()).unwrap() + 1, y))
            })
            .expect("rendered Apply custom row");
        assert!(app.handle_event(&lclk(apply_x, apply_y), area));
        assert!(app.show_date_range);
        assert!(!app.date_range_state.editing);
        assert!(app.date_range_state.validation().is_err());
    }

    #[test]
    fn wave3_safe_esc_hotkeys_modals_help_scroll_and_filter_strip_clear_all() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let area = Rect::new(0, 0, 100, 30);
        let mut app = App::new_sample(&Config::default(), Scope::Month);

        // Safe Esc ladder: drill -> text filter -> api filter -> custom range -> client filter -> selected row -> notice.
        app.selected_row = Some(0);
        assert!(app.drill_selected());
        assert!(app.show_sessions);
        app.applied_filter = "claude".to_string();
        app.api_filter = Some("Anthropic".to_string());
        app.custom_range = Some(DatePreset::ThisWeek.resolve(Utc::now().date_naive()));
        app.disabled_providers.insert("codex".to_string());

        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Esc)), area));
        assert!(app.applied_filter.is_empty());
        assert!(app.show_sessions);

        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Esc)), area));
        assert_eq!(app.api_filter, None);
        assert!(app.show_sessions);

        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Esc)), area));
        assert!(!app.show_sessions);
        app.selected_row = Some(0);

        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Esc)), area));
        assert!(app.custom_range.is_none());

        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Esc)), area));
        assert!(app.disabled_providers.is_empty());

        app.selected_row = Some(0);
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Esc)), area));
        assert_eq!(app.selected_row, None);

        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Esc)), area));
        assert!(!app.should_quit);
        assert_eq!(app.active_notice(), Some("Press q to quit"));

        // `q` quits immediately.
        assert!(!app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char('q'))), area));
        assert!(app.should_quit);
        app.should_quit = false;

        // `normalize_hotkey` inside Clients Filter ('о' -> 'j', 'з' -> 'p') & Date Range ('к' -> 'r', 'в' -> 'd').
        app.open_provider_filter_modal();
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char('о'))), area));
        assert_eq!(app.provider_filter_state.selected, 1);
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char('з'))), area));
        assert!(!app.show_provider_filter);

        app.apply_custom_range(DatePreset::ThisWeek.resolve(Utc::now().date_naive()));
        app.open_date_range_modal();
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char('к'))), area));
        assert!(app.custom_range.is_none());
        assert!(!app.show_date_range);

        // Settings discard confirmation & Ctrl+S save review.
        app.open_settings_at(None);
        app.settings_state.unsaved = true;
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Esc)), area));
        assert!(app.settings_state.confirming_discard);
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char('n'))), area));
        assert!(!app.settings_state.confirming_discard);
        assert!(app.show_settings);
        assert!(app.handle_event(
            &Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            area,
        ));
        assert!(app.settings_state.confirming_save);
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Esc)), area));
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Esc)), area));
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char('y'))), area));
        assert!(!app.show_settings);

        // Help scroll on short 80x14 terminal & Filter Strip `[Clear all]` click.
        let short = Rect::new(0, 0, 80, 14);
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char('?'))), short));
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char('j'))), short));
        assert_eq!(app.help_scroll, 1);
        assert!(app.handle_event(&Event::Key(KeyEvent::from(KeyCode::Char('?'))), short));
        assert!(!app.show_help);

        app.applied_filter = "sonnet".to_string();
        app.disabled_providers.insert("codex".to_string());
        app.api_filter = Some("Anthropic".to_string());
        app.show_compare = true;
        let layout = dashboard::dashboard_layout_for_app(area, &app);
        let strip = layout.filter_strip.expect("active filter strip");
        let lclk = |column, row| {
            Event::Mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column,
                row,
                modifiers: crossterm::event::KeyModifiers::NONE,
            })
        };
        assert!(app.handle_event(&lclk(strip.x + strip.width - 3, strip.y), area));
        assert!(app.applied_filter.is_empty());
        assert!(app.disabled_providers.is_empty());
        assert_eq!(app.api_filter, None);
        assert!(!app.show_compare);
    }
}
