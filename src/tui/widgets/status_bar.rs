use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use crate::tui::app::{App, FullscreenView};
use crate::tui::theme;

/// Render the bottom status bar with keybinding hints or filter input.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    // Fill the background with surface colour
    let bg = ratatui::widgets::Block::default().style(theme::status_bar());
    frame.render_widget(bg, area);

    if app.filter_active {
        // Show filter input
        let line = Line::from(vec![
            Span::styled("/", theme::status_key()),
            Span::styled(&app.filter_text, theme::text_bold()),
            Span::styled("█", theme::status_key()), // cursor
        ]);
        frame.render_widget(line, area);
        return;
    }

    // Show warning if one is active (overrides keybinding hints)
    if let Some(warning) = app.active_warning() {
        let warning_style = Style::default()
            .fg(theme::YELLOW)
            .bg(theme::SURFACE)
            .add_modifier(Modifier::BOLD);
        let line = Line::from(vec![
            Span::styled("⚠ ", warning_style),
            Span::styled(warning.to_string(), warning_style),
        ]);
        frame.render_widget(line, area);
        return;
    }

    let max_width = usize::from(area.width);
    let mut spans: Vec<Span> = Vec::new();
    let (mut used_width, has_badge) = push_leading_badges(&mut spans, app, max_width);

    // Reserve space for pinned trailing `? help  q quit` hints
    let pinned: [(&str, &str); 2] = [("?", "help"), ("q", "quit")];
    let pinned_width: usize = pinned
        .iter()
        .enumerate()
        .map(|(i, (k, d))| usize::from(i > 0) * 2 + k.chars().count() + 1 + d.chars().count())
        .sum();

    let sep = " │ ";
    let sep_width = sep.chars().count();
    let include_pinned =
        used_width + usize::from(has_badge) * sep_width + pinned_width <= max_width;

    if has_badge && used_width + sep_width <= max_width {
        spans.push(Span::styled(sep, theme::status_bar()));
        used_width += sep_width;
    }

    let sort_label = format!("sort:{}", app.sort_order.label());
    let group_label = format!("group:{}", app.group_by.label());
    let compare_label = if app.show_compare {
        "compare:on"
    } else {
        "compare"
    };
    let bindings: Vec<(&str, &str)> = if app.fullscreen == FullscreenView::None {
        vec![
            ("t/w/m/a", "scope"),
            ("d", "dates"),
            ("D", compare_label),
            ("p", "providers"),
            ("g", &group_label),
            ("h", "history"),
            ("e", "sessions"),
            ("s", &sort_label),
            ("/", "filter"),
            ("T/W/M/A", "cards"),
            ("c", "calendar"),
            ("v", "spikes"),
            ("j/k", "scroll"),
            ("S", "settings"),
        ]
    } else {
        vec![("c", "calendar"), ("v", "spikes"), ("Esc", "dashboard")]
    };

    let reserve_for_pinned = if include_pinned { pinned_width + 2 } else { 0 };
    let hint_limit = max_width.saturating_sub(reserve_for_pinned);
    let mut added_hints = 0usize;

    for (key, desc) in &bindings {
        let gap = if added_hints > 0 { 2 } else { 0 };
        let item_w = key.chars().count() + 1 + desc.chars().count();
        if used_width + gap + item_w > hint_limit {
            break;
        }
        if gap > 0 {
            spans.push(Span::styled("  ", theme::status_bar()));
            used_width += gap;
        }
        spans.push(Span::styled(*key, theme::status_key()));
        spans.push(Span::styled(format!(" {desc}"), theme::status_bar()));
        used_width += item_w;
        added_hints += 1;
    }

    if include_pinned {
        if added_hints > 0 && used_width + 2 + pinned_width <= max_width {
            spans.push(Span::styled("  ", theme::status_bar()));
        }
        for (i, (key, desc)) in pinned.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled("  ", theme::status_bar()));
            }
            spans.push(Span::styled(*key, theme::status_key()));
            spans.push(Span::styled(format!(" {desc}"), theme::status_bar()));
        }
    }

    let line = Line::from(spans);
    frame.render_widget(line, area);
}

fn push_leading_badges(spans: &mut Vec<Span<'_>>, app: &App, max_width: usize) -> (usize, bool) {
    let mut used = 0usize;
    let mut has_badge = false;
    let mut push = |text: String, style: Style| {
        let gap = usize::from(has_badge);
        let len = text.chars().count();
        if used + gap + len > max_width {
            return;
        }
        if has_badge {
            spans.push(Span::styled(" ", theme::status_bar()));
            used += 1;
        }
        spans.push(Span::styled(text, style));
        used += len;
        has_badge = true;
    };

    let bold_badge = |fg| {
        Style::default()
            .fg(fg)
            .bg(theme::SURFACE)
            .add_modifier(Modifier::BOLD)
    };

    if !app.applied_filter.is_empty() {
        push(
            format!("filter:{}", app.applied_filter),
            bold_badge(theme::YELLOW),
        );
    }
    if let Some(badge) = app.provider_filter_badge() {
        push(badge, bold_badge(theme::YELLOW));
    }
    if app.show_compare {
        push("cmp".to_string(), bold_badge(theme::GREEN));
    }
    if let Some(ref range) = app.custom_range {
        push(range.compact_badge(), bold_badge(theme::CYAN));
    }

    (used, has_badge)
}
