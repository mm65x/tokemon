use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use crate::tui::app::{App, FullscreenView, HoverTarget};
use crate::tui::hit::{rect_contains, surface_pill_hover_style, LineBuilder};
use crate::tui::theme;

/// Interactive action triggered by clicking a badge or shortcut hint in the status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusBarAction {
    DismissNotice,
    DismissWarning,
    ClearTextFilter,
    ClearApiFilter,
    ToggleCompare,
    OpenDateRange,
    BackOrClear,
    CycleScope,
    DrillSelected,
    ToggleHistory,
    ToggleSessions,
    CycleSortOrder,
    StartFilter,
    StartCommand,
    OpenProviderFilter,
    ToggleProfile,
    OpenSettings,
    ExportView,
    ToggleBento,
    CycleGroupBy,
    CycleTheme,
    OpenFullscreen(FullscreenView),
    FilterHeatmapDay,
    ToggleCards,
    MoveSelectionDown,
    OpenHelp,
    Quit,
}

#[derive(Clone, Copy)]
struct BindingSpec<'a> {
    key: &'a str,
    desc: &'a str,
    action: Option<StatusBarAction>,
}

fn binding_width(key: &str, desc: &str) -> usize {
    Span::raw(key)
        .width()
        .saturating_add(1)
        .saturating_add(Span::raw(desc).width())
}

fn push_badges_builder(
    b: &mut LineBuilder<StatusBarAction>,
    app: &App,
    max_width: usize,
    include_cmp_badge: bool,
) -> (usize, bool) {
    let mut used = 0usize;
    let mut has_badge = false;
    let base_bg = theme::surface();
    let bold_badge = |fg| {
        Style::default()
            .fg(fg)
            .bg(base_bg)
            .add_modifier(Modifier::BOLD)
    };

    let mut push = |text: String, style: Style, action: StatusBarAction| {
        let gap = usize::from(has_badge);
        let len = Span::raw(text.as_str()).width();
        if used + gap + len > max_width {
            return;
        }
        if has_badge {
            b.push_raw(" ", theme::status_bar());
            used += 1;
        }
        b.push_action(text, style, surface_pill_hover_style(style), action);
        used += len;
        has_badge = true;
    };

    if !app.applied_filter.is_empty() {
        push(
            format!("filter:{}", app.applied_filter),
            bold_badge(theme::yellow()),
            StatusBarAction::ClearTextFilter,
        );
    }
    if let Some(ref api) = app.api_filter {
        push(
            format!("api:{api}"),
            bold_badge(theme::yellow()),
            StatusBarAction::ClearApiFilter,
        );
    }
    if include_cmp_badge && app.show_compare {
        push(
            "cmp".to_string(),
            bold_badge(theme::green()),
            StatusBarAction::ToggleCompare,
        );
    }
    if let Some(ref range) = app.custom_range {
        push(
            range.compact_badge(),
            theme::filter_badge(),
            StatusBarAction::OpenDateRange,
        );
    }

    (used, has_badge)
}

fn spec<'a>(key: &'a str, desc: &'a str, action: StatusBarAction) -> BindingSpec<'a> {
    BindingSpec {
        key,
        desc,
        action: Some(action),
    }
}

const fn hint<'a>(key: &'a str, desc: &'a str) -> BindingSpec<'a> {
    BindingSpec {
        key,
        desc,
        action: None,
    }
}

fn fullscreen_bindings(view: FullscreenView, theme_label: &str) -> Option<Vec<BindingSpec<'_>>> {
    match view {
        FullscreenView::Heatmap => Some(vec![
            hint("h/j/k/l", "move"),
            spec("Enter", "filter day", StatusBarAction::FilterHeatmapDay),
            spec(
                "v",
                "spikes",
                StatusBarAction::OpenFullscreen(FullscreenView::SpikeChart),
            ),
            spec(
                "i",
                "profile",
                StatusBarAction::OpenFullscreen(FullscreenView::ActivityProfile),
            ),
            spec("Esc", "back", StatusBarAction::BackOrClear),
            spec(":", "cmd", StatusBarAction::StartCommand),
            spec("P", theme_label, StatusBarAction::CycleTheme),
        ]),
        FullscreenView::SpikeChart => Some(vec![
            spec(
                "c",
                "heatmap",
                StatusBarAction::OpenFullscreen(FullscreenView::Heatmap),
            ),
            spec(
                "i",
                "profile",
                StatusBarAction::OpenFullscreen(FullscreenView::ActivityProfile),
            ),
            spec("Esc", "back", StatusBarAction::BackOrClear),
            spec(":", "cmd", StatusBarAction::StartCommand),
            spec("P", theme_label, StatusBarAction::CycleTheme),
        ]),
        FullscreenView::ActivityProfile => Some(vec![
            spec(
                "c",
                "heatmap",
                StatusBarAction::OpenFullscreen(FullscreenView::Heatmap),
            ),
            spec(
                "v",
                "spikes",
                StatusBarAction::OpenFullscreen(FullscreenView::SpikeChart),
            ),
            spec("Esc", "back", StatusBarAction::BackOrClear),
            spec(":", "cmd", StatusBarAction::StartCommand),
            spec("P", theme_label, StatusBarAction::CycleTheme),
        ]),
        FullscreenView::None => None,
    }
}

fn collect_optional_bindings<'a>(
    app: &App,
    sort_label: &'a str,
    group_label: &'a str,
    theme_label: &'a str,
    compare_label: &'a str,
) -> Vec<BindingSpec<'a>> {
    if let Some(fs) = fullscreen_bindings(app.fullscreen, theme_label) {
        return fs;
    }

    let mut items = Vec::new();
    if !app.drill_stack.is_empty() {
        items.push(spec("Esc", "back", StatusBarAction::BackOrClear));
    }
    items.push(spec("t/w/m/a", "scope", StatusBarAction::CycleScope));
    if app.can_drill_selected() {
        items.push(spec("↵", "drill", StatusBarAction::DrillSelected));
    }
    items.extend([
        spec("d", "dates", StatusBarAction::OpenDateRange),
        spec("D", compare_label, StatusBarAction::ToggleCompare),
        spec("p", "clients", StatusBarAction::OpenProviderFilter),
        spec("h", "history", StatusBarAction::ToggleHistory),
        spec("e", "sessions", StatusBarAction::ToggleSessions),
        spec("s", sort_label, StatusBarAction::CycleSortOrder),
        spec("/", "filter", StatusBarAction::StartFilter),
        spec("i", "profile", StatusBarAction::ToggleProfile),
        spec("S", "settings", StatusBarAction::OpenSettings),
        spec("x", "export", StatusBarAction::ExportView),
        spec(":", "cmd", StatusBarAction::StartCommand),
        spec(
            "z",
            if app.bento_enabled { "zen" } else { "tiles" },
            StatusBarAction::ToggleBento,
        ),
        spec("g", group_label, StatusBarAction::CycleGroupBy),
        spec("P", theme_label, StatusBarAction::CycleTheme),
        spec(
            "c",
            "heatmap",
            StatusBarAction::OpenFullscreen(FullscreenView::Heatmap),
        ),
        spec(
            "v",
            "spikes",
            StatusBarAction::OpenFullscreen(FullscreenView::SpikeChart),
        ),
        spec("T/W/M/A", "cards", StatusBarAction::ToggleCards),
        spec("j/k", "select", StatusBarAction::MoveSelectionDown),
    ]);
    items
}

fn budget_bindings<'a>(
    optional: &[BindingSpec<'a>],
    pinned: &[BindingSpec<'a>],
    available_width: usize,
) -> Vec<BindingSpec<'a>> {
    const GAP: usize = 2;

    let mut chosen_pinned: Vec<BindingSpec<'a>> = Vec::new();
    let mut pinned_width = 0usize;
    for spec in pinned.iter().rev() {
        let w = binding_width(spec.key, spec.desc);
        let needed = if chosen_pinned.is_empty() {
            w
        } else {
            pinned_width.saturating_add(GAP).saturating_add(w)
        };
        if needed <= available_width {
            chosen_pinned.push(*spec);
            pinned_width = needed;
        }
    }
    chosen_pinned.reverse();

    let mut result: Vec<BindingSpec<'a>> = Vec::new();
    let mut used = 0usize;
    for spec in optional {
        let w = binding_width(spec.key, spec.desc);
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
            result.push(*spec);
            used = next_used;
        }
    }

    result.extend(chosen_pinned);
    result
}

fn build_line_builder(
    app: &App,
    max_width: usize,
    show_filter_badges: bool,
) -> LineBuilder<StatusBarAction> {
    let sort_arrow = if app.sort_descending { "▼" } else { "▲" };
    let sort_label = format!(
        "sort:{}{sort_arrow}",
        app.sort_column.short_label(app.no_cost)
    );
    let group_label = format!("group:{}", app.group_by.label());
    let theme_label = format!("theme:{}", app.config.theme.label());
    let compare_label = if app.show_compare {
        "compare:on"
    } else {
        "compare"
    };
    let optional_bindings =
        collect_optional_bindings(app, &sort_label, &group_label, &theme_label, compare_label);
    let pinned = [
        BindingSpec {
            key: "?",
            desc: "help",
            action: Some(StatusBarAction::OpenHelp),
        },
        BindingSpec {
            key: "q",
            desc: "quit",
            action: Some(StatusBarAction::Quit),
        },
    ];

    let (mut b, fitted) = if show_filter_badges {
        let sep = " │ ";
        let sep_width = sep.chars().count();

        // First pass without `cmp` badge: if `D compare:on` fits on the right, skip duplicate `cmp`.
        let mut probe = LineBuilder::new();
        let (probe_used, probe_badge) = push_badges_builder(&mut probe, app, max_width, false);
        let probe_binding_avail = max_width.saturating_sub(
            probe_used
                + if probe_badge && probe_used + sep_width <= max_width {
                    sep_width
                } else {
                    0
                },
        );
        let probe_fitted = budget_bindings(&optional_bindings, &pinned, probe_binding_avail);
        let compare_hint_visible = probe_fitted
            .iter()
            .any(|spec| spec.action == Some(StatusBarAction::ToggleCompare));

        if app.show_compare && !compare_hint_visible {
            let mut with_cmp = LineBuilder::new();
            let (mut used, has_badge) = push_badges_builder(&mut with_cmp, app, max_width, true);
            if has_badge && used + sep_width <= max_width {
                with_cmp.push_raw(sep, theme::status_bar());
                used += sep_width;
            }
            let fitted =
                budget_bindings(&optional_bindings, &pinned, max_width.saturating_sub(used));
            (with_cmp, fitted)
        } else {
            if probe_badge && probe_used + sep_width <= max_width {
                probe.push_raw(sep, theme::status_bar());
            }
            (probe, probe_fitted)
        }
    } else {
        let fitted = budget_bindings(&optional_bindings, &pinned, max_width);
        (LineBuilder::new(), fitted)
    };

    for (i, spec) in fitted.iter().enumerate() {
        if i > 0 {
            b.push_raw("  ", theme::status_bar());
        }
        let key_style = theme::status_key();
        let desc_style = theme::status_bar();
        if let Some(action) = spec.action {
            let label = format!("{} {}", spec.key, spec.desc);
            // When hovered, highlight the whole binding span as one pill via LineBuilder; otherwise
            // split key and description styling across two adjacent actions targeting the same action.
            let hovered_key =
                matches!(app.hovered, Some(HoverTarget::StatusItem(a)) if a == action);
            if hovered_key {
                let pill = surface_pill_hover_style(desc_style);
                b.push_action(label, pill, pill, action);
            } else {
                b.push_action(
                    spec.key,
                    key_style,
                    surface_pill_hover_style(key_style),
                    action,
                );
                b.push_action(
                    format!(" {}", spec.desc),
                    desc_style,
                    surface_pill_hover_style(desc_style),
                    action,
                );
            }
        } else {
            b.push_raw(spec.key, key_style);
            b.push_raw(format!(" {}", spec.desc), desc_style);
        }
    }

    b
}

fn active_toast(app: &App) -> Option<(StatusBarAction, String, Style)> {
    if let Some(warning) = app.active_warning() {
        return Some((
            StatusBarAction::DismissWarning,
            format!(" ⚠ {warning} "),
            Style::default()
                .fg(theme::yellow())
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(notice) = app.active_notice() {
        return Some((
            StatusBarAction::DismissNotice,
            format!(" ✓ {notice} "),
            Style::default()
                .fg(theme::green())
                .add_modifier(Modifier::BOLD),
        ));
    }
    None
}

fn wide_toast_layout(area: Rect, toast_raw: &str) -> (Rect, Rect, String) {
    let max_toast_w = usize::from((area.width / 2).min(52));
    let fitted = truncate_hint(toast_raw, max_toast_w);
    let toast_w = u16::try_from(Span::raw(&fitted).width())
        .unwrap_or(area.width / 2)
        .clamp(1, area.width);
    let hints_w = area.width.saturating_sub(toast_w);
    let hints_area = Rect::new(area.x, area.y, hints_w, 1);
    let toast_area = Rect::new(area.x.saturating_add(hints_w), area.y, toast_w, 1);
    (hints_area, toast_area, fitted)
}

/// Render the bottom status bar with keybinding hints, confirmation toasts, or filter input.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    render_with_options(frame, area, app, true);
}

/// Render the bottom status bar with optional suppression of duplicate filter badges.
pub(crate) fn render_with_options(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    show_filter_badges: bool,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bg = ratatui::widgets::Block::default().style(theme::status_bar());
    frame.render_widget(bg, area);

    if app.command_active {
        render_command_bar(frame, area, app);
        return;
    }

    if app.filter_active {
        let filter_input_style = Style::default()
            .fg(theme::fg_bright())
            .bg(theme::surface())
            .add_modifier(Modifier::BOLD);
        let line = Line::from(vec![
            Span::styled("/", theme::status_key()),
            Span::styled(&app.filter_text, filter_input_style),
            Span::styled("█", theme::status_key()),
        ]);
        frame.render_widget(line, area);
        return;
    }

    let hovered = match app.hovered {
        Some(HoverTarget::StatusItem(act)) => Some(act),
        _ => None,
    };

    if let Some((toast_action, toast_raw, style_fg)) = active_toast(app) {
        let base_bg = if hovered == Some(toast_action) {
            theme::surface_hover()
        } else {
            theme::surface()
        };
        let toast_style = style_fg.bg(base_bg);
        if area.width < 72 {
            frame.render_widget(Line::from(Span::styled(toast_raw, toast_style)), area);
            return;
        }
        let (hints_area, toast_area, fitted) = wide_toast_layout(area, &toast_raw);
        let hints_line = build_line_builder(
            app,
            usize::from(hints_area.width.saturating_sub(1)),
            show_filter_badges,
        )
        .into_line(hovered.as_ref(), Alignment::Left);
        frame.render_widget(hints_line, hints_area);
        frame.render_widget(Line::from(Span::styled(fitted, toast_style)), toast_area);
        return;
    }

    let line = build_line_builder(app, usize::from(area.width), show_filter_badges)
        .into_line(hovered.as_ref(), Alignment::Left);
    frame.render_widget(line, area);
}

/// Render the interactive `:` command bar with ghost autocomplete and contextual hints.
fn render_command_bar(frame: &mut Frame, area: Rect, app: &App) {
    let surface_bg = theme::surface();
    let base_fill = ratatui::widgets::Block::default().style(theme::card());
    frame.render_widget(base_fill, area);

    let cmd_input_style = Style::default()
        .fg(theme::fg_bright())
        .bg(surface_bg)
        .add_modifier(Modifier::BOLD);
    let prompt_style = Style::default()
        .fg(theme::accent())
        .bg(surface_bg)
        .add_modifier(Modifier::BOLD);
    let cursor_style = Style::default()
        .fg(theme::accent())
        .bg(surface_bg)
        .add_modifier(Modifier::BOLD);
    let ghost_style = Style::default()
        .fg(theme::dim())
        .bg(surface_bg)
        .add_modifier(Modifier::ITALIC);
    let hint_style = Style::default().fg(theme::dim()).bg(surface_bg);

    let mut spans = vec![
        Span::styled(":", prompt_style),
        Span::styled(&app.command_text, cmd_input_style),
        Span::styled("█", cursor_style),
    ];

    let max_width = usize::from(area.width);
    let mut used = Span::raw(":").width()
        + Span::raw(app.command_text.as_str()).width()
        + Span::raw("█").width();

    let (ghost_suffix, base_desc) = match crate::tui::command::autocomplete_hint(&app.command_text)
    {
        Some((g, d)) => (g, d),
        None => (String::new(), "Enter run · Tab complete · Esc cancel"),
    };

    if !ghost_suffix.is_empty() {
        let gw = Span::raw(ghost_suffix.as_str()).width();
        if used + gw <= max_width {
            used += gw;
            spans.push(Span::styled(ghost_suffix, ghost_style));
        }
    }

    let trimmed = app.command_text.trim();
    let lower_trimmed = trimmed.to_ascii_lowercase();
    let dynamic_desc: String = if matches!(lower_trimmed.as_str(), "update" | "upgrade") {
        match app.available_update.as_ref().filter(|u| u.update_available) {
            Some(info) => format!(
                "Enter to update v{} → v{} ({}) · or check / dismiss · Esc cancel",
                info.current_version,
                info.latest_version,
                info.install_method.as_str()
            ),
            None => base_desc.to_string(),
        }
    } else if lower_trimmed == "login"
        || lower_trimmed.starts_with("login ")
        || lower_trimmed == "quota login"
        || lower_trimmed.starts_with("quota login ")
    {
        "Enter to sign in via provider CLI (add --no-browser to paste code) · Esc cancel"
            .to_string()
    } else {
        base_desc.to_string()
    };

    let prefix_hint = "  — ";
    let prefix_w = Span::raw(prefix_hint).width();
    if used + prefix_w + 6 <= max_width {
        let avail = max_width - used - prefix_w;
        let fitted = truncate_hint(&dynamic_desc, avail);
        spans.push(Span::styled(prefix_hint, hint_style));
        spans.push(Span::styled(fitted, hint_style));
    }

    frame.render_widget(Line::from(spans), area);
}

#[must_use]
fn truncate_hint(text: &str, max_width: usize) -> String {
    if Span::raw(text).width() <= max_width {
        return text.to_string();
    }
    if max_width <= 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        out.push(ch);
        if Span::raw(out.as_str()).width() >= max_width - 1 {
            break;
        }
    }
    out.push('…');
    out
}

/// Resolve a left click on a status bar badge, binding hint, or toast.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub(crate) fn hit_test(area: Rect, app: &App, col: u16, row: u16) -> Option<StatusBarAction> {
    hit_test_with_options(area, app, col, row, true)
}

/// Resolve a left click inside the bottom status bar matching `render_with_options`.
#[must_use]
pub(crate) fn hit_test_with_options(
    area: Rect,
    app: &App,
    col: u16,
    row: u16,
    show_filter_badges: bool,
) -> Option<StatusBarAction> {
    if !rect_contains(area, col, row) || app.filter_active || app.command_active {
        return None;
    }
    if let Some((toast_action, toast_raw, _)) = active_toast(app) {
        if area.width < 72 {
            return Some(toast_action);
        }
        let (hints_area, toast_area, _) = wide_toast_layout(area, &toast_raw);
        if rect_contains(toast_area, col, row) {
            return Some(toast_action);
        }
        if rect_contains(hints_area, col, row) {
            return build_line_builder(
                app,
                usize::from(hints_area.width.saturating_sub(1)),
                show_filter_badges,
            )
            .hit_at(hints_area, Alignment::Left, col, row);
        }
        return None;
    }
    build_line_builder(app, usize::from(area.width), show_filter_badges).hit_at(
        area,
        Alignment::Left,
        col,
        row,
    )
}

/// Resolve pointer hover inside the bottom status bar.
#[must_use]
pub(crate) fn hover_at_with_options(
    area: Rect,
    app: &App,
    col: u16,
    row: u16,
    show_filter_badges: bool,
) -> Option<StatusBarAction> {
    hit_test_with_options(area, app, col, row, show_filter_badges)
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
    fn status_bar_hit_tests_match_rendered_badges_and_hints_without_duplication() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Today);
        app.disabled_providers.insert("codex".to_string());
        app.api_filter = Some("Other".to_string());
        app.show_compare = true;

        let (line_160, _) = render_bar(&app, 160);
        assert!(
            !line_160.contains("clients:1/2"),
            "client badge owned by header/filter strip: {line_160}"
        );
        assert!(line_160.contains("api:Other"), "{line_160}");
        assert!(line_160.contains("D compare:on"), "{line_160}");
        assert!(
            !line_160.contains(" cmp "),
            "cmp suppressed when D compare:on shown: {line_160}"
        );

        let area_160 = Rect::new(0, 0, 160, 1);
        let api_x = line_160
            .find("api:Other")
            .map(|i| line_160[..i].chars().count() as u16 + 2)
            .unwrap();
        let settings_x = line_160
            .find("S settings")
            .map(|i| line_160[..i].chars().count() as u16 + 2)
            .unwrap();
        let help_x = line_160
            .find("? help")
            .map(|i| line_160[..i].chars().count() as u16 + 1)
            .unwrap();
        let quit_x = line_160
            .find("q quit")
            .map(|i| line_160[..i].chars().count() as u16 + 1)
            .unwrap();
        assert_eq!(
            hit_test(area_160, &app, api_x, 0),
            Some(StatusBarAction::ClearApiFilter)
        );
        assert_eq!(
            hit_test(area_160, &app, settings_x, 0),
            Some(StatusBarAction::OpenSettings)
        );
        assert_eq!(
            hit_test(area_160, &app, help_x, 0),
            Some(StatusBarAction::OpenHelp)
        );
        assert_eq!(
            hit_test(area_160, &app, quit_x, 0),
            Some(StatusBarAction::Quit)
        );

        // On constrained widths where `D compare:on` does not fit, compact `cmp` badge appears and clicks.
        app.applied_filter = "claude-sonnet".to_string();
        let (line_64, _) = render_bar(&app, 64);
        assert!(line_64.contains("cmp"), "{line_64}");
        let area_64 = Rect::new(0, 0, 64, 1);
        let cmp_x = line_64
            .find("cmp")
            .map(|i| line_64[..i].chars().count() as u16 + 1)
            .unwrap();
        assert_eq!(
            hit_test(area_64, &app, cmp_x, 0),
            Some(StatusBarAction::ToggleCompare)
        );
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

    #[test]
    fn command_bar_renders_ghost_autocomplete_update_context_and_hint_click() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Today);

        let (line_160, _) = render_bar(&app, 160);
        let cmd_pos = line_160.find(": cmd").expect("`: cmd` hint visible");
        let cmd_x = line_160[..cmd_pos].chars().count() as u16 + 1;
        assert_eq!(
            hit_test(Rect::new(0, 0, 160, 1), &app, cmd_x, 0),
            Some(StatusBarAction::StartCommand)
        );

        app.command_active = true;
        app.command_text = "up".to_string();
        let (ghost_line, _) = render_bar(&app, 100);
        assert!(ghost_line.contains(":up"), "{ghost_line}");
        assert!(ghost_line.contains("date"), "{ghost_line}");
        assert!(hit_test(Rect::new(0, 0, 100, 1), &app, 5, 0).is_none());

        app.command_text = "update".to_string();
        app.available_update = Some(crate::update::UpdateCheckInfo {
            current_version: "0.10.0".to_string(),
            latest_version: "0.11.0".to_string(),
            update_available: true,
            install_method: crate::update::InstallMethod::Cargo,
            release_url: "https://example.invalid/v0.11.0".to_string(),
        });
        let (ctx_line, _) = render_bar(&app, 120);
        assert!(ctx_line.contains("v0.10.0 → v0.11.0"), "{ctx_line}");
        assert!(ctx_line.contains("cargo"), "{ctx_line}");
    }

    #[test]
    fn fullscreen_heatmap_move_is_non_clickable_and_enter_filters_day() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&crate::config::Config::default(), Scope::Month);
        app.fullscreen = FullscreenView::Heatmap;
        let area = Rect::new(0, 0, 100, 1);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 1)).unwrap();
        terminal.draw(|f| render(f, area, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let row: String = (0..100).map(|x| buf[(x, 0)].symbol()).collect();

        let move_idx = row.find("h/j/k/l move").expect("h/j/k/l move hint");
        let move_x = u16::try_from(row[..move_idx].chars().count()).unwrap() + 2;
        assert_eq!(hit_test(area, &app, move_x, 0), None);

        let enter_idx = row
            .find("Enter filter day")
            .expect("Enter filter day binding");
        let enter_x = u16::try_from(row[..enter_idx].chars().count()).unwrap() + 2;
        assert_eq!(
            hit_test(area, &app, enter_x, 0),
            Some(StatusBarAction::FilterHeatmapDay)
        );
    }

    #[test]
    fn wide_toast_is_right_aligned_non_destructive_and_clickable_with_left_hints() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&crate::config::Config::default(), Scope::Month);
        app.last_notice = Some(("Saved settings".to_string(), std::time::Instant::now()));

        let wide = Rect::new(0, 0, 100, 1);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 1)).unwrap();
        terminal.draw(|f| render(f, wide, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let row: String = (0..100).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(row.contains("t/w/m/a scope"), "{row}");
        assert!(row.contains("? help"), "{row}");
        assert!(row.contains("✓ Saved settings"), "{row}");

        let help_x = u16::try_from(row[..row.find("? help").unwrap()].chars().count()).unwrap() + 1;
        let toast_x =
            u16::try_from(row[..row.find("✓ Saved").unwrap()].chars().count()).unwrap() + 2;
        assert_eq!(
            hit_test(wide, &app, help_x, 0),
            Some(StatusBarAction::OpenHelp)
        );
        assert_eq!(
            hit_test(wide, &app, toast_x, 0),
            Some(StatusBarAction::DismissNotice)
        );

        let narrow = Rect::new(0, 0, 60, 1);
        let mut nterm = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 1)).unwrap();
        nterm.draw(|f| render(f, narrow, &app)).unwrap();
        let nbuf = nterm.backend().buffer();
        let nrow: String = (0..60).map(|x| nbuf[(x, 0)].symbol()).collect();
        assert!(nrow.contains("✓ Saved settings"), "{nrow}");
        assert_eq!(
            hit_test(narrow, &app, 5, 0),
            Some(StatusBarAction::DismissNotice)
        );
    }
}
