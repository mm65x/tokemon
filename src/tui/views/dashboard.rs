use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::widgets::Block;
use ratatui::Frame;

use crate::config::{BentoPane, BentoPaneSlot, PaneSpan};
use crate::tui::app::{App, FullscreenView, HoverTarget};
use crate::tui::theme;
use crate::tui::views::{date_range, help, layout_editor, provider_filter, settings};
use crate::tui::widgets::{
    activity_profile,
    bento::{self, BentoClick, BentoTileId, BottomRightMode, BreakdownMode, InlineProfileMode},
    budget_bar, filter_strip, header, heatmap, spike_chart, status_bar, summary_cards,
    usage_table::{self, SortColumn, TableTab},
};

const BENTO_SIDEBAR_MIN_WIDTH: u16 = 110;
const BENTO_SIDEBAR_MIN_HEIGHT: u16 = 12;
const BENTO_DECK_MIN_BODY_HEIGHT: u16 = 22;
const NARROW_REFLOW_MIN_TERMINAL_HEIGHT: u16 = 32;
const NARROW_REFLOW_MIN_WIDTH: u16 = 56;
const NARROW_REFLOW_MIN_BODY_HEIGHT: u16 = 18;
const NARROW_TWO_UP_MIN_WIDTH: u16 = 76;
const INLINE_PROFILE_MIN_WIDTH: u16 = 58;
const INLINE_PROFILE_MIN_BODY_HEIGHT: u16 = 24;
const WIDE_AUTO_PROFILE_MIN_BODY_HEIGHT: u16 = 38;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BentoLayoutHints {
    pub bento_enabled: bool,
    pub filter_strip_visible: bool,
    pub inline_profile: InlineProfileMode,
    /// Stable data-row count (excluding header, TOTAL, and borders) used for content-aware height.
    pub table_rows_hint: u16,
    /// Number of rows currently in the Breakdown tile (clients or API providers).
    pub breakdown_items_hint: u16,
    /// Number of rows + status line currently in the standalone Quota tile.
    pub quota_items_hint: u16,
    /// Optional user-customized pane ordering, visibility, and row-stacking rules.
    pub custom_layout: Vec<BentoPaneSlot>,
}

impl BentoLayoutHints {
    #[must_use]
    const fn default_for(bento_enabled: bool) -> Self {
        Self {
            bento_enabled,
            filter_strip_visible: false,
            inline_profile: InlineProfileMode::Auto,
            table_rows_hint: 8,
            breakdown_items_hint: 4,
            quota_items_hint: 0,
            custom_layout: Vec::new(),
        }
    }

    #[must_use]
    fn from_app(app: &App) -> Self {
        let breakdown_items = match app.breakdown_mode {
            BreakdownMode::Clients => app.bento.clients.len(),
            BreakdownMode::ApiProviders => app.bento.api_providers.len(),
            BreakdownMode::Quota => 0,
        };
        let quota_items = crate::quota::rows(&app.quota, chrono::Utc::now()).len()
            + usize::from(!app.quota.errors.is_empty());
        Self {
            bento_enabled: app.bento_enabled,
            filter_strip_visible: filter_strip::has_active_filters(app),
            inline_profile: app.inline_profile_mode,
            table_rows_hint: u16::try_from(app.layout_table_row_hint()).unwrap_or(u16::MAX),
            breakdown_items_hint: u16::try_from(breakdown_items).unwrap_or(u16::MAX),
            quota_items_hint: u16::try_from(quota_items).unwrap_or(u16::MAX),
            custom_layout: app.config.bento.layout.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RightClickTarget {
    Fullscreen,
    Breakdown,
    UsageTable,
    InlineProfile,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FullscreenMouseAction {
    Heatmap(heatmap::HeatmapClick),
    HeatmapScroll { up: bool },
    Spike(spike_chart::SpikeClick),
    SpikeCycleMode { next: bool },
    Profile(activity_profile::ActivityProfileClick),
    ProfileScroll { up: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MouseAction {
    Header(header::HeaderAction),
    OpenBudgetSettings,
    SelectScope(crate::tui::app::Scope),
    TableBack,
    TableBreadcrumb(usize),
    SwitchTableTab(TableTab),
    SortColumn(SortColumn),
    ToggleHistoryPeriod(chrono::NaiveDate),
    ToggleHistoryFoldAll,
    CycleGroupBy,
    SelectRow(usize),
    ScrollUp,
    ScrollDown,
    Bento(BentoClick),
    BentoScroll { tile: BentoTileId, up: bool },
    RightClick(RightClickTarget),
    FilterStrip(filter_strip::FilterStripAction),
    StatusBar(status_bar::StatusBarAction),
    Fullscreen(FullscreenMouseAction),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DashboardLayout {
    header: Rect,
    summary_cards: Option<Rect>,
    pub budget_bar: Option<Rect>,
    pub filter_strip: Option<Rect>,
    pub usage_table: Rect,
    pub bento_cache_mix: Option<Rect>,
    pub bento_breakdown: Option<Rect>,
    pub bento_quota: Option<Rect>,
    pub bento_pace: Option<Rect>,
    pub bento_velocity: Option<Rect>,
    pub bento_bottom_right: Option<Rect>,
    pub bento_profile: Option<Rect>,
    status_bar: Rect,
}

/// Return the central content region rendered inside fullscreen views.
#[must_use]
pub(crate) fn fullscreen_content_area(area: Rect) -> Rect {
    Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(area)[1]
}

fn heatmap_active_cursor_is_filtered(content: Rect, app: &App, today: chrono::NaiveDate) -> bool {
    if app.heatmap_data.is_empty() {
        return false;
    }
    let (min_date, max_date) = heatmap::grid_bounds(content, today);
    let active_cursor = app
        .heatmap_selected_date
        .unwrap_or_else(|| heatmap::default_selected_date(&app.heatmap_data, today))
        .clamp(min_date, max_date);
    app.custom_range
        .as_ref()
        .is_some_and(|r| !r.all_time && r.since == active_cursor && r.until == active_cursor)
}

/// Render the complete dashboard view.
pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();

    // Fill the entire background
    let bg = Block::default().style(theme::text());
    frame.render_widget(bg, area);

    if app.fullscreen != FullscreenView::None {
        let layout = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(area);
        header::render(frame, layout[0], app);
        match app.fullscreen {
            FullscreenView::Heatmap => {
                let today = crate::timestamp::today_in(app.config.timezone);
                let hovered = match app.hovered {
                    Some(HoverTarget::FullscreenHeatmap(h)) => Some(h),
                    _ => None,
                };
                heatmap::render_interactive(
                    frame,
                    layout[1],
                    &app.heatmap_data,
                    today,
                    app.heatmap_selected_date,
                    app.config.no_cost,
                    heatmap_active_cursor_is_filtered(layout[1], app, today),
                    hovered,
                );
            }
            FullscreenView::SpikeChart => {
                let hovered = match app.hovered {
                    Some(HoverTarget::FullscreenSpike(s)) => Some(s),
                    _ => None,
                };
                let selected_date = app
                    .custom_range
                    .as_ref()
                    .filter(|r| !r.all_time && r.since == r.until)
                    .map(|r| r.since);
                spike_chart::render_interactive(
                    frame,
                    layout[1],
                    app.spike_data.as_ref(),
                    &app.bento,
                    app.spike_view_mode,
                    app.config.timezone,
                    app.config.no_cost,
                    selected_date,
                    app.spike_pinned_bucket,
                    hovered,
                );
            }
            FullscreenView::ActivityProfile => {
                let hovered = match app.hovered {
                    Some(HoverTarget::FullscreenProfile(p)) => Some(p),
                    _ => None,
                };
                activity_profile::render_interactive(
                    frame,
                    layout[1],
                    app.activity_profile.as_ref(),
                    app.config.no_cost,
                    app.api_filter.as_deref(),
                    app.profile_provider_scroll,
                    hovered,
                );
            }
            FullscreenView::None => {}
        }
        status_bar::render(frame, layout[2], app);

        render_modals(frame, app);
        return;
    }

    let active_budget = budget_bar::active_budget(app);
    let layout = dashboard_layout_with_hints(
        area,
        app.card_visibility.any_visible(),
        active_budget.is_some(),
        &BentoLayoutHints::from_app(app),
    );
    let profile_tab = can_fit_inline_profile(area, app).then_some(layout.bento_profile.is_some());
    let show_filter_strip = layout.filter_strip.is_some();

    // Header
    header::render_with_options(frame, layout.header, app, !show_filter_strip);

    // Summary cards (if space and at least one card is visible)
    if let Some(cards_area) = layout.summary_cards {
        summary_cards::render(frame, cards_area, app);
    }

    // Live budget progress gauge strip (if configured and terminal height permits)
    if let (Some(bar_area), Some(budget)) = (layout.budget_bar, active_budget) {
        let bar_hovered = matches!(app.hovered, Some(HoverTarget::BudgetBar));
        budget_bar::render_interactive(frame, bar_area, budget, bar_hovered);
    }

    // Active filter strip (when any filter or compare mode is active and height permits)
    if let Some(strip_area) = layout.filter_strip {
        filter_strip::render(frame, strip_area, app);
    }

    // Usage table
    usage_table::render_with_profile_tab(frame, layout.usage_table, app, profile_tab);

    // Adaptive multi-tile Bento panes (rendered automatically when window space permits)
    render_bento_tiles(frame, &layout, app);

    // Status bar
    status_bar::render_with_options(frame, layout.status_bar, app, !show_filter_strip);

    render_modals(frame, app);
}

impl DashboardLayout {
    /// Return the currently visible panes in natural focus/reading order.
    #[must_use]
    pub fn visible_panes(&self, custom_order: &[BentoPaneSlot]) -> Vec<BentoPane> {
        let present = |pane: BentoPane| match pane {
            BentoPane::UsageTable => self.usage_table.width > 0 && self.usage_table.height > 0,
            BentoPane::CacheMix => self.bento_cache_mix.is_some(),
            BentoPane::Breakdown => self.bento_breakdown.is_some(),
            BentoPane::Quota => self.bento_quota.is_some(),
            BentoPane::Pace => self.bento_pace.is_some(),
            BentoPane::Velocity => self.bento_velocity.is_some(),
            BentoPane::BottomRight => self.bento_bottom_right.is_some(),
            BentoPane::Profile => self.bento_profile.is_some(),
        };
        if !custom_order.is_empty() {
            return custom_order
                .iter()
                .map(|s| s.pane)
                .filter(|&p| present(p))
                .collect();
        }
        BentoPane::ALL.into_iter().filter(|&p| present(p)).collect()
    }
}

fn render_modals(frame: &mut Frame, app: &App) {
    if app.show_provider_filter
        || app.show_date_range
        || app.show_help
        || app.show_settings
        || app.show_layout_editor
    {
        theme::render_modal_scrim(frame, frame.area());
    }
    if app.show_provider_filter {
        provider_filter::render(frame, app);
    }
    if app.show_date_range {
        date_range::render(frame, app);
    }
    if app.show_help {
        help::render_with_hover_and_scroll(frame, app.help_close_hovered, app.help_scroll);
    }
    if app.show_settings {
        settings::render(frame, app);
    }
    if app.show_layout_editor {
        layout_editor::render(frame, &app.layout_editor_state);
    }
}

#[must_use]
const fn summary_card_height(terminal_height: u16, has_visible_cards: bool) -> u16 {
    if !has_visible_cards || terminal_height < 20 {
        0
    } else if terminal_height >= 36 {
        7
    } else if terminal_height >= 32 {
        6
    } else if terminal_height >= 22 {
        5
    } else {
        4
    }
}

#[must_use]
const fn can_use_narrow_reflow(area_height: u16, body: Rect) -> bool {
    body.height >= NARROW_REFLOW_MIN_BODY_HEIGHT
        && ((area_height >= NARROW_REFLOW_MIN_TERMINAL_HEIGHT
            && body.width >= NARROW_REFLOW_MIN_WIDTH)
            || (area_height >= 28 && body.width >= 90))
}

fn render_bento_tiles(frame: &mut Frame, layout: &DashboardLayout, app: &App) {
    let inline_profile_visible = layout.bento_profile.is_some();
    let pace_visible = layout.bento_pace.is_some();
    let complementary_clients =
        layout.bento_breakdown.is_some() && app.breakdown_mode == BreakdownMode::ApiProviders;
    if let Some(tile_area) = layout.bento_cache_mix {
        let hovered = matches!(app.hovered, Some(HoverTarget::CacheMixSegment(_)));
        bento::render_cache_mix(frame, tile_area, app, hovered);
    }
    if let Some(tile_area) = layout.bento_breakdown {
        let hovered = matches!(app.hovered, Some(HoverTarget::Tile(BentoTileId::Breakdown)));
        bento::render_breakdown(frame, tile_area, app, hovered);
    }
    if let Some(tile_area) = layout.bento_quota {
        let hovered = matches!(app.hovered, Some(HoverTarget::Tile(BentoTileId::Quota)));
        bento::render_quota_tile(frame, tile_area, app, hovered);
    }
    if let Some(tile_area) = layout.bento_pace {
        bento::render_pace_forecast_with_options(
            frame,
            tile_area,
            app,
            false,
            inline_profile_visible,
        );
    }
    if let Some(tile_area) = layout.bento_velocity {
        let hovered = matches!(app.hovered, Some(HoverTarget::Tile(BentoTileId::Velocity)));
        bento::render_velocity(frame, tile_area, app, hovered);
    }
    if let Some(tile_area) = layout.bento_bottom_right {
        let hovered = matches!(
            app.hovered,
            Some(HoverTarget::Tile(BentoTileId::BottomRight))
        );
        bento::render_bottom_right_with_options(
            frame,
            tile_area,
            app,
            hovered,
            inline_profile_visible,
        );
    }
    if let Some(tile_area) = layout.bento_profile {
        let hovered = matches!(app.hovered, Some(HoverTarget::Tile(BentoTileId::Profile)));
        bento::render_inline_profile_with_options(
            frame,
            tile_area,
            app,
            hovered,
            pace_visible,
            complementary_clients,
        );
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct BodySplit {
    usage_table: Rect,
    bento_cache_mix: Option<Rect>,
    bento_breakdown: Option<Rect>,
    bento_quota: Option<Rect>,
    bento_pace: Option<Rect>,
    bento_velocity: Option<Rect>,
    bento_bottom_right: Option<Rect>,
    bento_profile: Option<Rect>,
}

/// Return `true` when the current terminal window and Bento mode can embed the
/// inline 24×7 Activity Profile pane directly inside the main dashboard.
#[must_use]
pub(crate) fn can_fit_inline_profile(area: Rect, app: &App) -> bool {
    if !app.bento_enabled {
        return false;
    }
    let (_, _, _, _, body, _) = split_chrome(
        area,
        app.card_visibility.any_visible(),
        budget_bar::has_active_budget(app),
        filter_strip::has_active_filters(app),
    );
    let regime_allows =
        body.width >= BENTO_SIDEBAR_MIN_WIDTH || can_use_narrow_reflow(area.height, body);
    regime_allows
        && body.width >= INLINE_PROFILE_MIN_WIDTH
        && body.height >= INLINE_PROFILE_MIN_BODY_HEIGHT
}

/// Calculate the exact dynamic dashboard layout for the current `App` state.
#[must_use]
pub(crate) fn dashboard_layout_for_app(area: Rect, app: &App) -> DashboardLayout {
    dashboard_layout_with_hints(
        area,
        app.card_visibility.any_visible(),
        budget_bar::has_active_budget(app),
        &BentoLayoutHints::from_app(app),
    )
}

/// Calculate the dashboard regions used by both rendering and mouse hit-testing
/// (with adaptive multi-tile bento enabled by default).
#[cfg(test)]
#[must_use]
pub(crate) fn dashboard_layout(
    area: Rect,
    cards_visible: bool,
    budget_visible: bool,
) -> DashboardLayout {
    dashboard_layout_with_bento(area, cards_visible, budget_visible, true)
}

/// Calculate dashboard regions, optionally enabling adaptive multi-tile Bento panes
/// whenever the terminal has sufficient width and/or height.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub(crate) fn dashboard_layout_with_bento(
    area: Rect,
    cards_visible: bool,
    budget_visible: bool,
    bento_enabled: bool,
) -> DashboardLayout {
    dashboard_layout_with_hints(
        area,
        cards_visible,
        budget_visible,
        &BentoLayoutHints::default_for(bento_enabled),
    )
}

/// Calculate dashboard regions with content-aware dynamic 2D Bento reflow.
#[must_use]
pub(crate) fn dashboard_layout_with_hints(
    area: Rect,
    cards_visible: bool,
    budget_visible: bool,
    hints: &BentoLayoutHints,
) -> DashboardLayout {
    let (header, summary_cards, budget_bar_area, filter_strip_area, body, status_bar) =
        split_chrome(
            area,
            cards_visible,
            budget_visible,
            hints.filter_strip_visible,
        );

    let split = if !hints.bento_enabled {
        BodySplit {
            usage_table: body,
            ..BodySplit::default()
        }
    } else if !hints.custom_layout.is_empty() {
        layout_custom_body(body, hints)
    } else if body.width >= BENTO_SIDEBAR_MIN_WIDTH && body.height >= BENTO_SIDEBAR_MIN_HEIGHT {
        layout_wide_body(body, hints)
    } else if can_use_narrow_reflow(area.height, body) {
        layout_narrow_tall_body(body, hints)
    } else {
        BodySplit {
            usage_table: body,
            ..BodySplit::default()
        }
    };

    DashboardLayout {
        header,
        summary_cards,
        budget_bar: budget_bar_area,
        filter_strip: filter_strip_area,
        usage_table: split.usage_table,
        bento_cache_mix: split.bento_cache_mix,
        bento_breakdown: split.bento_breakdown,
        bento_quota: split.bento_quota,
        bento_pace: split.bento_pace,
        bento_velocity: split.bento_velocity,
        bento_bottom_right: split.bento_bottom_right,
        bento_profile: split.bento_profile,
        status_bar,
    }
}

fn split_chrome(
    area: Rect,
    cards_visible: bool,
    budget_visible: bool,
    filter_strip_visible: bool,
) -> (Rect, Option<Rect>, Option<Rect>, Option<Rect>, Rect, Rect) {
    let card_height = summary_card_height(area.height, cards_visible);
    let show_budget = budget_visible && area.height >= budget_bar::MIN_TERMINAL_HEIGHT;
    let show_filter_strip =
        filter_strip_visible && area.height >= filter_strip::MIN_TERMINAL_HEIGHT;
    let mut constraints = vec![Constraint::Length(1)];
    if card_height > 0 {
        constraints.push(Constraint::Length(card_height));
    }
    if show_budget {
        constraints.push(Constraint::Length(1));
    }
    if show_filter_strip {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Min(5));
    constraints.push(Constraint::Length(1));

    let areas = Layout::vertical(constraints).split(area);
    let mut index = 0;
    let header = areas[index];
    index += 1;
    let summary_cards = if card_height > 0 {
        let cards = areas[index];
        index += 1;
        Some(cards)
    } else {
        None
    };
    let budget_bar_area = if show_budget {
        let bar = areas[index];
        index += 1;
        Some(bar)
    } else {
        None
    };
    let filter_strip_area = if show_filter_strip {
        let strip = areas[index];
        index += 1;
        Some(strip)
    } else {
        None
    };
    let body = areas[index];
    let status_bar = areas[index + 1];
    (
        header,
        summary_cards,
        budget_bar_area,
        filter_strip_area,
        body,
        status_bar,
    )
}

fn layout_wide_body(body: Rect, hints: &BentoLayoutHints) -> BodySplit {
    let h = body.height;
    let show_profile = match hints.inline_profile {
        InlineProfileMode::Shown => h >= INLINE_PROFILE_MIN_BODY_HEIGHT,
        InlineProfileMode::Hidden => false,
        InlineProfileMode::Auto => h >= WIDE_AUTO_PROFILE_MIN_BODY_HEIGHT,
    };

    let table_natural = hints.table_rows_hint.saturating_add(4).clamp(10, 24);
    let breakdown_natural = hints.breakdown_items_hint.saturating_add(2).clamp(5, 10);
    let quota_natural = if hints.quota_items_hint > 0 {
        hints.quota_items_hint.saturating_add(2).clamp(5, 8)
    } else {
        0
    };
    let sidebar_natural = 12_u16
        .saturating_add(breakdown_natural)
        .saturating_add(quota_natural);
    let top_ideal = table_natural.max(sidebar_natural);

    let (top_h, deck_h, profile_h) = compute_wide_tier_heights(h, top_ideal, show_profile);

    let mut constraints = vec![Constraint::Length(top_h)];
    if deck_h > 0 {
        constraints.push(Constraint::Length(deck_h));
    }
    if profile_h > 0 {
        constraints.push(Constraint::Length(profile_h));
    }
    let tiers = Layout::vertical(constraints).split(body);
    let mut tier_idx = 0;
    let top_band = tiers[tier_idx];
    tier_idx += 1;
    let (bento_velocity, bento_bottom_right) = if deck_h > 0 {
        let deck_band = tiers[tier_idx];
        tier_idx += 1;
        let [vel_area, br_area] =
            Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                .areas(deck_band);
        (Some(vel_area), Some(br_area))
    } else {
        (None, None)
    };
    let bento_profile = if profile_h > 0 {
        Some(tiers[tier_idx])
    } else {
        None
    };

    let sidebar_w = ((u32::from(top_band.width) * 33) / 100)
        .clamp(38, 68)
        .min(u32::from(top_band.width.saturating_sub(68))) as u16;
    let [usage_table, right_sidebar] =
        Layout::horizontal([Constraint::Min(68), Constraint::Length(sidebar_w)]).areas(top_band);
    let (bento_cache_mix, bento_breakdown, bento_quota, bento_pace) =
        split_right_sidebar(right_sidebar, hints.quota_items_hint);

    BodySplit {
        usage_table,
        bento_cache_mix,
        bento_breakdown,
        bento_quota,
        bento_pace,
        bento_velocity,
        bento_bottom_right,
        bento_profile,
    }
}

fn compute_wide_tier_heights(h: u16, top_ideal: u16, show_profile: bool) -> (u16, u16, u16) {
    if show_profile {
        if h >= 31 {
            let mut profile_h = if h >= 48 {
                12
            } else if h >= 37 {
                11
            } else {
                10
            };
            let rem = h.saturating_sub(profile_h);
            let top_min = rem.saturating_sub(9).min(18);
            let max_top = rem.saturating_sub(9).max(top_min);
            let mut top_h = top_ideal.clamp(top_min, max_top);
            let mut deck_h = rem.saturating_sub(top_h);
            if deck_h > 15 {
                let surplus = deck_h - 15;
                profile_h = profile_h.saturating_add((surplus / 5).min(2));
                deck_h = 15 + (surplus / 4).min(3);
                top_h = h.saturating_sub(deck_h).saturating_sub(profile_h);
            }
            return (top_h, deck_h, profile_h);
        }
        return (h.saturating_sub(10), 0, 10);
    }

    if h >= BENTO_DECK_MIN_BODY_HEIGHT {
        let top_min = h.saturating_sub(9).min(18);
        let max_top = h.saturating_sub(9).max(top_min);
        let mut top_h = top_ideal.clamp(top_min, max_top);
        let mut deck_h = h.saturating_sub(top_h);
        if deck_h > 15 {
            let surplus = deck_h - 15;
            deck_h = 15 + (surplus / 3).min(3);
            top_h = h.saturating_sub(deck_h);
        }
        return (top_h, deck_h, 0);
    }

    (h, 0, 0)
}

fn split_right_sidebar(
    right_sidebar: Rect,
    quota_items_hint: u16,
) -> (Option<Rect>, Option<Rect>, Option<Rect>, Option<Rect>) {
    if quota_items_hint > 0 && right_sidebar.height >= 23 {
        let quota_h = quota_items_hint.saturating_add(2).clamp(5, 8);
        let pace_h = if right_sidebar.height >= 28 { 7 } else { 6 };
        let [mix_area, brk_area, quota_area, pace_area] = Layout::vertical([
            Constraint::Length(6),
            Constraint::Min(6),
            Constraint::Length(quota_h),
            Constraint::Length(pace_h),
        ])
        .areas(right_sidebar);
        (
            Some(mix_area),
            Some(brk_area),
            Some(quota_area),
            Some(pace_area),
        )
    } else if right_sidebar.height >= 18 {
        let pace_h = if right_sidebar.height >= 22 { 7 } else { 6 };
        let [mix_area, brk_area, pace_area] = Layout::vertical([
            Constraint::Length(6),
            Constraint::Min(6),
            Constraint::Length(pace_h),
        ])
        .areas(right_sidebar);
        (Some(mix_area), Some(brk_area), None, Some(pace_area))
    } else if right_sidebar.height >= 12 {
        let [mix_area, brk_area] =
            Layout::vertical([Constraint::Length(6), Constraint::Min(6)]).areas(right_sidebar);
        (Some(mix_area), Some(brk_area), None, None)
    } else {
        (Some(right_sidebar), None, None, None)
    }
}

fn pane_min_and_cap(pane: BentoPane, hints: &BentoLayoutHints) -> (u16, u16) {
    match pane {
        BentoPane::UsageTable => (7, hints.table_rows_hint.saturating_add(4).clamp(10, 22)),
        BentoPane::CacheMix => (5, 6),
        BentoPane::Breakdown => (5, hints.breakdown_items_hint.saturating_add(2).clamp(6, 10)),
        BentoPane::Quota => (5, hints.quota_items_hint.saturating_add(2).clamp(6, 10)),
        BentoPane::Pace => (5, 7),
        BentoPane::Velocity => (8, 13),
        BentoPane::BottomRight => (8, 12),
        BentoPane::Profile => (9, 12),
    }
}

fn assign_pane_rect(split: &mut BodySplit, pane: BentoPane, rect: Rect) {
    match pane {
        BentoPane::UsageTable => split.usage_table = rect,
        BentoPane::CacheMix => split.bento_cache_mix = Some(rect),
        BentoPane::Breakdown => split.bento_breakdown = Some(rect),
        BentoPane::Quota => split.bento_quota = Some(rect),
        BentoPane::Pace => split.bento_pace = Some(rect),
        BentoPane::Velocity => split.bento_velocity = Some(rect),
        BentoPane::BottomRight => split.bento_bottom_right = Some(rect),
        BentoPane::Profile => split.bento_profile = Some(rect),
    }
}

/// Free-form row packer for user-customized Bento layouts (`:layout` / `L`).
///
/// Honors exact pane order, visibility, and per-pane `Full` / `Half` / `Auto` width rules
/// so users can stack panes vertically even on wide terminals or pair any two neighbors.
fn layout_custom_body(body: Rect, hints: &BentoLayoutHints) -> BodySplit {
    let can_pair = body.width >= NARROW_TWO_UP_MIN_WIDTH;
    let visible: Vec<&BentoPaneSlot> = hints.custom_layout.iter().filter(|s| s.visible).collect();
    if visible.is_empty() {
        return BodySplit {
            usage_table: body,
            ..BodySplit::default()
        };
    }

    let mut rows: Vec<(Vec<BentoPane>, u16, u16)> = Vec::new();
    let mut i = 0;
    while i < visible.len() {
        let cur = visible[i];
        let wants_full = cur.span == PaneSpan::Full || !can_pair;
        if !wants_full && i + 1 < visible.len() {
            let nxt = visible[i + 1];
            if nxt.span != PaneSpan::Full {
                let (min_a, cap_a) = pane_min_and_cap(cur.pane, hints);
                let (min_b, cap_b) = pane_min_and_cap(nxt.pane, hints);
                rows.push((vec![cur.pane, nxt.pane], min_a.max(min_b), cap_a.max(cap_b)));
                i += 2;
                continue;
            }
        }
        let (min_h, cap_h) = pane_min_and_cap(cur.pane, hints);
        rows.push((vec![cur.pane], min_h, cap_h));
        i += 1;
    }

    let mut heights: Vec<u16> = Vec::with_capacity(rows.len());
    let mut rem = body.height;
    let mut fitted_rows: Vec<Vec<BentoPane>> = Vec::with_capacity(rows.len());
    let mut caps: Vec<u16> = Vec::with_capacity(rows.len());
    for (panes, min_h, cap_h) in rows {
        if rem < min_h {
            if fitted_rows.is_empty() && rem > 0 {
                fitted_rows.push(panes);
                heights.push(rem);
                caps.push(cap_h.max(rem));
                rem = 0;
            }
            break;
        }
        fitted_rows.push(panes);
        heights.push(min_h);
        caps.push(cap_h.max(min_h));
        rem = rem.saturating_sub(min_h);
    }

    // Grow rows toward their natural caps, giving any leftover height to UsageTable (or row 0).
    for idx in 0..heights.len() {
        if rem == 0 {
            break;
        }
        let room = caps[idx].saturating_sub(heights[idx]);
        let add = room.min(rem);
        heights[idx] = heights[idx].saturating_add(add);
        rem = rem.saturating_sub(add);
    }
    if rem > 0 {
        let target = fitted_rows
            .iter()
            .position(|ps| ps.contains(&BentoPane::UsageTable))
            .unwrap_or(0);
        heights[target] = heights[target].saturating_add(rem);
    }

    let constraints: Vec<Constraint> = heights.iter().map(|&h| Constraint::Length(h)).collect();
    let bands = Layout::vertical(constraints).split(body);
    let mut split = BodySplit::default();
    for (panes, &rect) in fitted_rows.iter().zip(bands.iter()) {
        if panes.len() == 2 {
            let [left, right] =
                Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .areas(rect);
            assign_pane_rect(&mut split, panes[0], left);
            assign_pane_rect(&mut split, panes[1], right);
        } else if let Some(&pane) = panes.first() {
            assign_pane_rect(&mut split, pane, rect);
        }
    }
    split
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NarrowBandKind {
    Table,
    InsightsPair,
    CacheMix,
    Breakdown,
    Quota,
    DeckPair,
    Velocity,
    BottomRight,
    Pace,
    Profile,
}

fn layout_narrow_tall_body(body: Rect, hints: &BentoLayoutHints) -> BodySplit {
    let h = body.height;
    let w = body.width;
    let two_up = w >= NARROW_TWO_UP_MIN_WIDTH;

    let max_table_h = if h >= 44 {
        ((u32::from(h) * 30) / 100).max(11) as u16
    } else if h >= 36 {
        ((u32::from(h) * 36) / 100).max(10) as u16
    } else {
        ((u32::from(h) * 44) / 100).max(9) as u16
    };
    let mut table_h = hints
        .table_rows_hint
        .saturating_add(4)
        .clamp(7, max_table_h);

    let pinned_profile_h = (hints.inline_profile == InlineProfileMode::Shown
        && w >= INLINE_PROFILE_MIN_WIDTH
        && h >= INLINE_PROFILE_MIN_BODY_HEIGHT)
        .then_some(if h >= 26 { 11_u16 } else { 10_u16 });

    if let Some(ph) = pinned_profile_h {
        if h.saturating_sub(table_h) < ph {
            table_h = h.saturating_sub(ph);
        }
    }

    let mut rem = h
        .saturating_sub(table_h)
        .saturating_sub(pinned_profile_h.unwrap_or(0));
    let mut bands: Vec<(NarrowBandKind, u16)> = vec![(NarrowBandKind::Table, table_h)];

    // Pass 1: allocate each reflowed band at its compact readable floor so more tiles
    // can appear; Pass 2 (`distribute_narrow_remainder`) expands them with surplus height.
    if two_up {
        if rem >= 6 {
            bands.push((NarrowBandKind::InsightsPair, 6));
            rem = rem.saturating_sub(6);
        }
    } else {
        if rem >= 6 {
            bands.push((NarrowBandKind::CacheMix, 6));
            rem = rem.saturating_sub(6);
        }
        if rem >= 6 {
            bands.push((NarrowBandKind::Breakdown, 6));
            rem = rem.saturating_sub(6);
        }
    }

    // 2. Velocity & BottomRight deck
    if two_up {
        if rem >= 9 {
            bands.push((NarrowBandKind::DeckPair, 9));
            rem = rem.saturating_sub(9);
        }
    } else {
        if rem >= 9 {
            bands.push((NarrowBandKind::Velocity, 9));
            rem = rem.saturating_sub(9);
        }
        if rem >= 9 {
            bands.push((NarrowBandKind::BottomRight, 9));
            rem = rem.saturating_sub(9);
        }
    }

    // 3. Pace & Forecast (full-width tile or 2-line compact strip)
    if rem >= 6 {
        bands.push((NarrowBandKind::Pace, 6));
        rem = rem.saturating_sub(6);
    } else if rem >= 4 && w >= 62 {
        bands.push((NarrowBandKind::Pace, 4));
        rem = rem.saturating_sub(4);
    }

    // 4. Inline 24×7 Activity Profile (explicitly pinned OR Auto when surplus >= 11 rows)
    if let Some(ph) = pinned_profile_h {
        bands.push((NarrowBandKind::Profile, ph));
    } else if hints.inline_profile == InlineProfileMode::Auto
        && w >= INLINE_PROFILE_MIN_WIDTH
        && rem >= 11
    {
        bands.push((NarrowBandKind::Profile, 11));
        rem = rem.saturating_sub(11);
    }

    // 5. Standalone Quota pane (when quota data or errors exist and height permits)
    if hints.quota_items_hint > 0 && rem >= 5 {
        let qh = hints
            .quota_items_hint
            .saturating_add(2)
            .clamp(5, 7)
            .min(rem);
        bands.push((NarrowBandKind::Quota, qh));
        rem = rem.saturating_sub(qh);
    }

    distribute_narrow_remainder(&mut bands, rem, hints);
    materialize_narrow_bands(body, &bands)
}

fn distribute_narrow_remainder(
    bands: &mut [(NarrowBandKind, u16)],
    mut rem: u16,
    hints: &BentoLayoutHints,
) {
    let table_natural = hints.table_rows_hint.saturating_add(4).clamp(7, 16);
    let breakdown_cap = hints.breakdown_items_hint.saturating_add(2).clamp(6, 8);
    let quota_cap = hints.quota_items_hint.saturating_add(2).clamp(6, 9);
    let caps = [
        (NarrowBandKind::Table, table_natural),
        (NarrowBandKind::DeckPair, 13_u16),
        (NarrowBandKind::Velocity, 12),
        (NarrowBandKind::BottomRight, 11),
        (NarrowBandKind::Quota, quota_cap),
        (NarrowBandKind::Pace, 6),
        (NarrowBandKind::InsightsPair, breakdown_cap),
        (NarrowBandKind::Breakdown, breakdown_cap),
        (NarrowBandKind::Profile, 12),
    ];
    for (kind, cap) in caps {
        if rem == 0 {
            break;
        }
        if let Some((_, height)) = bands.iter_mut().find(|(k, _)| *k == kind) {
            let room = cap.saturating_sub(*height);
            let add = room.min(rem);
            *height = height.saturating_add(add);
            rem = rem.saturating_sub(add);
        }
    }
    if rem > 0 {
        if let Some((_, table_h)) = bands.first_mut() {
            *table_h = table_h.saturating_add(rem);
        }
    }
}

fn materialize_narrow_bands(body: Rect, bands: &[(NarrowBandKind, u16)]) -> BodySplit {
    let constraints: Vec<Constraint> = bands.iter().map(|&(_, h)| Constraint::Length(h)).collect();
    let areas = Layout::vertical(constraints).split(body);
    let mut split = BodySplit::default();
    for (&(kind, _), &rect) in bands.iter().zip(areas.iter()) {
        match kind {
            NarrowBandKind::Table => split.usage_table = rect,
            NarrowBandKind::InsightsPair => {
                let [left, right] =
                    Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                        .areas(rect);
                split.bento_cache_mix = Some(left);
                split.bento_breakdown = Some(right);
            }
            NarrowBandKind::CacheMix => split.bento_cache_mix = Some(rect),
            NarrowBandKind::Breakdown => split.bento_breakdown = Some(rect),
            NarrowBandKind::Quota => split.bento_quota = Some(rect),
            NarrowBandKind::DeckPair => {
                let [left, right] =
                    Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                        .areas(rect);
                split.bento_velocity = Some(left);
                split.bento_bottom_right = Some(right);
            }
            NarrowBandKind::Velocity => split.bento_velocity = Some(rect),
            NarrowBandKind::BottomRight => split.bento_bottom_right = Some(rect),
            NarrowBandKind::Pace => split.bento_pace = Some(rect),
            NarrowBandKind::Profile => split.bento_profile = Some(rect),
        }
    }
    split
}

fn fullscreen_mouse_action(area: Rect, app: &App, event: MouseEvent) -> Option<MouseAction> {
    if matches!(event.kind, MouseEventKind::Down(MouseButton::Right)) {
        return Some(MouseAction::RightClick(RightClickTarget::Fullscreen));
    }
    let [hdr, content, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);

    if matches!(
        event.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    ) {
        let up = matches!(event.kind, MouseEventKind::ScrollUp);
        if !contains(content, event.column, event.row) {
            return None;
        }
        return match app.fullscreen {
            FullscreenView::Heatmap => Some(MouseAction::Fullscreen(
                FullscreenMouseAction::HeatmapScroll { up },
            )),
            FullscreenView::SpikeChart => Some(MouseAction::Fullscreen(
                FullscreenMouseAction::SpikeCycleMode { next: !up },
            )),
            FullscreenView::ActivityProfile => activity_profile::provider_list_inner(content)
                .filter(|r| contains(*r, event.column, event.row))
                .map(|_| MouseAction::Fullscreen(FullscreenMouseAction::ProfileScroll { up })),
            FullscreenView::None => None,
        };
    }

    if !matches!(event.kind, MouseEventKind::Down(MouseButton::Left)) {
        return None;
    }

    if let Some(act) = header::hit_test(hdr, app, event.column, event.row) {
        return Some(MouseAction::Header(act));
    }
    if let Some(act) = status_bar::hit_test(status, app, event.column, event.row) {
        return Some(MouseAction::StatusBar(act));
    }
    let today = crate::timestamp::today_in(app.config.timezone);
    match app.fullscreen {
        FullscreenView::Heatmap => heatmap::hit_test(
            content,
            &app.heatmap_data,
            today,
            app.heatmap_selected_date,
            app.config.no_cost,
            heatmap_active_cursor_is_filtered(content, app, today),
            event.column,
            event.row,
        )
        .map(FullscreenMouseAction::Heatmap)
        .map(MouseAction::Fullscreen),
        FullscreenView::SpikeChart => spike_chart::hit_test(
            content,
            app.spike_data.as_ref(),
            &app.bento,
            app.spike_view_mode,
            event.column,
            event.row,
        )
        .map(FullscreenMouseAction::Spike)
        .map(MouseAction::Fullscreen),
        FullscreenView::ActivityProfile => activity_profile::hit_test(
            content,
            app.activity_profile.as_ref(),
            app.profile_provider_scroll,
            event.column,
            event.row,
        )
        .map(FullscreenMouseAction::Profile)
        .map(MouseAction::Fullscreen),
        FullscreenView::None => None,
    }
}

fn fullscreen_hover_target(area: Rect, app: &App, event: MouseEvent) -> Option<HoverTarget> {
    let [hdr, content, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);

    if let Some(act) = header::hover_at_with_options(hdr, app, event.column, event.row, true) {
        return Some(HoverTarget::Header(act));
    }
    if let Some(act) = status_bar::hover_at_with_options(status, app, event.column, event.row, true)
    {
        return Some(HoverTarget::StatusItem(act));
    }
    let today = crate::timestamp::today_in(app.config.timezone);
    match app.fullscreen {
        FullscreenView::Heatmap => heatmap::hover_at(
            content,
            &app.heatmap_data,
            today,
            app.heatmap_selected_date,
            app.config.no_cost,
            heatmap_active_cursor_is_filtered(content, app, today),
            event.column,
            event.row,
        )
        .map(HoverTarget::FullscreenHeatmap),
        FullscreenView::SpikeChart => spike_chart::hover_at(
            content,
            app.spike_data.as_ref(),
            &app.bento,
            app.spike_view_mode,
            event.column,
            event.row,
        )
        .map(HoverTarget::FullscreenSpike),
        FullscreenView::ActivityProfile => activity_profile::hover_at(
            content,
            app.activity_profile.as_ref(),
            app.profile_provider_scroll,
            event.column,
            event.row,
        )
        .map(HoverTarget::FullscreenProfile),
        FullscreenView::None => None,
    }
}

/// Translate a raw mouse event into a dashboard or fullscreen action.
#[must_use]
pub(crate) fn mouse_action(area: Rect, app: &App, event: MouseEvent) -> Option<MouseAction> {
    if app.fullscreen != FullscreenView::None {
        return fullscreen_mouse_action(area, app, event);
    }
    let layout = dashboard_layout_for_app(area, app);
    let profile_tab = can_fit_inline_profile(area, app);

    match event.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            dashboard_left_click(&layout, app, profile_tab, event.column, event.row)
        }
        MouseEventKind::Down(MouseButton::Right) => Some(MouseAction::RightClick(
            if layout
                .bento_breakdown
                .is_some_and(|r| contains(r, event.column, event.row))
            {
                RightClickTarget::Breakdown
            } else if contains(layout.usage_table, event.column, event.row) {
                RightClickTarget::UsageTable
            } else if layout
                .bento_profile
                .is_some_and(|r| contains(r, event.column, event.row))
            {
                RightClickTarget::InlineProfile
            } else {
                RightClickTarget::Other
            },
        )),
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            let up = matches!(event.kind, MouseEventKind::ScrollUp);
            if contains(layout.usage_table, event.column, event.row) {
                Some(if up {
                    MouseAction::ScrollUp
                } else {
                    MouseAction::ScrollDown
                })
            } else if layout
                .bento_breakdown
                .is_some_and(|r| contains(r, event.column, event.row))
            {
                Some(MouseAction::BentoScroll {
                    tile: BentoTileId::Breakdown,
                    up,
                })
            } else if layout
                .bento_quota
                .is_some_and(|r| contains(r, event.column, event.row))
            {
                Some(MouseAction::BentoScroll {
                    tile: BentoTileId::Quota,
                    up,
                })
            } else if app.bottom_right_mode == BottomRightMode::Sessions
                && layout
                    .bento_bottom_right
                    .is_some_and(|r| contains(r, event.column, event.row))
            {
                Some(MouseAction::BentoScroll {
                    tile: BentoTileId::BottomRight,
                    up,
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

fn dashboard_left_click(
    layout: &DashboardLayout,
    app: &App,
    profile_tab: bool,
    col: u16,
    row: u16,
) -> Option<MouseAction> {
    let inline_profile_visible = layout.bento_profile.is_some();
    let complementary_clients =
        layout.bento_breakdown.is_some() && app.breakdown_mode == BreakdownMode::ApiProviders;
    let show_filter_strip = layout.filter_strip.is_some();
    header::hit_test_with_options(layout.header, app, col, row, !show_filter_strip)
        .map(MouseAction::Header)
        .or_else(|| {
            layout
                .summary_cards
                .and_then(|cards| summary_cards::scope_at(cards, app.card_visibility, col, row))
                .map(MouseAction::SelectScope)
        })
        .or_else(|| {
            layout
                .budget_bar
                .filter(|bar| budget_bar::hit_test(*bar, col, row))
                .map(|_| MouseAction::OpenBudgetSettings)
        })
        .or_else(|| {
            layout
                .filter_strip
                .and_then(|strip| filter_strip::hit_test(strip, app, col, row))
                .map(MouseAction::FilterStrip)
        })
        .or_else(|| {
            usage_table::back_hit(layout.usage_table, app, col, row)
                .then_some(MouseAction::TableBack)
        })
        .or_else(|| {
            usage_table::breadcrumb_hit_at(layout.usage_table, app, col, row)
                .map(MouseAction::TableBreadcrumb)
        })
        .or_else(|| {
            usage_table::view_tab_at(layout.usage_table, app, col, row, profile_tab)
                .map(MouseAction::SwitchTableTab)
        })
        .or_else(|| {
            usage_table::column_at(layout.usage_table, app, col, row).map(MouseAction::SortColumn)
        })
        .or_else(|| {
            usage_table::history_chevron_at(layout.usage_table, app, col, row)
                .map(MouseAction::ToggleHistoryPeriod)
        })
        .or_else(|| {
            usage_table::data_row_at(layout.usage_table, app, col, row).map(MouseAction::SelectRow)
        })
        .or_else(|| {
            usage_table::group_by_hit(layout.usage_table, app, col, row)
                .then_some(MouseAction::CycleGroupBy)
        })
        .or_else(|| {
            usage_table::history_fold_hit(layout.usage_table, app, col, row)
                .then_some(MouseAction::ToggleHistoryFoldAll)
        })
        .or_else(|| {
            bento_hit_at(
                layout,
                app,
                col,
                row,
                inline_profile_visible,
                complementary_clients,
            )
        })
        .or_else(|| {
            status_bar::hit_test_with_options(layout.status_bar, app, col, row, !show_filter_strip)
                .map(MouseAction::StatusBar)
        })
}

fn bento_hit_at(
    layout: &DashboardLayout,
    app: &App,
    col: u16,
    row: u16,
    inline_profile_visible: bool,
    complementary_clients: bool,
) -> Option<MouseAction> {
    layout
        .bento_cache_mix
        .and_then(|rect| bento::cache_mix_hit(rect, app, col, row))
        .or_else(|| {
            layout
                .bento_breakdown
                .and_then(|rect| bento::breakdown_hit(rect, app, col, row))
        })
        .or_else(|| {
            layout
                .bento_quota
                .and_then(|rect| bento::quota_hit(rect, app, col, row))
        })
        .or_else(|| {
            layout.bento_pace.and_then(|rect| {
                bento::pace_hit_with_options(rect, app, col, row, inline_profile_visible)
            })
        })
        .or_else(|| {
            layout
                .bento_velocity
                .and_then(|rect| bento::velocity_hit(rect, app, col, row))
        })
        .or_else(|| {
            layout.bento_bottom_right.and_then(|rect| {
                bento::bottom_right_hit_with_options(rect, app, col, row, inline_profile_visible)
            })
        })
        .or_else(|| {
            layout.bento_profile.and_then(|rect| {
                bento::profile_hit_at_with_options(rect, app, col, row, complementary_clients)
            })
        })
        .map(MouseAction::Bento)
}

/// Resolve pointer movement to a rendered interactive region.
#[must_use]
pub(crate) fn hover_target(area: Rect, app: &App, event: MouseEvent) -> Option<HoverTarget> {
    if app.fullscreen != FullscreenView::None {
        return fullscreen_hover_target(area, app, event);
    }
    let layout = dashboard_layout_for_app(area, app);
    let profile_tab = can_fit_inline_profile(area, app);
    let inline_profile_visible = layout.bento_profile.is_some();
    let show_filter_strip = layout.filter_strip.is_some();

    header::hover_at_with_options(
        layout.header,
        app,
        event.column,
        event.row,
        !show_filter_strip,
    )
    .map(HoverTarget::Header)
    .or_else(|| {
        layout
            .summary_cards
            .and_then(|cards| {
                summary_cards::scope_at(cards, app.card_visibility, event.column, event.row)
            })
            .map(HoverTarget::Card)
    })
    .or_else(|| {
        layout
            .budget_bar
            .filter(|bar| budget_bar::hit_test(*bar, event.column, event.row))
            .map(|_| HoverTarget::BudgetBar)
    })
    .or_else(|| {
        layout
            .filter_strip
            .and_then(|strip| filter_strip::hover_at(strip, app, event.column, event.row))
            .map(HoverTarget::FilterStrip)
    })
    .or_else(|| {
        usage_table::back_hit(layout.usage_table, app, event.column, event.row)
            .then_some(HoverTarget::TableBack)
    })
    .or_else(|| {
        usage_table::breadcrumb_hit_at(layout.usage_table, app, event.column, event.row)
            .map(HoverTarget::TableBreadcrumb)
    })
    .or_else(|| {
        usage_table::view_tab_at(
            layout.usage_table,
            app,
            event.column,
            event.row,
            profile_tab,
        )
        .map(HoverTarget::TableTab)
    })
    .or_else(|| {
        usage_table::column_at(layout.usage_table, app, event.column, event.row)
            .map(HoverTarget::TableColumn)
    })
    .or_else(|| {
        usage_table::row_at(layout.usage_table, app, event.column, event.row)
            .map(HoverTarget::TableRow)
    })
    .or_else(|| {
        usage_table::group_by_hit(layout.usage_table, app, event.column, event.row)
            .then_some(HoverTarget::TableGroupBy)
    })
    .or_else(|| {
        usage_table::history_fold_hit(layout.usage_table, app, event.column, event.row)
            .then_some(HoverTarget::TableHistoryFoldAll)
    })
    .or_else(|| {
        bento_hover_at(
            &layout,
            app,
            event.column,
            event.row,
            inline_profile_visible,
        )
    })
    .or_else(|| {
        status_bar::hover_at_with_options(
            layout.status_bar,
            app,
            event.column,
            event.row,
            !show_filter_strip,
        )
        .map(HoverTarget::StatusItem)
    })
}

fn bento_hover_at(
    layout: &DashboardLayout,
    app: &App,
    col: u16,
    row: u16,
    inline_profile_visible: bool,
) -> Option<HoverTarget> {
    let complementary_clients =
        layout.bento_breakdown.is_some() && app.breakdown_mode == BreakdownMode::ApiProviders;
    layout
        .bento_breakdown
        .and_then(|rect| bento::breakdown_hover(rect, app, col, row))
        .or_else(|| {
            layout
                .bento_quota
                .and_then(|rect| bento::quota_hover(rect, app, col, row))
        })
        .or_else(|| {
            layout.bento_pace.and_then(|rect| {
                bento::pace_hover_with_options(rect, app, col, row, inline_profile_visible)
            })
        })
        .or_else(|| {
            layout
                .bento_velocity
                .and_then(|rect| bento::velocity_hover(rect, app, col, row))
        })
        .or_else(|| {
            layout.bento_bottom_right.and_then(|rect| {
                bento::bottom_right_hover_with_options(rect, app, col, row, inline_profile_visible)
            })
        })
        .or_else(|| {
            layout.bento_profile.and_then(|rect| {
                bento::profile_hover_at_with_options(rect, app, col, row, complementary_clients)
            })
        })
        .or_else(|| {
            layout
                .bento_cache_mix
                .and_then(|rect| bento::cache_mix_hover(rect, app, col, row))
        })
}

fn contains(area: Rect, column: u16, row: u16) -> bool {
    column >= area.x
        && column < area.x.saturating_add(area.width)
        && row >= area.y
        && row < area.y.saturating_add(area.height)
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::layout::Rect;

    use super::{dashboard_layout, mouse_action, summary_card_height, MouseAction};
    use crate::config::Config;
    use crate::tui::app::{App, Scope, SummaryCardVisibility};

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn sample_app(scope: Scope) -> App {
        App::new_sample_at(&Config::default(), scope, Utc::now())
    }

    #[test]
    fn hidden_cards_reclaim_the_layout_space() {
        assert_eq!(summary_card_height(40, false), 0);
        assert_eq!(summary_card_height(25, false), 0);
    }

    #[test]
    fn visible_cards_keep_responsive_height() {
        assert_eq!(summary_card_height(40, true), 7);
        assert_eq!(summary_card_height(36, true), 7);
        assert_eq!(summary_card_height(35, true), 6);
        assert_eq!(summary_card_height(32, true), 6);
        assert_eq!(summary_card_height(31, true), 5);
        assert_eq!(summary_card_height(30, true), 5);
        assert_eq!(summary_card_height(22, true), 5);
        assert_eq!(summary_card_height(21, true), 4);
        assert_eq!(summary_card_height(20, true), 4);
        assert_eq!(summary_card_height(19, true), 0);
    }

    #[test]
    fn dashboard_layout_uses_responsive_card_heights() {
        let visible = SummaryCardVisibility::default();
        let large = dashboard_layout(Rect::new(0, 0, 80, 30), visible.any_visible(), false);
        assert_eq!(large.summary_cards, Some(Rect::new(0, 1, 80, 5)));
        assert_eq!(large.budget_bar, None);
        assert_eq!(large.usage_table, Rect::new(0, 6, 80, 23));

        let mut hidden_visibility = SummaryCardVisibility::default();
        for scope in Scope::ALL {
            hidden_visibility.toggle(scope);
        }
        let hidden = dashboard_layout(
            Rect::new(0, 0, 80, 30),
            hidden_visibility.any_visible(),
            false,
        );
        assert_eq!(hidden.summary_cards, None);
        assert_eq!(hidden.budget_bar, None);
        assert_eq!(hidden.usage_table, Rect::new(0, 1, 80, 28));
    }

    #[test]
    fn dashboard_layout_places_budget_strip_when_configured_and_tall_enough() {
        let tall = dashboard_layout(Rect::new(0, 0, 80, 30), true, true);
        assert_eq!(tall.summary_cards, Some(Rect::new(0, 1, 80, 5)));
        assert_eq!(tall.budget_bar, Some(Rect::new(0, 6, 80, 1)));
        assert_eq!(tall.usage_table, Rect::new(0, 7, 80, 22));

        let mid = dashboard_layout(Rect::new(0, 0, 80, 18), true, true);
        assert_eq!(mid.summary_cards, None);
        assert_eq!(mid.budget_bar, Some(Rect::new(0, 1, 80, 1)));
        assert_eq!(mid.usage_table, Rect::new(0, 2, 80, 15));

        let short = dashboard_layout(Rect::new(0, 0, 80, 17), true, true);
        assert_eq!(short.budget_bar, None);
        assert_eq!(short.usage_table, Rect::new(0, 1, 80, 15));
    }

    #[test]
    fn left_click_on_card_selects_its_scope() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let area = Rect::new(0, 0, 80, 30);
        let app = sample_app(Scope::Today);

        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), 45, 2),
            ),
            Some(MouseAction::SelectScope(Scope::Month))
        );
    }

    #[test]
    fn card_click_is_ignored_when_cards_are_not_rendered() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let area = Rect::new(0, 0, 80, 30);
        let mut app = sample_app(Scope::Today);

        for scope in Scope::ALL {
            app.card_visibility.toggle(scope);
        }
        // Cards reclaimed rows 1..=7 for the usage table: row 1 is the table border (None),
        // and row 2 is now the table header (SortColumn), never SelectScope.
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), 5, 1)
            ),
            None
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), 5, 2)
            ),
            Some(MouseAction::SortColumn(super::SortColumn::Name))
        );
    }

    #[test]
    fn left_click_on_table_header_cycles_sort_and_rows_select_with_scroll() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let area = Rect::new(0, 0, 80, 30);
        let mut app = sample_app(Scope::Month);
        // layout.usage_table is Rect(0, 6, 80, 23):
        // y=6 is top border, y=7 is table header, y=8 is data row 0 (with scroll_offset=0).
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), 10, 7),
            ),
            Some(MouseAction::SortColumn(super::SortColumn::Name))
        );
        // Border click does nothing.
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), 0, 7),
            ),
            None
        );
        // First data row at y=8 -> index 0.
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), 10, 8),
            ),
            Some(MouseAction::SelectRow(0))
        );

        // With scroll_offset = 2, y=8 maps to data row index 2.
        app.scroll_offset = 2;
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), 10, 8),
            ),
            Some(MouseAction::SelectRow(2))
        );

        // Clicking the TOTAL row or below data rows returns None.
        let total_screen_row = 8 + (app.detail_models.len() as u16 - app.scroll_offset);
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    10,
                    total_screen_row
                ),
            ),
            None
        );
    }

    #[test]
    fn wheel_only_scrolls_over_usage_table() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let area = Rect::new(0, 0, 80, 30);
        let mut app = sample_app(Scope::Today);

        assert_eq!(
            mouse_action(area, &app, mouse(MouseEventKind::ScrollDown, 10, 10)),
            Some(MouseAction::ScrollDown)
        );
        assert_eq!(
            mouse_action(area, &app, mouse(MouseEventKind::ScrollUp, 10, 2)),
            None
        );
        // With budget bar at row 6, scrolling on row 6 is ignored while row 7 scrolls usage table
        app.config.budget.daily = Some(25.0);
        assert_eq!(
            mouse_action(area, &app, mouse(MouseEventKind::ScrollDown, 10, 6)),
            None
        );
        assert_eq!(
            mouse_action(area, &app, mouse(MouseEventKind::ScrollDown, 10, 7)),
            Some(MouseAction::ScrollDown)
        );
    }

    #[test]
    fn ignores_other_mouse_events() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let area = Rect::new(0, 0, 80, 30);
        let app = sample_app(Scope::Today);

        assert_eq!(
            mouse_action(area, &app, mouse(MouseEventKind::Moved, 10, 10)),
            None
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Middle), 10, 2),
            ),
            None
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Up(MouseButton::Left), 10, 2),
            ),
            None
        );
        assert!(matches!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Right), 10, 2),
            ),
            Some(MouseAction::RightClick(_))
        ));
    }

    #[test]
    fn full_dashboard_renders_cleanly_across_all_themes_and_drill_states() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut cfg = Config::default();
        for theme in [
            crate::config::TuiTheme::Dark,
            crate::config::TuiTheme::Light,
            crate::config::TuiTheme::Colorblind,
        ] {
            cfg.theme = theme;
            let mut app = App::new_sample(&cfg, Scope::Month);
            let backend = TestBackend::new(110, 32);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| super::render(frame, &app)).unwrap();

            // Select row 0 and render overlays too.
            app.selected_row = Some(0);
            terminal.draw(|frame| super::render(frame, &app)).unwrap();

            app.show_help = true;
            terminal.draw(|frame| super::render(frame, &app)).unwrap();
            app.show_help = false;

            app.show_settings = true;
            terminal.draw(|frame| super::render(frame, &app)).unwrap();
            app.show_settings = false;
        }

        // Verify Help and Settings surface-backed popups never leak canvas `bg()` seams on Light theme.
        cfg.theme = crate::config::TuiTheme::Light;
        let mut app = App::new_sample(&cfg, Scope::Month);
        let light_bg = crate::tui::theme::bg();
        let light_surface = crate::tui::theme::surface();
        let light_accent_dim = crate::tui::theme::accent_dim();

        app.show_help = true;
        let mut terminal = Terminal::new(TestBackend::new(100, 32)).unwrap();
        terminal.draw(|frame| super::render(frame, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let help_rect = super::help::popup_rect(Rect::new(0, 0, 100, 32));
        for y in (help_rect.y + 1)..(help_rect.y + help_rect.height - 1) {
            for x in (help_rect.x + 1)..(help_rect.x + help_rect.width - 1) {
                assert_eq!(
                    buf[(x, y)].bg,
                    light_surface,
                    "help popup interior ({x},{y}) leaked non-surface bg"
                );
            }
        }
        app.show_help = false;

        app.show_settings = true;
        let mut terminal = Terminal::new(TestBackend::new(100, 34)).unwrap();
        terminal.draw(|frame| super::render(frame, &app)).unwrap();
        let buf = terminal.backend().buffer();
        // Center of the settings popup (centered 80x32 inside 100x34 -> x: 10..90, y: 1..33)
        for y in 2..32 {
            for x in 11..89 {
                let cell_bg = buf[(x, y)].bg;
                assert!(
                    cell_bg == light_surface || cell_bg == light_accent_dim,
                    "settings popup interior ({x},{y}) leaked unexpected bg {cell_bg:?} (canvas bg is {light_bg:?})"
                );
            }
        }

        crate::tui::theme::set_theme(crate::config::TuiTheme::Dark);
    }

    #[test]
    fn adaptive_bento_layout_activates_sidebar_and_bottom_deck_when_space_permits() {
        let compact =
            super::dashboard_layout_with_bento(Rect::new(0, 0, 80, 30), true, false, true);
        assert!(compact.bento_cache_mix.is_none());
        assert!(compact.bento_breakdown.is_none());
        assert!(compact.bento_velocity.is_none());
        assert!(compact.bento_bottom_right.is_none());

        let wide = super::dashboard_layout_with_bento(Rect::new(0, 0, 128, 30), true, false, true);
        assert!(wide.bento_cache_mix.is_some());
        assert!(wide.bento_breakdown.is_some());
        assert!(wide.bento_velocity.is_some());
        assert!(wide.usage_table.width >= 68);

        let full = super::dashboard_layout_with_bento(Rect::new(0, 0, 150, 44), true, true, true);
        assert!(full.bento_cache_mix.is_some());
        assert!(full.bento_breakdown.is_some());
        assert!(full.bento_pace.is_some());
        assert!(full.bento_velocity.is_some());
        assert!(full.bento_bottom_right.is_some());

        // Zen mode disables all bento panes even on large terminals.
        let zen = super::dashboard_layout_with_bento(Rect::new(0, 0, 150, 44), true, true, false);
        assert!(zen.bento_cache_mix.is_none());
        assert!(zen.bento_velocity.is_none());
        assert_eq!(zen.usage_table.width, 150);
    }

    #[test]
    fn full_bento_dashboard_renders_and_handles_mouse_clicks_across_tiles_and_tabs() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut cfg = Config::default();
        cfg.budget.monthly = Some(500.0);
        let area = Rect::new(0, 0, 150, 44);

        for theme in [
            crate::config::TuiTheme::Dark,
            crate::config::TuiTheme::Light,
            crate::config::TuiTheme::Colorblind,
        ] {
            cfg.theme = theme;
            let app = App::new_sample(&cfg, Scope::Month);
            let mut terminal = Terminal::new(TestBackend::new(150, 44)).unwrap();
            terminal.draw(|frame| super::render(frame, &app)).unwrap();
        }
        crate::tui::theme::set_theme(crate::config::TuiTheme::Dark);

        let app = App::new_sample(&cfg, Scope::Month);
        let layout = super::dashboard_layout_for_app(area, &app);
        // Clicking the top-right table view tabs switches views (including [Profile] pill).
        let tab_y = layout.usage_table.y;
        let right_end = layout.usage_table.x + layout.usage_table.width - 1;
        let start = right_end - 40;
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), start + 12, tab_y)
            ),
            Some(MouseAction::SwitchTableTab(super::TableTab::History))
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), start + 22, tab_y)
            ),
            Some(MouseAction::SwitchTableTab(super::TableTab::Sessions))
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), start + 34, tab_y)
            ),
            Some(MouseAction::SwitchTableTab(super::TableTab::Profile))
        );

        // Clicking a tile's header & body dispatches Bento actions.
        let brk = layout.bento_breakdown.expect("breakdown tile");
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), brk.x + 17, brk.y)
            ),
            Some(MouseAction::Bento(super::BentoClick::SetBreakdownMode(
                crate::tui::widgets::bento::BreakdownMode::ApiProviders
            )))
        );
        let vel = layout.bento_velocity.expect("velocity tile");
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), vel.x + 16, vel.y)
            ),
            Some(MouseAction::Bento(super::BentoClick::SetVelocityMode(
                crate::tui::widgets::bento::VelocityMode::Daily14d
            )))
        );
        let br = layout.bento_bottom_right.expect("bottom-right tile");
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), br.x + 23, br.y)
            ),
            Some(MouseAction::Bento(super::BentoClick::SetBottomRightMode(
                crate::tui::widgets::bento::BottomRightMode::Heatmap
            )))
        );

        // Clicking a client row in the Breakdown tile under default GroupBy::Model solo-filters
        // without emptying the table, and clicking the same row again restores all clients.
        let mut interactive = App::new_sample(&cfg, Scope::Month);
        let all_models_count = interactive.detail_models.len();
        assert!(interactive.bento.clients.len() >= 2);
        let top_client_id = interactive.bento.clients[0].filter_query.clone();
        let click_row0 = mouse(
            MouseEventKind::Down(MouseButton::Left),
            brk.x + 4,
            brk.y + 1,
        );
        assert!(interactive.handle_event(&crate::tui::event::Event::Mouse(click_row0), area));
        assert!(interactive.provider_enabled(&top_client_id));
        assert!(!interactive.disabled_providers.is_empty());
        assert!(!interactive.detail_models.is_empty());
        assert!(interactive.detail_models.len() <= all_models_count);
        // Active Filter Strip appears above the body when filtering; clicking client 0 again restores all clients.
        let brk_filtered = super::dashboard_layout_for_app(area, &interactive)
            .bento_breakdown
            .expect("breakdown tile while filtered");
        let click_row0_filtered = mouse(
            MouseEventKind::Down(MouseButton::Left),
            brk_filtered.x + 4,
            brk_filtered.y + 1,
        );
        assert!(
            interactive.handle_event(&crate::tui::event::Event::Mouse(click_row0_filtered), area)
        );
        assert!(interactive.disabled_providers.is_empty());
        assert_eq!(interactive.detail_models.len(), all_models_count);
    }

    #[test]
    fn narrow_tall_windows_reflow_sidebar_and_deck_tiles_without_gaps() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = Config::default();

        // 84x44 split pane: too narrow for a right sidebar (< 110), tall enough to stack
        // ALL 5 classic Bento tiles beneath the table with zero wasted vertical rows.
        let area_84 = Rect::new(0, 0, 84, 44);
        let mut app = App::new_sample(&cfg, Scope::Month);
        let layout_84 = super::dashboard_layout_for_app(area_84, &app);
        assert_eq!(layout_84.usage_table.width, 84);
        let mix = layout_84.bento_cache_mix.expect("reflowed cache mix");
        let brk = layout_84.bento_breakdown.expect("reflowed breakdown");
        let vel = layout_84.bento_velocity.expect("reflowed velocity");
        let br = layout_84.bento_bottom_right.expect("reflowed bottom-right");
        let pace = layout_84.bento_pace.expect("reflowed pace");
        // CacheMix and Breakdown pair side-by-side beneath the table.
        assert_eq!(
            mix.y,
            layout_84.usage_table.y + layout_84.usage_table.height
        );
        assert_eq!(mix.y, brk.y);
        assert_eq!(mix.width + brk.width, 84);
        // Velocity and BottomRight pair side-by-side beneath Insights.
        assert_eq!(vel.y, mix.y + mix.height);
        assert_eq!(vel.y, br.y);
        assert_eq!(vel.width + br.width, 84);
        // Pace spans full width right down to the status bar with zero gap.
        assert_eq!(pace.y, vel.y + vel.height);
        assert_eq!(pace.width, 84);
        assert_eq!(pace.y + pace.height, layout_84.status_bar.y);

        // Solo-filtering activates the 1-line Filter Strip above body while preserving Breakdown height/width.
        let click_client0 = mouse(
            MouseEventKind::Down(MouseButton::Left),
            brk.x + 4,
            brk.y + 1,
        );
        assert!(app.handle_event(&crate::tui::event::Event::Mouse(click_client0), area_84));
        assert!(!app.disabled_providers.is_empty());
        let filtered_84 = super::dashboard_layout_for_app(area_84, &app);
        assert!(filtered_84.filter_strip.is_some());
        assert_eq!(
            filtered_84.bento_breakdown,
            Some(Rect::new(brk.x, brk.y + 1, brk.width, brk.height))
        );
        let click_client0_filtered = mouse(
            MouseEventKind::Down(MouseButton::Left),
            brk.x + 4,
            brk.y + 2,
        );
        assert!(app.handle_event(
            &crate::tui::event::Event::Mouse(click_client0_filtered),
            area_84
        ));
        assert!(app.disabled_providers.is_empty());
        assert_eq!(
            super::dashboard_layout_for_app(area_84, &app).bento_breakdown,
            Some(brk)
        );

        // Very narrow tall pane (64x46, < 76 cols): stacks tiles 1-per-row full-width.
        let area_64 = Rect::new(0, 0, 64, 46);
        let layout_64 = super::dashboard_layout_for_app(area_64, &app);
        let mix_64 = layout_64.bento_cache_mix.expect("1-up cache mix");
        let brk_64 = layout_64.bento_breakdown.expect("1-up breakdown");
        let vel_64 = layout_64.bento_velocity.expect("1-up velocity");
        assert_eq!(mix_64.width, 64);
        assert_eq!(brk_64.width, 64);
        assert_eq!(brk_64.y, mix_64.y + mix_64.height);
        assert_eq!(vel_64.y, brk_64.y + brk_64.height);

        // Tall split window (95x54): automatically embeds ALL 6 Bento tiles including 24×7 Profile!
        let area_95 = Rect::new(0, 0, 95, 54);
        let layout_95 = super::dashboard_layout_for_app(area_95, &app);
        assert!(layout_95.bento_cache_mix.is_some());
        assert!(layout_95.bento_breakdown.is_some());
        assert!(layout_95.bento_velocity.is_some());
        assert!(layout_95.bento_bottom_right.is_some());
        assert!(layout_95.bento_pace.is_some());
        let prof_95 = layout_95
            .bento_profile
            .expect("auto inline profile at 95x54");
        assert_eq!(prof_95.y + prof_95.height, layout_95.status_bar.y);

        // Render all narrow+tall sizes cleanly without panicking.
        for (w, h) in [(64, 46), (80, 34), (84, 44), (95, 54)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|frame| super::render(frame, &app)).unwrap();
        }
    }

    #[test]
    fn inline_profile_toggles_via_key_tab_close_and_expand_across_sizes() {
        use crossterm::event::{KeyCode, KeyEvent};
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = Config::default();
        let mut app = App::new_sample(&cfg, Scope::Month);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        // On 150x44 (body height = 35 < 38), Auto keeps Profile collapsed initially,
        // and pressing `i` toggles it inline without leaving the dashboard.
        let area_150 = Rect::new(0, 0, 150, 44);
        assert!(super::can_fit_inline_profile(area_150, &app));
        assert!(super::dashboard_layout_for_app(area_150, &app)
            .bento_profile
            .is_none());

        assert!(app.handle_event(
            &crate::tui::event::Event::Key(key(KeyCode::Char('i'))),
            area_150
        ));
        assert_eq!(app.fullscreen, crate::tui::app::FullscreenView::None);
        let prof = super::dashboard_layout_for_app(area_150, &app)
            .bento_profile
            .expect("inline profile shown after pressing i");
        assert!(prof.height >= 10);

        // Render across all themes + --no-cost with inline profile open.
        for theme in [
            crate::config::TuiTheme::Dark,
            crate::config::TuiTheme::Light,
            crate::config::TuiTheme::Colorblind,
        ] {
            crate::tui::theme::set_theme(theme);
            let mut terminal = Terminal::new(TestBackend::new(150, 44)).unwrap();
            terminal.draw(|frame| super::render(frame, &app)).unwrap();
        }
        crate::tui::theme::set_theme(crate::config::TuiTheme::Dark);
        app.no_cost = true;
        let mut terminal = Terminal::new(TestBackend::new(150, 44)).unwrap();
        terminal.draw(|frame| super::render(frame, &app)).unwrap();
        app.no_cost = false;

        // Clicking [×] on the inline profile hides it.
        let close_click = mouse(
            MouseEventKind::Down(MouseButton::Left),
            prof.x + prof.width - 8,
            prof.y,
        );
        assert!(app.handle_event(&crate::tui::event::Event::Mouse(close_click), area_150));
        assert!(super::dashboard_layout_for_app(area_150, &app)
            .bento_profile
            .is_none());

        // Clicking [Profile] pill on the usage table border brings it right back.
        let layout_hidden = super::dashboard_layout_for_app(area_150, &app);
        let pill_x = layout_hidden.usage_table.x + layout_hidden.usage_table.width - 7;
        let pill_click = mouse(
            MouseEventKind::Down(MouseButton::Left),
            pill_x,
            layout_hidden.usage_table.y,
        );
        assert!(app.handle_event(&crate::tui::event::Event::Mouse(pill_click), area_150));
        let prof2 = super::dashboard_layout_for_app(area_150, &app)
            .bento_profile
            .expect("inline profile restored by [Profile] pill");

        // Clicking [↗] expands to fullscreen ActivityProfile; Shift+I also opens fullscreen directly.
        let expand_click = mouse(
            MouseEventKind::Down(MouseButton::Left),
            prof2.x + prof2.width - 4,
            prof2.y,
        );
        assert!(app.handle_event(&crate::tui::event::Event::Mouse(expand_click), area_150));
        assert_eq!(
            app.fullscreen,
            crate::tui::app::FullscreenView::ActivityProfile
        );
        assert!(app.handle_event(&crate::tui::event::Event::Key(key(KeyCode::Esc)), area_150));
        assert_eq!(app.fullscreen, crate::tui::app::FullscreenView::None);
        assert!(app.handle_event(
            &crate::tui::event::Event::Key(key(KeyCode::Char('I'))),
            area_150
        ));
        assert_eq!(
            app.fullscreen,
            crate::tui::app::FullscreenView::ActivityProfile
        );
        assert!(app.handle_event(&crate::tui::event::Event::Key(key(KeyCode::Esc)), area_150));

        // Keyboard 1 / 2 / 3 keys cycle bento tile modes, and clicking a 14d bar or heatmap
        // day scopes the dashboard to that single date (and clicking again clears it).
        assert!(app.handle_event(
            &crate::tui::event::Event::Key(key(KeyCode::Char('1'))),
            area_150
        ));
        assert_eq!(
            app.breakdown_mode,
            crate::tui::widgets::bento::BreakdownMode::ApiProviders
        );
        assert!(app.handle_event(
            &crate::tui::event::Event::Key(key(KeyCode::Char('2'))),
            area_150
        ));
        assert_eq!(
            app.velocity_mode,
            crate::tui::widgets::bento::VelocityMode::Daily14d
        );
        assert!(app.handle_event(
            &crate::tui::event::Event::Key(key(KeyCode::Char('3'))),
            area_150
        ));
        assert_eq!(
            app.bottom_right_mode,
            crate::tui::widgets::bento::BottomRightMode::Heatmap
        );
        let l150 = super::dashboard_layout_for_app(area_150, &app);
        let vel150 = l150.bento_velocity.expect("velocity at 150x44");
        let bar_click = mouse(
            MouseEventKind::Down(MouseButton::Left),
            vel150.x + 40,
            vel150.y + 3,
        );
        assert!(app.handle_event(&crate::tui::event::Event::Mouse(bar_click), area_150));
        assert!(app.custom_range.is_some());
        assert!(app.handle_event(&crate::tui::event::Event::Mouse(bar_click), area_150));
        assert!(app.custom_range.is_none());
        // Reset modes back cleanly before continuing layout checks
        assert!(app.handle_event(
            &crate::tui::event::Event::Key(key(KeyCode::Char('1'))),
            area_150
        ));
        assert!(app.handle_event(
            &crate::tui::event::Event::Key(key(KeyCode::Char('2'))),
            area_150
        ));
        assert!(app.handle_event(
            &crate::tui::event::Event::Key(key(KeyCode::Char('3'))),
            area_150
        ));
        assert!(app.handle_event(
            &crate::tui::event::Event::Key(key(KeyCode::Char('3'))),
            area_150
        ));

        // On tall desktop (160x54), Auto embeds inline profile automatically and tiles never overlap.
        let area_160 = Rect::new(0, 0, 160, 54);
        app.inline_profile_mode = crate::tui::widgets::bento::InlineProfileMode::Auto;
        let layout_160 = super::dashboard_layout_for_app(area_160, &app);
        assert!(layout_160.bento_profile.is_some());
        assert!(layout_160.bento_pace.is_some());
        assert!(layout_160.bento_velocity.is_some());
        assert!(layout_160.bento_bottom_right.is_some());
        assert_eq!(
            layout_160.bento_profile.unwrap().y + layout_160.bento_profile.unwrap().height,
            layout_160.status_bar.y
        );
    }

    #[test]
    fn dynamic_bento_geometry_never_overlaps_or_leaks_across_resize_matrix() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = Config::default();
        let mut app = App::new_sample(&cfg, Scope::Month);

        let sizes = [
            (60, 32),
            (64, 46),
            (76, 36),
            (80, 30),
            (80, 34),
            (84, 44),
            (95, 52),
            (108, 48),
            (115, 30),
            (130, 35),
            (150, 44),
            (160, 54),
            (180, 65),
        ];
        for mode in [
            crate::tui::widgets::bento::InlineProfileMode::Auto,
            crate::tui::widgets::bento::InlineProfileMode::Shown,
            crate::tui::widgets::bento::InlineProfileMode::Hidden,
        ] {
            app.inline_profile_mode = mode;
            for (w, h) in sizes {
                let area = Rect::new(0, 0, w, h);
                let layout = super::dashboard_layout_for_app(area, &app);
                let mut rects = vec![layout.usage_table];
                for opt in [
                    layout.bento_cache_mix,
                    layout.bento_breakdown,
                    layout.bento_quota,
                    layout.bento_pace,
                    layout.bento_velocity,
                    layout.bento_bottom_right,
                    layout.bento_profile,
                ] {
                    if let Some(r) = opt {
                        assert!(
                            r.width > 0 && r.height > 0,
                            "empty rect at {w}x{h} {mode:?}"
                        );
                        assert!(
                            r.x + r.width <= area.width && r.y + r.height <= layout.status_bar.y,
                            "rect out of bounds at {w}x{h} {mode:?}: {r:?}"
                        );
                        rects.push(r);
                    }
                }
                // Pairwise disjoint check.
                for (i, &a) in rects.iter().enumerate() {
                    for &b in &rects[(i + 1)..] {
                        let overlap_x = a.x < b.x + b.width && b.x < a.x + a.width;
                        let overlap_y = a.y < b.y + b.height && b.y < a.y + a.height;
                        assert!(
                            !(overlap_x && overlap_y),
                            "overlapping tiles at {w}x{h} {mode:?}: {a:?} vs {b:?}"
                        );
                    }
                }
                // Total covered tile area must equal exact body area (zero wasted cells!).
                let body_top = layout
                    .filter_strip
                    .map(|s| s.y + s.height)
                    .or_else(|| layout.budget_bar.map(|b| b.y + b.height))
                    .or_else(|| layout.summary_cards.map(|c| c.y + c.height))
                    .unwrap_or(layout.header.y + layout.header.height);
                let body_area =
                    u32::from(area.width) * u32::from(layout.status_bar.y.saturating_sub(body_top));
                let covered_area: u32 = rects
                    .iter()
                    .map(|r| u32::from(r.width) * u32::from(r.height))
                    .sum();
                assert_eq!(
                    covered_area, body_area,
                    "wasted/uncovered cells at {w}x{h} {mode:?}: covered={covered_area} body={body_area}"
                );
            }
        }
    }

    #[test]
    fn wave4_monotonic_resize_sweep_and_100x30_reflow_and_ultrawide_sidebar() {
        let tiles = |l: &super::DashboardLayout| {
            let mut rects = vec![l.usage_table];
            for r in [
                l.bento_cache_mix,
                l.bento_breakdown,
                l.bento_pace,
                l.bento_velocity,
                l.bento_bottom_right,
                l.bento_profile,
            ]
            .into_iter()
            .flatten()
            {
                rects.push(r);
            }
            rects
        };
        for w in [64_u16, 80, 100, 120, 160, 200] {
            let mut prev_body_h = 0_u16;
            for h in 20..=60_u16 {
                let area = Rect::new(0, 0, w, h);
                let layout = super::dashboard_layout_with_bento(area, true, false, true);
                let body_top = layout
                    .summary_cards
                    .map_or(layout.header.y + layout.header.height, |c| c.y + c.height);
                let body_h = layout.status_bar.y - body_top;
                assert!(
                    body_h >= prev_body_h,
                    "body height shrank at {w}x{h}: {body_h} < {prev_body_h}"
                );
                prev_body_h = body_h;

                let rects = tiles(&layout);
                let covered: u32 = rects
                    .iter()
                    .map(|r| u32::from(r.width) * u32::from(r.height))
                    .sum();
                assert_eq!(
                    covered,
                    u32::from(w) * u32::from(body_h),
                    "uncovered cells at {w}x{h}"
                );
                for (i, a) in rects.iter().enumerate() {
                    for b in &rects[i + 1..] {
                        let ox = a.x < b.x + b.width && b.x < a.x + a.width;
                        let oy = a.y < b.y + b.height && b.y < a.y + a.height;
                        assert!(!(ox && oy), "overlap at {w}x{h}: {a:?} vs {b:?}");
                    }
                }
            }
        }

        // 160x29 -> 160x30 never drops the bottom deck.
        let l29 = super::dashboard_layout_with_bento(Rect::new(0, 0, 160, 29), true, false, true);
        let l30 = super::dashboard_layout_with_bento(Rect::new(0, 0, 160, 30), true, false, true);
        assert!(l30.bento_velocity.is_some() || l29.bento_velocity.is_none());

        // 100x30 reflows beneath the table: insights pair + pace strip.
        let l100 = super::dashboard_layout_with_bento(Rect::new(0, 0, 100, 30), true, false, true);
        assert!(l100.bento_cache_mix.is_some());
        assert!(l100.bento_breakdown.is_some());
        assert!(l100.bento_pace.is_some());

        // Ultrawide sidebar scales beyond the old 52-column cap.
        let l200 = super::dashboard_layout_with_bento(Rect::new(0, 0, 200, 48), true, false, true);
        let brk = l200.bento_breakdown.expect("ultrawide breakdown");
        assert!(brk.width > 52, "sidebar width {}", brk.width);
        assert!(l200.usage_table.width >= 68);
    }

    #[test]
    fn bento_scroll_fullscreen_scroll_and_right_click_targets_match() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let area = Rect::new(0, 0, 140, 34);
        let mut app = sample_app(Scope::Month);
        let layout = super::dashboard_layout_for_app(area, &app);

        let bd = layout.bento_breakdown.expect("breakdown tile at 140x34");
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::ScrollDown, bd.x + 3, bd.y + 2)
            ),
            Some(MouseAction::BentoScroll {
                tile: crate::tui::widgets::bento::BentoTileId::Breakdown,
                up: false,
            })
        );

        app.bottom_right_mode = crate::config::BottomRightMode::Sessions;
        let br = layout
            .bento_bottom_right
            .expect("bottom-right tile at 140x34");
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::ScrollDown, br.x + 3, br.y + 2)
            ),
            Some(MouseAction::BentoScroll {
                tile: crate::tui::widgets::bento::BentoTileId::BottomRight,
                up: false,
            })
        );

        app.selected_row = Some(0);
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(
                    MouseEventKind::Down(MouseButton::Right),
                    layout.usage_table.x + 4,
                    layout.usage_table.y + 3,
                ),
            ),
            Some(MouseAction::RightClick(super::RightClickTarget::UsageTable))
        );

        app.api_filter = Some("anthropic".to_string());
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Right), bd.x + 4, bd.y + 2),
            ),
            Some(MouseAction::RightClick(super::RightClickTarget::Breakdown))
        );

        app.fullscreen = crate::tui::app::FullscreenView::Heatmap;
        assert_eq!(
            mouse_action(area, &app, mouse(MouseEventKind::ScrollDown, 30, 10)),
            Some(MouseAction::Fullscreen(
                super::FullscreenMouseAction::HeatmapScroll { up: false }
            ))
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Right), 30, 10),
            ),
            Some(MouseAction::RightClick(super::RightClickTarget::Fullscreen))
        );

        app.fullscreen = crate::tui::app::FullscreenView::ActivityProfile;
        let plist = crate::tui::widgets::activity_profile::provider_list_inner(
            super::fullscreen_content_area(area),
        )
        .expect("provider list inner rect in ActivityProfile");
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::ScrollDown, plist.x + 2, plist.y + 1),
            ),
            Some(MouseAction::Fullscreen(
                super::FullscreenMouseAction::ProfileScroll { up: false }
            ))
        );
    }
}
