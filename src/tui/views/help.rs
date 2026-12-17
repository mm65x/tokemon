use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::tui::hit::{block_top_title_area, rect_contains, surface_pill_hover_style, LineBuilder};
use crate::tui::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseAction {
    HoverClose(bool),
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

const HELP_BINDINGS: &[(&str, &str)] = &[
    ("t / w / m / a", "Switch scope (Today/Week/Month/All)"),
    ("T / W / M / A", "Toggle matching summary card only"),
    ("← / →", "Cycle scope left/right"),
    ("Enter / Esc", "Drill in, back, clear filter, or quit"),
    ("d", "Open custom date range picker"),
    ("D", "Toggle period-over-period compare"),
    ("p", "Filter providers (multi-select)"),
    ("g / s", "Cycle group-by / sort order"),
    ("h / e", "Toggle historical periods / sessions"),
    ("c / v", "Contribution heatmap / spike chart"),
    ("i / I", "Open 24×7 activity profile (in/full)"),
    ("1 / 2 / 3", "Cycle bento tile views"),
    ("z", "Toggle multi-tile bento / zen mode"),
    ("h/j/k/l", "Move cursor in heatmap (or click)"),
    ("/ / :", "Filter or :cmd (:update, :theme)"),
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
    render_with_hover(frame, false);
}

/// Render the help overlay with pointer hover feedback on its `[×]` close control.
pub fn render_with_hover(frame: &mut Frame, close_hovered: bool) {
    let area = frame.area();
    let bindings = HELP_BINDINGS;

    let popup_area = popup_rect(area);

    // Clear the area behind the popup
    frame.render_widget(Clear, popup_area);

    let title_style = Style::default()
        .fg(theme::cyan())
        .bg(theme::surface())
        .add_modifier(Modifier::BOLD);
    let hovered = close_hovered.then_some(());
    let mut block = Block::default()
        .title(Span::styled(
            concat!(" Help · tokemon v", env!("CARGO_PKG_VERSION"), " "),
            title_style,
        ))
        .borders(Borders::ALL)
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

    let paragraph = Paragraph::new(lines).style(theme::card());

    frame.render_widget(block, popup_area);
    frame.render_widget(paragraph, inner);
}

/// Resolve a pointer event over the help modal (`[×]` hover/click, or click anywhere to close).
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
        MouseEventKind::Down(MouseButton::Left)
            if rect_contains(popup_area, event.column, event.row) =>
        {
            Some(MouseAction::Close)
        }
        MouseEventKind::Down(MouseButton::Left) => Some(MouseAction::Close),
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
}
