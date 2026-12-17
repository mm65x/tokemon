use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::Frame;

use crate::timestamp;
use crate::tui::app::{App, HoverTarget};
use crate::tui::hit::{default_hover_style, rect_contains, LineBuilder};
use crate::tui::theme;

/// Interactive action triggered by clicking a badge or indicator in the top header bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeaderAction {
    OpenUpdate,
    OpenSpikes,
    OpenSessions,
    OpenProviderFilter,
    OpenDateRange,
    Refresh,
}

fn header_regions(area: Rect) -> (Rect, Rect, bool) {
    let show_refresh = area.width >= 96;
    let right_len = if show_refresh { 16 } else { 12 };
    let [left, right] =
        Layout::horizontal([Constraint::Min(20), Constraint::Length(right_len)]).areas(area);
    (left, right, show_refresh)
}

fn compute_rate_text(app: &App) -> String {
    if app.burn_rate.is_active() {
        crate::pacemaker::format_burn_rate(&app.burn_rate)
    } else if app.today_active_pace.is_active() {
        format!(
            "idle · today {}",
            crate::pacemaker::format_burn_rate(&app.today_active_pace)
        )
    } else {
        "idle".to_string()
    }
}

fn push_active_session_badge(
    b: &mut LineBuilder<HeaderAction>,
    active_reserved: Option<(&'static str, String)>,
) {
    if let Some((active_sep, active_badge)) = active_reserved {
        b.push_raw(active_sep, theme::text_dim());
        let active_style = Style::default()
            .fg(theme::green())
            .bg(theme::bg())
            .add_modifier(Modifier::BOLD);
        b.push_action(
            active_badge,
            active_style,
            default_hover_style(active_style),
            HeaderAction::OpenSessions,
        );
    }
}

fn build_left_builder(
    left_width: usize,
    app: &App,
    show_client_badge: bool,
) -> LineBuilder<HeaderAction> {
    let mut b = LineBuilder::new();
    let version_str = concat!(" v", env!("CARGO_PKG_VERSION"));
    let sep = "  ·  ";
    let sep_len = sep.chars().count();

    b.push_raw(
        "◆ ",
        Style::default()
            .fg(theme::accent())
            .bg(theme::bg())
            .add_modifier(Modifier::BOLD),
    );
    b.push_raw("tokemon", theme::text_bold());
    b.push_raw(version_str, theme::text_dim());
    if app.sample_mode {
        b.push_raw(
            " [sample]",
            Style::default()
                .fg(theme::yellow())
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
        );
    }
    if let Some(update) = app
        .available_update
        .as_ref()
        .filter(|u| u.update_available && !app.update_dismissed)
    {
        push_update_badge(&mut b, update, left_width);
    }
    let base_prefix_len = b.width();

    let prov_badge = show_client_badge
        .then(|| app.provider_filter_badge())
        .flatten();
    let prov_reserved = match &prov_badge {
        Some(badge) => sep_len + badge.chars().count(),
        None => 0,
    };

    let rate_text = compute_rate_text(app);

    let active_reserved = if app.active_session_count > 0 {
        let full_badge = format!("● {} active", app.active_session_count);
        let compact_badge = format!("● {}", app.active_session_count);
        if base_prefix_len
            + sep_len
            + rate_text.chars().count()
            + sep_len
            + full_badge.chars().count()
            + prov_reserved
            <= left_width
        {
            Some(("  ·  ", full_badge))
        } else if base_prefix_len + sep_len + compact_badge.chars().count() + prov_reserved
            <= left_width
        {
            Some((" · ", compact_badge))
        } else {
            None
        }
    } else {
        None
    };
    let active_len = match &active_reserved {
        Some((s, badge)) => s.chars().count() + badge.chars().count(),
        None => 0,
    };

    let rate_budget =
        left_width.saturating_sub(base_prefix_len + sep_len + active_len + prov_reserved);
    if rate_budget >= 4 {
        let fitted_rate = truncate_chars(&rate_text, rate_budget);
        b.push_raw(sep, theme::text_dim());
        b.push_action(
            fitted_rate,
            theme::text_dim(),
            default_hover_style(theme::text_dim()),
            HeaderAction::OpenSpikes,
        );
    }

    push_active_session_badge(&mut b, active_reserved);

    if let Some(ref warmth) = app.cache_warmth {
        push_cache_warmth_badge(&mut b, warmth, sep, sep_len, prov_reserved, left_width);
    }

    if let Some(badge_text) = prov_badge {
        b.push_raw(sep, theme::text_dim());
        let prov_style = Style::default().fg(theme::yellow()).bg(theme::bg());
        b.push_action(
            badge_text,
            prov_style,
            default_hover_style(prov_style),
            HeaderAction::OpenProviderFilter,
        );
    }
    b
}

fn build_right_builder(app: &App, show_refresh: bool) -> LineBuilder<HeaderAction> {
    let mut b = LineBuilder::new();
    let dim = theme::text_dim();
    if show_refresh {
        b.push_action("[↻]", dim, default_hover_style(dim), HeaderAction::Refresh);
        b.push_raw("  ", dim);
    }
    let today = timestamp::today_in(app.config.timezone);
    let date_str = today.format("%d %b %Y").to_string();
    b.push_action(
        date_str,
        dim,
        default_hover_style(dim),
        HeaderAction::OpenDateRange,
    );
    b
}

/// Render the top header bar.
///
/// ```text
/// ◆ tokemon v0.x.y  ·  $1.42/hr · 14.5k/m  ·  ● 2 active           10 Mar 2026
/// ```
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    render_with_options(frame, area, app, true);
}

/// Render the top header bar with optional active-client filter badge suppression.
pub(crate) fn render_with_options(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    show_client_badge: bool,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let (left, right, show_refresh) = header_regions(area);
    let hovered = match app.hovered {
        Some(HoverTarget::Header(action)) => Some(action),
        _ => None,
    };

    let left_b = build_left_builder(usize::from(left.width), app, show_client_badge);
    frame.render_widget(left_b.into_line(hovered.as_ref(), Alignment::Left), left);

    let right_b = build_right_builder(app, show_refresh);
    frame.render_widget(right_b.into_line(hovered.as_ref(), Alignment::Right), right);
}

/// Resolve a left click inside the top header bar.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub(crate) fn hit_test(area: Rect, app: &App, col: u16, row: u16) -> Option<HeaderAction> {
    hit_test_with_options(area, app, col, row, true)
}

/// Resolve a left click inside the top header bar matching `render_with_options`.
#[must_use]
pub(crate) fn hit_test_with_options(
    area: Rect,
    app: &App,
    col: u16,
    row: u16,
    show_client_badge: bool,
) -> Option<HeaderAction> {
    if !rect_contains(area, col, row) {
        return None;
    }
    let (left, right, show_refresh) = header_regions(area);
    if rect_contains(left, col, row) {
        return build_left_builder(usize::from(left.width), app, show_client_badge).hit_at(
            left,
            Alignment::Left,
            col,
            row,
        );
    }
    if rect_contains(right, col, row) {
        return build_right_builder(app, show_refresh).hit_at(right, Alignment::Right, col, row);
    }
    None
}

/// Resolve pointer hover inside the top header bar.
#[must_use]
pub(crate) fn hover_at_with_options(
    area: Rect,
    app: &App,
    col: u16,
    row: u16,
    show_client_badge: bool,
) -> Option<HeaderAction> {
    hit_test_with_options(area, app, col, row, show_client_badge)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn push_update_badge(
    b: &mut LineBuilder<HeaderAction>,
    update: &crate::update::UpdateCheckInfo,
    left_width: usize,
) {
    let chosen = if left_width >= 104 {
        Some(format!("[↑ v{} update]", update.latest_version))
    } else if left_width >= 66 {
        Some(format!("[↑ v{}]", update.latest_version))
    } else if left_width >= 44 {
        Some("[↑]".to_string())
    } else {
        None
    };
    let Some(label) = chosen else {
        return;
    };
    let label_width = ratatui::text::Span::raw(label.as_str()).width();
    if b.width() + 2 + label_width > left_width {
        return;
    }
    b.push_raw("  ", theme::text_dim());
    let badge_style = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    b.push_action(
        label,
        badge_style,
        default_hover_style(badge_style),
        HeaderAction::OpenUpdate,
    );
}

fn push_cache_warmth_badge(
    b: &mut LineBuilder<HeaderAction>,
    warmth: &crate::pacemaker::CacheWarmth,
    sep: &'static str,
    sep_len: usize,
    prov_reserved: usize,
    left_width: usize,
) {
    let used_len = b.width();
    let mins = warmth.remaining_secs / 60;
    let secs = warmth.remaining_secs % 60;
    let full_badge = warmth.rebuild_cost_usd.map_or_else(
        || format!("⏱ {mins:02}:{secs:02}"),
        |cost| {
            format!(
                "⏱ {mins:02}:{secs:02} · ~{}",
                crate::render::format_cost(cost)
            )
        },
    );
    let short_badge = format!("⏱ {mins:02}:{secs:02}");
    let badge = if used_len + sep_len + full_badge.chars().count() + prov_reserved <= left_width {
        Some(full_badge)
    } else if used_len + sep_len + short_badge.chars().count() + prov_reserved <= left_width {
        Some(short_badge)
    } else {
        None
    };
    if let Some(cache_badge) = badge {
        let color = if warmth.remaining_secs <= 30 {
            theme::red()
        } else if warmth.remaining_secs <= 90 {
            theme::yellow()
        } else {
            theme::green()
        };
        b.push_raw(sep, theme::text_dim());
        b.push_raw(cache_badge, Style::default().fg(color).bg(theme::bg()));
    }
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;
    use crate::config::Config;
    use crate::tui::app::Scope;

    #[test]
    fn header_hit_spans_match_rendered_controls_on_wide_and_narrow_widths() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Month);
        app.disabled_providers.insert("codex".to_string());
        app.active_session_count = 2;

        for width in [80_u16, 120_u16] {
            let area = Rect::new(0, 0, width, 1);
            let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
            terminal.draw(|f| render(f, area, &app)).unwrap();
            let buf = terminal.backend().buffer();
            let row: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();

            if let Some(pos) = row.find("clients:1/2") {
                let col = row[..pos].chars().count() as u16 + 2;
                assert_eq!(
                    hit_test(area, &app, col, 0),
                    Some(HeaderAction::OpenProviderFilter)
                );
            }
            if let Some(pos) = row.find("● 2") {
                let col = row[..pos].chars().count() as u16 + 1;
                assert_eq!(
                    hit_test(area, &app, col, 0),
                    Some(HeaderAction::OpenSessions)
                );
            }
            if width >= 96 {
                let refresh_col = row
                    .find("[↻]")
                    .map(|i| row[..i].chars().count() as u16 + 1)
                    .unwrap();
                assert_eq!(
                    hit_test(area, &app, refresh_col, 0),
                    Some(HeaderAction::Refresh)
                );
            }
            let date_col = width - 3;
            assert_eq!(
                hit_test(area, &app, date_col, 0),
                Some(HeaderAction::OpenDateRange)
            );
        }
    }

    #[test]
    fn header_update_badge_adapts_to_width_and_aligns_hit_test() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Today);
        app.available_update = Some(crate::update::UpdateCheckInfo {
            current_version: "0.10.0".to_string(),
            latest_version: "0.11.0".to_string(),
            update_available: true,
            install_method: crate::update::InstallMethod::Cargo,
            release_url: "https://example.invalid/releases/tag/v0.11.0".to_string(),
        });

        for (width, expected_text) in [
            (130_u16, "[↑ v0.11.0 update]"),
            (84_u16, "[↑ v0.11.0]"),
            (60_u16, "[↑]"),
        ] {
            let area = Rect::new(0, 0, width, 1);
            let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
            terminal.draw(|f| render(f, area, &app)).unwrap();
            let buf = terminal.backend().buffer();
            let row: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
            let pos = row
                .find(expected_text)
                .unwrap_or_else(|| panic!("expected `{expected_text}` at width {width}: `{row}`"));
            let click_x = row[..pos].chars().count() as u16 + 1;
            assert_eq!(
                hit_test(area, &app, click_x, 0),
                Some(HeaderAction::OpenUpdate)
            );
        }

        // Narrow terminal (< 44 left cols) hides badge without truncating version.
        let narrow_area = Rect::new(0, 0, 50, 1);
        let mut narrow_term = Terminal::new(TestBackend::new(50, 1)).unwrap();
        narrow_term.draw(|f| render(f, narrow_area, &app)).unwrap();
        let buf = narrow_term.backend().buffer();
        let narrow_row: String = (0..50).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(!narrow_row.contains("[↑"), "{narrow_row}");

        // Suppressing client badge keeps header free of duplicate `clients:` chip.
        let mut filtered = App::new_sample(&Config::default(), Scope::Month);
        filtered.disabled_providers.insert("codex".to_string());
        let wide_area = Rect::new(0, 0, 100, 1);
        let mut term = Terminal::new(TestBackend::new(100, 1)).unwrap();
        term.draw(|f| render_with_options(f, wide_area, &filtered, false))
            .unwrap();
        let hbuf = term.backend().buffer();
        let hrow: String = (0..100).map(|x| hbuf[(x, 0)].symbol()).collect();
        assert!(!hrow.contains("clients:"), "{hrow}");
    }
}
