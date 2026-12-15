use ratatui::layout::{Constraint, Flex, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::tui::theme;

/// Render the help overlay as a centered popup.
pub fn render(frame: &mut Frame) {
    let area = frame.area();

    let bindings = vec![
        ("t / w / m / a", "Switch scope (Today/Week/Month/All)"),
        ("T / W / M / A", "Toggle matching summary card only"),
        ("← / →", "Cycle scope left/right"),
        ("Enter", "Drill into model sessions / period"),
        ("Esc", "Back, clear filter, or quit"),
        ("g", "Cycle group-by (model/client/both)"),
        ("h", "Toggle historical periods"),
        ("e", "Toggle sessions view"),
        ("c", "Open contribution heatmap"),
        ("v", "Open token spike chart"),
        ("s", "Cycle sort (cost/tokens/name/reqs)"),
        ("/", "Filter by model/provider"),
        ("j / ↓", "Move selection down / scroll"),
        ("k / ↑", "Move selection up / scroll"),
        ("P", "Cycle theme (Dark/Light/Colorblind)"),
        ("x", "Export current view to JSON"),
        ("Mouse", "Click cards/headers/rows, scroll"),
        ("S", "Open settings editor"),
        ("?", "Toggle this help"),
        ("q", "Quit"),
        ("", ""),
        ("", "Data refreshes every tick interval."),
        ("", "Bar durations configurable via S."),
    ];

    // Size the popup to fit all bindings cleanly (or smaller if terminal is tiny)
    let popup_width = area.width.min(56);
    #[allow(clippy::cast_possible_truncation)]
    let popup_height = area.height.min((bindings.len() as u16) + 2);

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
