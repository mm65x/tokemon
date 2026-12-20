use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::tui::hit::{block_top_title_area, rect_contains, surface_pill_hover_style, LineBuilder};
use crate::tui::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseAction {
    HoverClose(bool),
    ScrollUp,
    ScrollDown,
    Close,
}

/// Return the centered popup rect for the help overlay inside `area`.
#[must_use]
pub(crate) fn popup_rect(area: Rect) -> Rect {
    let popup_width = area.width.min(56);
    #[allow(clippy::cast_possible_truncation)]
    let popup_height = area.height.min((HELP_BINDINGS.len() as u16) + 2);
    let [popup_area] = Layout::horizontal([Constraint::Length(popup_width)])
        .flex(Flex::Center)
        .areas(
            Layout::vertical([Constraint::Length(popup_height)])
                .flex(Flex::Center)
                .areas::<1>(area)[0],
        );
    popup_area
}

fn build_close_control() -> LineBuilder<()> {
    let base = Style::default().fg(theme::dim()).bg(theme::surface());
    let hover = surface_pill_hover_style(base);
    let mut b = LineBuilder::new();
    b.push_raw(" ", base);
    b.push_action("[×]", base, hover, ());
    b.push_raw(" ", base);
    b
}

/// Visible body row capacity for the help overlay inside `area`.
#[must_use]
pub(crate) fn visible_rows_capacity(area: Rect) -> usize {
    usize::from(
        Block::default()
            .borders(Borders::ALL)
            .inner(popup_rect(area))
            .height,
    )
}

/// Maximum vertical scroll offset for the help overlay inside `area`.
#[must_use]
pub(crate) fn max_scroll_offset(area: Rect) -> usize {
    HELP_BINDINGS
        .len()
        .saturating_sub(visible_rows_capacity(area))
}

const HELP_BINDINGS: &[(&str, &str)] = &[
    ("t / w / m / a", "Switch scope (Today/Week/Month/All)"),
    ("T / W / M / A", "Toggle matching summary card only"),
    ("← / →", "Cycle scope left/right"),
    ("Enter / Esc", "Drill in, back, or clear filters"),
    ("d", "Open custom date range picker"),
    ("D", "Toggle period-over-period compare"),
    ("p", "Filter clients (multi-select)"),
    ("g / s", "Cycle group-by / sort order"),
    ("h / e", "Toggle historical periods / sessions"),
    ("c / v", "Heatmap / Spikes view"),
    ("i / I", "24×7 Profile (inline / full)"),
    ("1 / 2 / 3", "Cycle bento tile views"),
    ("z", "Toggle multi-tile bento / zen mode"),
    ("h/j/k/l", "Move cursor in heatmap (or click)"),
    ("/ / :", "Filter or :cmd (:update, :login, :theme)"),
    ("j/k / ↑/↓", "Move selection / scroll table"),
    ("P / x", "Cycle theme / export view to JSON"),
    ("Mouse", "Click cards/tabs/tiles/bars, scroll"),
    ("S", "Open settings editor"),
    ("? / q", "Toggle this help / quit"),
    ("", ""),
    ("", "  Click/key close · Bar durations configurable via S."),
];

/// Render the help overlay as a centered popup.
#[allow(dead_code)]
pub fn render(frame: &mut Frame) {
    render_with_hover_and_scroll(frame, false, 0);
}

/// Render the help overlay with pointer hover feedback on its `[×]` close control.
#[cfg_attr(not(test), allow(dead_code))]
pub fn render_with_hover(frame: &mut Frame, close_hovered: bool) {
    render_with_hover_and_scroll(frame, close_hovered, 0);
}

/// Render the help overlay with pointer hover feedback and vertical scroll offset.
pub fn render_with_hover_and_scroll(frame: &mut Frame, close_hovered: bool, scroll: usize) {
    let area = frame.area();
    let bindings = HELP_BINDINGS;

    let popup_area = popup_rect(area);

    // Clear the area behind the popup
    frame.render_widget(Clear, popup_area);

    let visible = visible_rows_capacity(area);
    let total = bindings.len();
    let scroll_clamped = scroll.min(total.saturating_sub(visible));

    let mut title_spans = vec![Span::styled(
        concat!(" Help · tokemon v", env!("CARGO_PKG_VERSION"), " "),
        theme::surface_header(),
    )];
    if visible > 0 && total > visible {
        let first = scroll_clamped + 1;
        let last = (scroll_clamped + visible).min(total);
        title_spans.push(Span::styled(
            format!("({first}–{last}/{total}) "),
            Style::default().fg(theme::dim()).bg(theme::surface()),
        ));
    }
    let hovered = close_hovered.then_some(());
    let mut block = Block::default()
        .title(Line::from(title_spans))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme::accent()).bg(theme::surface()))
        .style(theme::card());
    if popup_area.width >= 20 {
        block =
            block.title_top(build_close_control().into_line(hovered.as_ref(), Alignment::Right));
    }

    let inner = block.inner(popup_area);

    let dim_on_surface = Style::default().fg(theme::dim()).bg(theme::surface());
    let fg_on_surface = Style::default().fg(theme::fg()).bg(theme::surface());
    let lines: Vec<Line> = bindings
        .iter()
        .map(|(key, desc)| {
            if key.is_empty() {
                Line::from(Span::styled(*desc, dim_on_surface))
            } else {
                Line::from(vec![
                    Span::styled(format!("  {key:<13}"), theme::status_key()),
                    Span::styled(format!(" {desc}"), fg_on_surface),
                ])
            }
        })
        .collect();

    #[allow(clippy::cast_possible_truncation)]
    let paragraph = Paragraph::new(lines)
        .style(theme::card())
        .scroll((scroll_clamped as u16, 0));

    frame.render_widget(block, popup_area);
    frame.render_widget(paragraph, inner);
}

/// Resolve a pointer event over the help modal (`[×]` hover/click, wheel scroll, or click to close).
#[must_use]
pub(crate) fn mouse_action(area: Rect, event: MouseEvent) -> Option<MouseAction> {
    let popup_area = popup_rect(area);
    if popup_area.width >= 20 && event.row == popup_area.y {
        let on_close = build_close_control()
            .hit_at(
                block_top_title_area(popup_area),
                Alignment::Right,
                event.column,
                event.row,
            )
            .is_some();
        if on_close {
            return match event.kind {
                MouseEventKind::Moved => Some(MouseAction::HoverClose(true)),
                MouseEventKind::Down(MouseButton::Left) => Some(MouseAction::Close),
                _ => None,
            };
        }
    }
    match event.kind {
        MouseEventKind::Moved => Some(MouseAction::HoverClose(false)),
        MouseEventKind::ScrollUp if rect_contains(popup_area, event.column, event.row) => {
            Some(MouseAction::ScrollUp)
        }
        MouseEventKind::ScrollDown if rect_contains(popup_area, event.column, event.row) => {
            Some(MouseAction::ScrollDown)
        }
        MouseEventKind::Down(MouseButton::Left | MouseButton::Right) => Some(MouseAction::Close),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    #[test]
    fn help_close_control_renders_with_hover_and_hits_cleanly() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let area = Rect::new(0, 0, 80, 26);
        let mut terminal = Terminal::new(TestBackend::new(80, 26)).unwrap();
        terminal.draw(|f| render_with_hover(f, true)).unwrap();

        let popup = popup_rect(area);
        let buf = terminal.backend().buffer();
        let top_row: String = (0..80).map(|x| buf[(x, popup.y)].symbol()).collect();
        let close_byte = top_row.find("[×]").expect("[×]");
        let close_x = u16::try_from(top_row[..close_byte].chars().count()).unwrap() + 1;

        assert_eq!(
            mouse_action(
                area,
                MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: close_x,
                    row: popup.y,
                    modifiers: KeyModifiers::NONE,
                }
            ),
            Some(MouseAction::HoverClose(true))
        );
        assert_eq!(
            mouse_action(
                area,
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: close_x,
                    row: popup.y,
                    modifiers: KeyModifiers::NONE,
                }
            ),
            Some(MouseAction::Close)
        );
        assert_eq!(
            mouse_action(
                area,
                MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: popup.x + 2,
                    row: popup.y + 2,
                    modifiers: KeyModifiers::NONE,
                }
            ),
            Some(MouseAction::HoverClose(false))
        );
    }

    #[test]
    fn help_short_terminal_renders_scroll_indicator_and_scrolls_actions() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let short = Rect::new(0, 0, 80, 14);
        assert!(max_scroll_offset(short) > 0);

        let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
        terminal
            .draw(|f| render_with_hover_and_scroll(f, false, 2))
            .unwrap();
        let popup = popup_rect(short);
        let buf = terminal.backend().buffer();
        let top_row: String = (0..80).map(|x| buf[(x, popup.y)].symbol()).collect();
        assert!(top_row.contains("(3–"), "{top_row}");
        assert_eq!(
            mouse_action(
                short,
                MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: popup.x + 2,
                    row: popup.y + 2,
                    modifiers: KeyModifiers::NONE,
                }
            ),
            Some(MouseAction::ScrollDown)
        );
    }
}
