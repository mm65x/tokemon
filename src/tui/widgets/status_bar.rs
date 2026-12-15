use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use crate::tui::app::{App, FullscreenView};
use crate::tui::theme;

/// Render the bottom status bar with keybinding hints, confirmation toasts, or filter input.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    // Fill the background with surface colour
    let bg = ratatui::widgets::Block::default().style(theme::status_bar());
    frame.render_widget(bg, area);

    if app.filter_active {
        // Show filter input
        let filter_input_style = Style::default()
            .fg(theme::fg_bright())
            .bg(theme::surface())
            .add_modifier(Modifier::BOLD);
        let line = Line::from(vec![
            Span::styled("/", theme::status_key()),
            Span::styled(&app.filter_text, filter_input_style),
            Span::styled("█", theme::status_key()), // cursor
        ]);
        frame.render_widget(line, area);
        return;
    }

    // Show warning if one is active (overrides keybinding hints)
    if let Some(warning) = app.active_warning() {
        let warning_style = Style::default()
            .fg(theme::yellow())
            .bg(theme::surface())
            .add_modifier(Modifier::BOLD);
        let line = Line::from(vec![
            Span::styled("⚠ ", warning_style),
            Span::styled(warning.to_string(), warning_style),
        ]);
        frame.render_widget(line, area);
        return;
    }

    // Show confirmation toast if one is active
    if let Some(notice) = app.active_notice() {
        let notice_style = Style::default()
            .fg(theme::green())
            .bg(theme::surface())
            .add_modifier(Modifier::BOLD);
        let line = Line::from(vec![
            Span::styled("✓ ", notice_style),
            Span::styled(notice.to_string(), notice_style),
        ]);
        frame.render_widget(line, area);
        return;
    }

    let max_width = usize::from(area.width);
    let mut spans: Vec<Span> = Vec::new();
    let (mut used_width, has_badge) = push_leading_badges(&mut spans, app, max_width);
    let sep = " │ ";
    let sep_width = sep.chars().count();
    if has_badge && used_width + sep_width <= max_width {
        spans.push(Span::styled(sep, theme::status_bar()));
        used_width += sep_width;
    }

    let sort_label = format!("sort:{}", app.sort_order.label());
    let group_label = format!("group:{}", app.group_by.label());
    let theme_label = format!("theme:{}", app.config.theme.label());
    let compare_label = if app.show_compare {
        "compare:on"
    } else {
        "compare"
    };
    let optional_bindings =
        collect_optional_bindings(app, &sort_label, &group_label, &theme_label, compare_label);

    let pinned: &[(&str, &str)] = &[("?", "help"), ("q", "quit")];
    let fitted = budget_bindings(
        &optional_bindings,
        pinned,
        max_width.saturating_sub(used_width),
    );

    for (i, (key, desc)) in fitted.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", theme::status_bar()));
        }
        spans.push(Span::styled(*key, theme::status_key()));
        spans.push(Span::styled(format!(" {desc}"), theme::status_bar()));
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
            .bg(theme::surface())
            .add_modifier(Modifier::BOLD)
    };

    if !app.applied_filter.is_empty() {
        push(
            format!("filter:{}", app.applied_filter),
            bold_badge(theme::yellow()),
        );
    }
    if let Some(badge) = app.provider_filter_badge() {
        push(badge, bold_badge(theme::yellow()));
    }
    if app.show_compare {
        push("cmp".to_string(), bold_badge(theme::green()));
    }
    if let Some(ref range) = app.custom_range {
        push(range.compact_badge(), bold_badge(theme::cyan()));
    }

    (used, has_badge)
}

fn collect_optional_bindings<'a>(
    app: &App,
    sort_label: &'a str,
    group_label: &'a str,
    theme_label: &'a str,
    compare_label: &'a str,
) -> Vec<(&'a str, &'a str)> {
    match app.fullscreen {
        FullscreenView::Heatmap => {
            return vec![
                ("h/j/k/l", "move"),
                ("click", "select"),
                ("v", "spikes"),
                ("i", "profile"),
                ("Esc", "back"),
                ("P", theme_label),
            ];
        }
        FullscreenView::SpikeChart => {
            return vec![
                ("c", "calendar"),
                ("i", "profile"),
                ("Esc", "back"),
                ("P", theme_label),
            ];
        }
        FullscreenView::ActivityProfile => {
            return vec![
                ("c", "calendar"),
                ("v", "spikes"),
                ("Esc", "back"),
                ("P", theme_label),
            ];
        }
        FullscreenView::None => {}
    }
    let mut items = Vec::new();
    if !app.drill_stack.is_empty() {
        items.push(("Esc", "back"));
    }
    items.push(("t/w/m/a", "scope"));
    if !app.show_sessions {
        items.push(("Enter", "drill"));
    }
    items.extend([
        ("d", "dates"),
        ("D", compare_label),
        ("p", "providers"),
        ("h", "history"),
        ("e", "sessions"),
        ("s", sort_label),
        ("/", "filter"),
        ("i", "profile"),
        ("S", "settings"),
        ("x", "export"),
        ("z", if app.bento_enabled { "zen" } else { "tiles" }),
        ("g", group_label),
        ("P", theme_label),
        ("c", "calendar"),
        ("v", "spikes"),
        ("T/W/M/A", "cards"),
        ("j/k", "select"),
    ]);
    items
}

fn binding_width(key: &str, desc: &str) -> usize {
    Span::raw(key)
        .width()
        .saturating_add(1)
        .saturating_add(Span::raw(desc).width())
}

fn budget_bindings<'a>(
    optional: &[(&'a str, &'a str)],
    pinned: &[(&'a str, &'a str)],
    available_width: usize,
) -> Vec<(&'a str, &'a str)> {
    const GAP: usize = 2;

    // Decide which pinned items fit (always preferring `q quit` and `? help`).
    let mut chosen_pinned: Vec<(&'a str, &'a str)> = Vec::new();
    let mut pinned_width = 0usize;
    for &(key, desc) in pinned.iter().rev() {
        let w = binding_width(key, desc);
        let needed = if chosen_pinned.is_empty() {
            w
        } else {
            pinned_width.saturating_add(GAP).saturating_add(w)
        };
        if needed <= available_width {
            chosen_pinned.push((key, desc));
            pinned_width = needed;
        }
    }
    chosen_pinned.reverse();

    let mut result: Vec<(&'a str, &'a str)> = Vec::new();
    let mut used = 0usize;
    for &(key, desc) in optional {
        let w = binding_width(key, desc);
        let next_used = if result.is_empty() {
            w
        } else {
            used.saturating_add(GAP).saturating_add(w)
        };
        let total = if chosen_pinned.is_empty() {
            next_used
        } else {
            next_used.saturating_add(GAP).saturating_add(pinned_width)
        };
        if total <= available_width {
            result.push((key, desc));
            used = next_used;
        }
    }

    result.extend(chosen_pinned);
    result
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;
    use crate::config::Config;
    use crate::tui::app::Scope;

    fn render_bar(app: &App, width: u16) -> (String, ratatui::buffer::Buffer) {
        let backend = TestBackend::new(width, 1);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, area, app);
            })
            .expect("draw");
        let buf = terminal.backend().buffer().clone();
        let text: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
        (text, buf)
    }

    #[test]
    fn status_bar_pins_help_and_quit_on_80_col_terminal_without_clipping() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let app = App::new_sample(&Config::default(), Scope::Today);

        let (line_80, _) = render_bar(&app, 80);
        assert!(
            line_80.contains("? help"),
            "80-col status bar must pin `? help`: `{line_80}`"
        );
        assert!(
            line_80.contains("q quit"),
            "80-col status bar must pin `q quit`: `{line_80}`"
        );
        assert!(
            line_80.trim_end().ends_with("q quit"),
            "80-col status bar must end cleanly with `q quit`: `{line_80}`"
        );

        let (line_160, _) = render_bar(&app, 160);
        assert!(line_160.contains("S settings"), "`{line_160}`");
        assert!(line_160.contains("x export"), "`{line_160}`");
        assert!(line_160.contains("? help"), "`{line_160}`");
        assert!(line_160.contains("q quit"), "`{line_160}`");
    }

    #[test]
    fn filter_input_uses_uniform_surface_background() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        theme::set_theme(crate::config::TuiTheme::Light);
        let mut app = App::new_sample(&Config::default(), Scope::Today);
        app.filter_active = true;
        app.filter_text = "sonnet".to_string();

        let (_, buf) = render_bar(&app, 40);
        let surface = theme::surface();
        for x in 0..40 {
            assert_eq!(
                buf[(x, 0)].bg,
                surface,
                "cell {x} should match surface background without two-tone seam"
            );
        }
        theme::set_theme(crate::config::TuiTheme::Dark);
    }
}
