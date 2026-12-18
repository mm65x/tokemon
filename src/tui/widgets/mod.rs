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

/// Width reserved for the Y-axis tick label (`6` chars) plus vertical `│` rule (`1` char).
pub(crate) const Y_AXIS_GUTTER_WIDTH: usize = 7;

/// Return the Y-axis gutter width when `inner_width` has room for `min_plot_width` plus the gutter.
#[must_use]
pub(crate) fn y_axis_gutter_width(inner_width: usize, min_plot_width: usize) -> usize {
    if inner_width >= min_plot_width + Y_AXIS_GUTTER_WIDTH {
        Y_AXIS_GUTTER_WIDTH
    } else {
        0
    }
}

/// Format a compact (`<= 6` char) Y-axis tick label in either active display currency or tokens.
#[must_use]
pub(crate) fn format_y_axis_tick(val: f64, is_cost: bool) -> String {
    if is_cost {
        let spec = crate::currency::active();
        let converted = if val.is_finite() && val > 0.0 {
            crate::currency::convert_usd(val, spec.rate_per_usd)
        } else {
            0.0
        };
        let prefix = spec.prefix();
        let sym = prefix.trim_end();
        let compact = if converted <= 0.0 {
            format!("{sym}0")
        } else if converted >= 1_000_000.0 {
            let m = converted / 1_000_000.0;
            if m < 10.0 && sym.chars().count() + 5 <= 6 {
                format!("{sym}{m:.1}M")
            } else {
                format!("{sym}{m:.0}M")
            }
        } else if converted >= 1_000.0 {
            let k = converted / 1_000.0;
            if k < 10.0 && sym.chars().count() + 5 <= 6 {
                format!("{sym}{k:.1}K")
            } else {
                format!("{sym}{k:.0}K")
            }
        } else {
            let raw = crate::render::format_cost(val);
            if raw.chars().count() <= 6 {
                raw
            } else if converted < 0.01 {
                format!("{sym}{converted:.2}")
            } else {
                format!("{sym}{converted:.0}")
            }
        };
        if compact.chars().count() <= 6 {
            compact
        } else {
            compact.chars().take(6).collect()
        }
    } else {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = if val.is_finite() && val > 0.0 {
            val.round() as u64
        } else {
            0
        };
        let s = crate::render::format_tokens_short(n);
        if s.chars().count() <= 6 {
            s
        } else if n >= 1_000_000_000 {
            #[allow(clippy::cast_precision_loss)]
            let b = (n as f64) / 1e9;
            format!("{b:.0}B").chars().take(6).collect()
        } else {
            s.chars().take(6).collect()
        }
    }
}

/// Render 8-step vertical bars with an optional left Y-axis scale (`top`, `mid`, `0`).
#[must_use]
pub(crate) fn render_vertical_bars_with_y_axis(
    values: &[(f64, Color)],
    inner_width: usize,
    height: usize,
    gutter_w: usize,
    is_cost: bool,
    selected_idx: Option<usize>,
    hovered_idx: Option<usize>,
) -> Vec<Line<'static>> {
    if gutter_w == 0 || inner_width <= gutter_w {
        return render_vertical_bars_colored(
            values,
            inner_width,
            height,
            selected_idx,
            hovered_idx,
        );
    }
    let plot_w = inner_width - gutter_w;
    let bar_lines = render_vertical_bars_colored(values, plot_w, height, selected_idx, hovered_idx);
    let max_val = values.iter().map(|&(v, _)| v).fold(0.0_f64, f64::max);
    let label_w = gutter_w.saturating_sub(1);
    let axis_style = Style::default().fg(theme::dim()).bg(theme::bg());
    let mid_row = (height >= 4).then_some(height / 2);

    bar_lines
        .into_iter()
        .enumerate()
        .map(|(row_idx, line)| {
            let tick = if max_val > 0.0 && row_idx == 0 {
                format_y_axis_tick(max_val, is_cost)
            } else if max_val > 0.0 && mid_row == Some(row_idx) {
                format_y_axis_tick(max_val / 2.0, is_cost)
            } else if row_idx + 1 == height && height >= 2 {
                format_y_axis_tick(0.0, is_cost)
            } else {
                String::new()
            };
            let mut spans = Vec::with_capacity(line.spans.len() + 1);
            spans.push(Span::styled(format!("{tick:>label_w$}│"), axis_style));
            spans.extend(line.spans);
            Line::from(spans)
        })
        .collect()
}

/// Build compact `■ Provider` legend spans ranked by frequency within `max_width`.
#[must_use]
pub(crate) fn dominant_provider_legend_spans<'a>(
    providers: impl Iterator<Item = Option<&'a str>>,
    max_items: usize,
    max_width: usize,
) -> Vec<Span<'static>> {
    use std::collections::BTreeMap;

    if max_items == 0 || max_width < 4 {
        return Vec::new();
    }
    let mut counts: BTreeMap<&'a str, usize> = BTreeMap::new();
    for prov in providers.flatten() {
        let trimmed = prov.trim();
        if !trimmed.is_empty() {
            *counts.entry(trimmed).or_default() += 1;
        }
    }
    if counts.is_empty() {
        return Vec::new();
    }
    let mut ranked: Vec<(&'a str, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

    let dim = theme::text_dim();
    let mut spans = Vec::new();
    let mut used = 0_usize;
    for (name, _) in ranked.into_iter().take(max_items) {
        let sep_w = if spans.is_empty() { 0 } else { 2 };
        let item_w = sep_w + 2 + name.chars().count();
        if used + item_w > max_width {
            continue;
        }
        if sep_w > 0 {
            spans.push(Span::styled("  ", dim));
        }
        spans.push(Span::styled(
            "■",
            Style::default()
                .fg(theme::provider_color(name))
                .bg(theme::bg()),
        ));
        spans.push(Span::styled(format!(" {name}"), dim));
        used += item_w;
    }
    spans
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
