use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::Span;
use ratatui::Frame;

use crate::tui::app::{App, HoverTarget};
use crate::tui::hit::{rect_contains, surface_pill_hover_style, LineBuilder};
use crate::tui::theme;

/// Minimum terminal height required to allocate the dedicated Active Filter Strip.
pub const MIN_TERMINAL_HEIGHT: u16 = 16;

/// Interactive action triggered by clicking a chip or `[Clear all]` in the Active Filter Strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FilterStripAction {
    ClearTextFilter,
    OpenClientFilter,
    ClearApiFilter,
    OpenDateRange,
    ToggleCompare,
    ClearAll,
}

/// Return `true` when any dashboard filter or compare toggle is currently active.
#[must_use]
pub(crate) fn has_active_filters(app: &App) -> bool {
    !app.applied_filter.is_empty()
        || app.has_provider_filter()
        || app.api_filter.is_some()
        || app.custom_range.is_some()
        || app.show_compare
}

fn strip_regions(area: Rect) -> (Rect, Option<Rect>) {
    if area.width >= 36 {
        let [left, right] =
            Layout::horizontal([Constraint::Min(1), Constraint::Length(12)]).areas(area);
        (left, Some(right))
    } else {
        (area, None)
    }
}

fn push_chip(
    b: &mut LineBuilder<FilterStripAction>,
    has_chip: &mut bool,
    max_width: usize,
    label: String,
    action: FilterStripAction,
) {
    let base = theme::filter_badge();
    let hover = surface_pill_hover_style(base);
    let sep_len = usize::from(*has_chip) * 2;
    let width = Span::raw(label.as_str()).width();
    if b.width() + sep_len + width <= max_width {
        if *has_chip {
            b.push_raw("  ", theme::status_bar());
        }
        b.push_action(label, base, hover, action);
        *has_chip = true;
    }
}

fn build_left_builder(app: &App, max_width: usize) -> LineBuilder<FilterStripAction> {
    let mut b = LineBuilder::new();
    b.push_raw(" Filters: ", theme::status_bar());
    let mut has_chip = false;

    if !app.applied_filter.is_empty() {
        push_chip(
            &mut b,
            &mut has_chip,
            max_width,
            format!("filter:{} ×", app.applied_filter),
            FilterStripAction::ClearTextFilter,
        );
    }
    if app.has_provider_filter() {
        if let Some(badge) = app.provider_filter_badge() {
            push_chip(
                &mut b,
                &mut has_chip,
                max_width,
                badge,
                FilterStripAction::OpenClientFilter,
            );
        }
    }
    if let Some(ref api) = app.api_filter {
        push_chip(
            &mut b,
            &mut has_chip,
            max_width,
            format!("api:{api} ×"),
            FilterStripAction::ClearApiFilter,
        );
    }
    if let Some(ref range) = app.custom_range {
        push_chip(
            &mut b,
            &mut has_chip,
            max_width,
            format!("{} ×", range.compact_badge()),
            FilterStripAction::OpenDateRange,
        );
    }
    if app.show_compare {
        push_chip(
            &mut b,
            &mut has_chip,
            max_width,
            "compare ×".to_string(),
            FilterStripAction::ToggleCompare,
        );
    }
    b
}

fn build_clear_builder() -> LineBuilder<FilterStripAction> {
    let base = Style::default().fg(theme::dim()).bg(theme::surface());
    let hover = surface_pill_hover_style(base);
    let mut b = LineBuilder::new();
    b.push_action("[Clear all]", base, hover, FilterStripAction::ClearAll);
    b.push_raw(" ", theme::status_bar());
    b
}

/// Render the 1-line Active Filter Strip across `area`.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    if area.width == 0 || area.height == 0 || !has_active_filters(app) {
        return;
    }
    let fill = ratatui::widgets::Block::default().style(theme::status_bar());
    frame.render_widget(fill, area);

    let hovered = match app.hovered {
        Some(HoverTarget::FilterStrip(act)) => Some(act),
        _ => None,
    };
    let (left, right_opt) = strip_regions(area);
    let left_line = build_left_builder(app, usize::from(left.width))
        .into_line(hovered.as_ref(), Alignment::Left);
    frame.render_widget(left_line, left);

    if let Some(right) = right_opt {
        let right_line = build_clear_builder().into_line(hovered.as_ref(), Alignment::Right);
        frame.render_widget(right_line, right);
    }
}

/// Resolve a left click inside the Active Filter Strip.
#[must_use]
pub(crate) fn hit_test(area: Rect, app: &App, col: u16, row: u16) -> Option<FilterStripAction> {
    if !rect_contains(area, col, row) || !has_active_filters(app) {
        return None;
    }
    let (left, right_opt) = strip_regions(area);
    if let Some(right) = right_opt {
        if rect_contains(right, col, row) {
            return build_clear_builder().hit_at(right, Alignment::Right, col, row);
        }
    }
    if rect_contains(left, col, row) {
        return build_left_builder(app, usize::from(left.width)).hit_at(
            left,
            Alignment::Left,
            col,
            row,
        );
    }
    None
}

/// Resolve pointer hover inside the Active Filter Strip.
#[must_use]
pub(crate) fn hover_at(area: Rect, app: &App, col: u16, row: u16) -> Option<FilterStripAction> {
    hit_test(area, app, col, row)
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;
    use crate::config::Config;
    use crate::tui::app::Scope;
    use crate::tui::views::date_range::DatePreset;

    #[test]
    fn active_filter_strip_renders_cyan_chips_and_hits_clear_all() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        theme::set_theme(crate::config::TuiTheme::Dark);
        let mut app = App::new_sample(&Config::default(), Scope::Month);
        assert!(!has_active_filters(&app));

        app.applied_filter = "sonnet".to_string();
        app.disabled_providers.insert("codex".to_string());
        app.api_filter = Some("Anthropic".to_string());
        app.custom_range = Some(DatePreset::ThisWeek.resolve(chrono::Utc::now().date_naive()));
        app.show_compare = true;
        assert!(has_active_filters(&app));

        let area = Rect::new(0, 0, 120, 1);
        let mut terminal = Terminal::new(TestBackend::new(120, 1)).unwrap();
        terminal.draw(|f| render(f, area, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let row: String = (0..120).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(row.contains("Filters:"), "{row}");
        assert!(row.contains("filter:sonnet ×"), "{row}");
        assert!(row.contains("clients:4/5"), "{row}");
        assert!(row.contains("api:Anthropic ×"), "{row}");
        assert!(row.contains("compare ×"), "{row}");
        assert!(row.contains("[Clear all]"), "{row}");

        let find_x = |needle: &str| -> u16 {
            let idx = row.find(needle).expect("needle in filter strip");
            u16::try_from(row[..idx].chars().count()).unwrap() + 1
        };
        let fx = find_x("filter:sonnet ×");
        assert_eq!(buf[(fx, 0)].fg, theme::cyan());
        assert_eq!(
            hit_test(area, &app, fx, 0),
            Some(FilterStripAction::ClearTextFilter)
        );
        assert_eq!(
            hit_test(area, &app, find_x("clients:4/5"), 0),
            Some(FilterStripAction::OpenClientFilter)
        );
        assert_eq!(
            hit_test(area, &app, find_x("api:Anthropic ×"), 0),
            Some(FilterStripAction::ClearApiFilter)
        );
        assert_eq!(
            hit_test(area, &app, find_x("compare ×"), 0),
            Some(FilterStripAction::ToggleCompare)
        );
        assert_eq!(
            hit_test(area, &app, find_x("[Clear all]"), 0),
            Some(FilterStripAction::ClearAll)
        );
    }
}
