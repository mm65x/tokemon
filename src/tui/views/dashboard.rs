use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::widgets::Block;
use ratatui::Frame;

use crate::tui::app::{App, FullscreenView, HoverTarget, SummaryCardVisibility};
use crate::tui::theme;
use crate::tui::views::{help, settings};
use crate::tui::widgets::{
    activity_profile, budget_bar, header, heatmap, spike_chart, status_bar, summary_cards,
    usage_table,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseAction {
    SelectScope(crate::tui::app::Scope),
    ScrollUp,
    ScrollDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DashboardLayout {
    header: Rect,
    summary_cards: Option<Rect>,
    pub budget_bar: Option<Rect>,
    pub usage_table: Rect,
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
            FullscreenView::Heatmap => heatmap::render_in(
                frame,
                layout[1],
                &app.heatmap_data,
                crate::timestamp::today_in(app.config.timezone),
                app.heatmap_selected_date,
                app.config.no_cost,
            ),
            FullscreenView::SpikeChart => {
                spike_chart::render_in(
                    frame,
                    layout[1],
                    app.spike_data.as_ref(),
                    app.config.timezone,
                );
            }
            FullscreenView::ActivityProfile => {
                activity_profile::render(
                    frame,
                    layout[1],
                    app.activity_profile.as_ref(),
                    app.config.no_cost,
                );
            }
            FullscreenView::None => {}
        }
        status_bar::render(frame, layout[2], app);

        if app.show_help {
            help::render(frame);
        }
        if app.show_settings {
            settings::render(frame, app);
        }
        return;
    }

    let active_budget = budget_bar::active_budget(app);
    let layout = dashboard_layout(
        area,
        app.card_visibility.any_visible(),
        active_budget.is_some(),
    );

    // Header
    header::render(frame, layout.header, app);

    // Summary cards (if space and at least one card is visible)
    if let Some(cards_area) = layout.summary_cards {
        summary_cards::render(frame, cards_area, app);
    }

    // Live budget progress gauge strip (if configured and terminal height permits)
    if let (Some(bar_area), Some(budget)) = (layout.budget_bar, active_budget) {
        budget_bar::render(frame, bar_area, budget);
    }

    // Usage table
    usage_table::render(frame, layout.usage_table, app);

    // Status bar
    status_bar::render(frame, layout.status_bar, app);

    // Overlays (rendered on top of everything)
    if app.show_help {
        help::render(frame);
    }
    if app.show_settings {
        settings::render(frame, app);
    }
}

#[must_use]
const fn summary_card_height(terminal_height: u16, has_visible_cards: bool) -> u16 {
    if !has_visible_cards {
        0
    } else if terminal_height >= 30 {
        7
    } else if terminal_height >= 20 {
        5
    } else {
        0
    }
}

/// Calculate the dashboard regions used by both rendering and mouse hit-testing.
#[must_use]
pub(crate) fn dashboard_layout(
    area: Rect,
    cards_visible: bool,
    budget_visible: bool,
) -> DashboardLayout {
    let card_height = summary_card_height(area.height, cards_visible);
    let show_budget = budget_visible && area.height >= budget_bar::MIN_TERMINAL_HEIGHT;
    let mut constraints = vec![Constraint::Length(1)];
    if card_height > 0 {
        constraints.push(Constraint::Length(card_height));
    }
    if show_budget {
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

    DashboardLayout {
        header,
        summary_cards,
        budget_bar: budget_bar_area,
        usage_table: areas[index],
        status_bar: areas[index + 1],
    }
}

/// Translate a raw mouse event into a dashboard action.
#[must_use]
pub(crate) fn mouse_action(
    area: Rect,
    visibility: SummaryCardVisibility,
    budget_visible: bool,
    event: MouseEvent,
) -> Option<MouseAction> {
    let layout = dashboard_layout(area, visibility.any_visible(), budget_visible);

    match event.kind {
        MouseEventKind::Down(MouseButton::Left) => layout
            .summary_cards
            .and_then(|cards| summary_cards::scope_at(cards, visibility, event.column, event.row))
            .map(MouseAction::SelectScope),
        MouseEventKind::ScrollUp if contains(layout.usage_table, event.column, event.row) => {
            Some(MouseAction::ScrollUp)
        }
        MouseEventKind::ScrollDown if contains(layout.usage_table, event.column, event.row) => {
            Some(MouseAction::ScrollDown)
        }
        _ => None,
    }
}

/// Resolve pointer movement to a rendered interactive region.
#[must_use]
pub(crate) fn hover_target(area: Rect, app: &App, event: MouseEvent) -> Option<HoverTarget> {
    let cards_visible = app.card_visibility.any_visible();
    let budget_visible = budget_bar::has_active_budget(app);
    let layout = dashboard_layout(area, cards_visible, budget_visible);

    layout
        .summary_cards
        .and_then(|cards| {
            summary_cards::scope_at(cards, app.card_visibility, event.column, event.row)
        })
        .map(HoverTarget::Card)
        .or_else(|| {
            usage_table::row_at(layout.usage_table, app, event.column, event.row)
                .map(HoverTarget::TableRow)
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
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::layout::Rect;

    use super::{dashboard_layout, mouse_action, summary_card_height, MouseAction};
    use crate::tui::app::{Scope, SummaryCardVisibility};

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn hidden_cards_reclaim_the_layout_space() {
        assert_eq!(summary_card_height(40, false), 0);
        assert_eq!(summary_card_height(25, false), 0);
    }

    #[test]
    fn visible_cards_keep_responsive_height() {
        assert_eq!(summary_card_height(30, true), 7);
        assert_eq!(summary_card_height(20, true), 5);
        assert_eq!(summary_card_height(19, true), 0);
    }

    #[test]
    fn dashboard_layout_uses_responsive_card_heights() {
        let visible = SummaryCardVisibility::default();
        let large = dashboard_layout(Rect::new(0, 0, 80, 30), visible.any_visible(), false);
        assert_eq!(large.summary_cards, Some(Rect::new(0, 1, 80, 7)));
        assert_eq!(large.budget_bar, None);
        assert_eq!(large.usage_table, Rect::new(0, 8, 80, 21));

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
        assert_eq!(tall.summary_cards, Some(Rect::new(0, 1, 80, 7)));
        assert_eq!(tall.budget_bar, Some(Rect::new(0, 8, 80, 1)));
        assert_eq!(tall.usage_table, Rect::new(0, 9, 80, 20));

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
        let area = Rect::new(0, 0, 80, 30);

        assert_eq!(
            mouse_action(
                area,
                SummaryCardVisibility::default(),
                false,
                mouse(MouseEventKind::Down(MouseButton::Left), 45, 2),
            ),
            Some(MouseAction::SelectScope(Scope::Month))
        );
    }

    #[test]
    fn card_click_is_ignored_when_cards_are_not_rendered() {
        let area = Rect::new(0, 0, 80, 30);

        let mut hidden = SummaryCardVisibility::default();
        for scope in Scope::ALL {
            hidden.toggle(scope);
        }
        assert_eq!(
            mouse_action(
                area,
                hidden,
                false,
                mouse(MouseEventKind::Down(MouseButton::Left), 5, 2)
            ),
            None
        );
    }

    #[test]
    fn wheel_only_scrolls_over_usage_table() {
        let area = Rect::new(0, 0, 80, 30);

        assert_eq!(
            mouse_action(
                area,
                SummaryCardVisibility::default(),
                false,
                mouse(MouseEventKind::ScrollDown, 10, 10),
            ),
            Some(MouseAction::ScrollDown)
        );
        assert_eq!(
            mouse_action(
                area,
                SummaryCardVisibility::default(),
                false,
                mouse(MouseEventKind::ScrollUp, 10, 2),
            ),
            None
        );
        // With budget bar at row 8, scrolling on row 8 is ignored while row 9 scrolls usage table
        assert_eq!(
            mouse_action(
                area,
                SummaryCardVisibility::default(),
                true,
                mouse(MouseEventKind::ScrollDown, 10, 8),
            ),
            None
        );
        assert_eq!(
            mouse_action(
                area,
                SummaryCardVisibility::default(),
                true,
                mouse(MouseEventKind::ScrollDown, 10, 9),
            ),
            Some(MouseAction::ScrollDown)
        );
    }

    #[test]
    fn ignores_other_mouse_events() {
        let area = Rect::new(0, 0, 80, 30);

        assert_eq!(
            mouse_action(
                area,
                SummaryCardVisibility::default(),
                false,
                mouse(MouseEventKind::Moved, 10, 10),
            ),
            None
        );
        assert_eq!(
            mouse_action(
                area,
                SummaryCardVisibility::default(),
                false,
                mouse(MouseEventKind::Down(MouseButton::Right), 10, 2),
            ),
            None
        );
    }
}
