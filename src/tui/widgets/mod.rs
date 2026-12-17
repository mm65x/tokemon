pub mod activity_profile;
pub mod bento;
pub mod budget_bar;
pub mod filter_strip;
pub mod header;
pub mod heatmap;
pub mod spike_chart;
pub mod status_bar;
pub mod summary_cards;
pub mod usage_table;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::app::FullscreenView;
use crate::tui::hit::{default_hover_style, LineBuilder};
use crate::tui::theme;

/// Interactive top-border actions shared across all fullscreen views.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FullscreenControl {
    Switch(FullscreenView),
    Close,
}

/// Build the top-right switcher & back control line for fullscreen views.
#[must_use]
pub(crate) fn build_fullscreen_controls(
    active: FullscreenView,
    available_width: u16,
    min_width_for_tabs: u16,
) -> LineBuilder<FullscreenControl> {
    let mut b = LineBuilder::new();
    let dim = theme::text_dim();
    let tab_style = |view: FullscreenView| {
        if active == view {
            Style::default()
                .fg(theme::accent())
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD)
        } else {
            dim
        }
    };
    let hover = |base: Style| default_hover_style(base);

    b.push_raw(" ", dim);
    if available_width >= min_width_for_tabs {
        b.push_action(
            "Heatmap",
            tab_style(FullscreenView::Heatmap),
            hover(tab_style(FullscreenView::Heatmap)),
            FullscreenControl::Switch(FullscreenView::Heatmap),
        );
        b.push_raw(" │ ", dim);
        b.push_action(
            "Spikes",
            tab_style(FullscreenView::SpikeChart),
            hover(tab_style(FullscreenView::SpikeChart)),
            FullscreenControl::Switch(FullscreenView::SpikeChart),
        );
        b.push_raw(" │ ", dim);
        b.push_action(
            "24×7",
            tab_style(FullscreenView::ActivityProfile),
            hover(tab_style(FullscreenView::ActivityProfile)),
            FullscreenControl::Switch(FullscreenView::ActivityProfile),
        );
        b.push_raw("  ", dim);
    }
    let back_style = Style::default()
        .fg(theme::fg())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    b.push_action(
        "[← Esc]",
        back_style,
        hover(back_style),
        FullscreenControl::Close,
    );
    b.push_raw(" ", dim);
    b
}

/// Geometry `(cell_w, bar_chars, gap_chars, pad_left)` for evenly spaced vertical bar columns.
#[must_use]
pub(crate) fn vertical_bar_geometry(
    width: usize,
    col_count: usize,
) -> Option<(usize, usize, usize, usize)> {
    if col_count == 0 || width == 0 {
        return None;
    }
    let cell_w = (width / col_count).max(1);
    let bar_chars = if cell_w >= 3 { cell_w - 1 } else { 1 };
    let gap_chars = cell_w.saturating_sub(bar_chars);
    let used_w = col_count * cell_w;
    let pad_left = width.saturating_sub(used_w) / 2;
    Some((cell_w, bar_chars, gap_chars, pad_left))
}

/// Map a relative X coordinate inside a vertical bar chart to a column slot index.
#[must_use]
pub(crate) fn vertical_bar_slot_at(width: usize, col_count: usize, rel_x: usize) -> Option<usize> {
    let (cell_w, _, _, pad_left) = vertical_bar_geometry(width, col_count)?;
    let offset = rel_x.checked_sub(pad_left)?;
    let slot = offset / cell_w;
    (slot < col_count).then_some(slot)
}

/// Shared 8-step vertical block bar renderer (`▁..█` + Light-theme-safe `·` baseline)
/// used by both inline Bento Velocity charts and the fullscreen Velocity/Spikes view.
#[must_use]
pub(crate) fn render_vertical_bars_colored(
    values: &[(f64, Color)],
    width: usize,
    height: usize,
    selected_idx: Option<usize>,
    hovered_idx: Option<usize>,
) -> Vec<Line<'static>> {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let Some((_, bar_chars, gap_chars, pad_left)) = vertical_bar_geometry(width, values.len())
    else {
        return vec![Line::from(""); height];
    };
    if height == 0 {
        return Vec::new();
    }
    let max_val = values.iter().map(|&(v, _)| v).fold(0.0_f64, f64::max);
    let col_count = values.len();
    let empty_color = theme::empty_cell_color();

    let mut rows = Vec::with_capacity(height);
    for row_idx in 0..height {
        let row_from_bottom = height - 1 - row_idx;
        let mut spans = Vec::with_capacity(col_count * 2 + 1);
        if pad_left > 0 {
            spans.push(Span::styled(" ".repeat(pad_left), theme::text()));
        }
        for (slot_idx, &(val, slot_color)) in values.iter().enumerate() {
            let norm = if max_val > 0.0 {
                (val / max_val) * (height as f64)
            } else {
                0.0
            };
            let fill = (norm - row_from_bottom as f64).clamp(0.0, 1.0);
            let ch = if fill <= 0.0 {
                if row_from_bottom == 0 && max_val > 0.0 {
                    '·'
                } else {
                    ' '
                }
            } else {
                let idx = ((fill * 8.0).ceil() as usize).saturating_sub(1).min(7);
                BLOCKS[idx]
            };
            let is_selected = selected_idx == Some(slot_idx);
            let is_hovered = hovered_idx == Some(slot_idx);
            let style = if ch == ' ' {
                if is_hovered {
                    Style::default().bg(theme::surface_hover())
                } else {
                    theme::text()
                }
            } else if ch == '·' && !is_selected && !is_hovered {
                Style::default().fg(empty_color).bg(theme::bg())
            } else if is_selected {
                Style::default()
                    .fg(theme::yellow())
                    .bg(if is_hovered {
                        theme::surface_hover()
                    } else {
                        theme::bg()
                    })
                    .add_modifier(Modifier::BOLD)
            } else if is_hovered {
                Style::default()
                    .fg(theme::fg_bright())
                    .bg(theme::surface_hover())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(slot_color).bg(theme::bg())
            };
            spans.push(Span::styled(
                std::iter::repeat_n(ch, bar_chars).collect::<String>(),
                style,
            ));
            if gap_chars > 0 {
                spans.push(Span::styled(" ".repeat(gap_chars), theme::text()));
            }
        }
        rows.push(Line::from(spans));
    }
    rows
}

/// Infer a display-ready API provider label for a raw model identifier, falling back to `"Other"`.
#[must_use]
pub(crate) fn api_provider_label(raw_model: &str) -> &'static str {
    let provider = crate::display::infer_api_provider(raw_model);
    if provider.is_empty() {
        "Other"
    } else {
        provider
    }
}

/// Infer a display-ready API provider name for a record, falling back to `"Other"`.
#[must_use]
pub(crate) fn provider_name(record: &crate::types::Record) -> String {
    api_provider_label(record.model.as_deref().unwrap_or("")).to_string()
}

/// Map a token count relative to `max_tokens` onto a `0..=4` visual intensity level.
#[must_use]
pub(crate) fn intensity_level(tokens: u64, max_tokens: u64) -> u8 {
    if tokens == 0 || max_tokens == 0 {
        return 0;
    }
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let level = ((tokens as f64 / max_tokens as f64).sqrt() * 4.0).ceil() as u8;
    level.clamp(1, 4)
}
