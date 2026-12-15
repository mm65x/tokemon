use ratatui::layout::{Constraint, Flex, Layout};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::tui::theme;

/// Render the help overlay as a centered popup.
pub fn render(frame: &mut Frame) {
    let area = frame.area();

    let bindings = [
        ("t / w / m / a", "Switch scope (Today/Week/Month/All)"),
        ("T / W / M / A", "Toggle matching summary card only"),
        ("← / →", "Cycle scope left/right"),
        ("d", "Open custom date range picker"),
        ("D", "Toggle period-over-period compare"),
        ("p", "Filter providers (multi-select)"),
        ("g", "Cycle group-by (model/client/both)"),
        ("h", "Toggle historical periods"),
        ("e", "Toggle sessions view"),
        ("c / v", "Contribution heatmap / spike chart"),
        ("s", "Cycle sort (cost/tokens/name/reqs)"),
        ("/", "Filter by model/provider"),
        ("j/k / ↑/↓", "Scroll table down/up"),
        ("Mouse", "Click scope cards / scroll table"),
        ("S", "Open settings editor"),
        ("?", "Toggle this help"),
        ("Esc / q", "Back, clear filter, or quit"),
        ("", ""),
        ("", "  Data refreshes every tick interval."),
        ("", "  Bar durations configurable via S."),
    ];

    // Size the popup so all lines fit inside a standard 80x24 terminal (inner.height <= 22).
    let popup_width = area.width.min(56);
    let desired_height = u16::try_from(bindings.len() + 2).unwrap_or(22);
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

    let block = Block::default()
        .title(Span::styled(
            concat!(" Help · tokemon v", env!("CARGO_PKG_VERSION"), " "),
            theme::header(),
        ))
        .borders(Borders::ALL)
        .border_style(theme::border().fg(theme::ACCENT))
        .style(theme::card());

    let inner = block.inner(popup_area);

    let lines: Vec<Line> = bindings
        .iter()
        .map(|(key, desc)| {
            if key.is_empty() {
                Line::from(Span::styled(*desc, theme::text_dim()))
            } else {
                Line::from(vec![
                    Span::styled(format!("  {key:<13}"), theme::status_key()),
                    Span::styled(format!(" {desc}"), theme::text()),
                ])
            }
        })
        .collect();

    let paragraph = Paragraph::new(lines);

    frame.render_widget(block, popup_area);
    frame.render_widget(paragraph, inner);
}
