use ratatui::layout::{Constraint, Flex, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::tui::theme;

/// Return the centered popup rect for the help overlay inside `area`.
#[cfg(test)]
#[must_use]
pub(crate) fn popup_rect(area: ratatui::layout::Rect) -> ratatui::layout::Rect {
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
    ("/", "Filter by model/provider"),
    ("j/k / ↑/↓", "Move selection / scroll table"),
    ("P / x", "Cycle theme / export view to JSON"),
    ("Mouse", "Click cards/tabs/tiles/bars, scroll"),
    ("S", "Open settings editor"),
    ("? / q", "Toggle this help / quit"),
    ("", ""),
    ("", "  Auto-refreshes · Bar durations configurable via S."),
];

/// Render the help overlay as a centered popup.
pub fn render(frame: &mut Frame) {
    let area = frame.area();
    let bindings = HELP_BINDINGS;

    // Size the popup so all lines fit inside a standard 80x24 terminal (inner.height <= 22).
    let popup_width = area.width.min(56);
    let desired_height = u16::try_from(bindings.len() + 2).unwrap_or(24);
    let popup_height = area.height.min(desired_height);

    let [popup_area] = Layout::horizontal([Constraint::Length(popup_width)])
        .flex(Flex::Center)
        .areas(
            Layout::vertical([Constraint::Length(popup_height)])
                .flex(Flex::Center)
                .areas::<1>(area)[0],
        );

    // Clear the area behind the popup
    frame.render_widget(Clear, popup_area);

    let title_style = Style::default()
        .fg(theme::cyan())
        .bg(theme::surface())
        .add_modifier(Modifier::BOLD);
    let block = Block::default()
        .title(Span::styled(
            concat!(" Help · tokemon v", env!("CARGO_PKG_VERSION"), " "),
            title_style,
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()).bg(theme::surface()))
        .style(theme::card());

    let inner = block.inner(popup_area);

    let dim_on_surface = Style::default().fg(theme::dim());
    let fg_on_surface = Style::default().fg(theme::fg());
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
