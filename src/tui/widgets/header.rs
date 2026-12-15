use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use crate::timestamp;
use crate::tui::app::App;
use crate::tui::theme;

/// Render the top header bar.
///
/// ```text
/// ◆ tokemon                                        10 Mar 2026
/// ```
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let [left, right] =
        Layout::horizontal([Constraint::Min(20), Constraint::Length(12)]).areas(area);

    let version_str = concat!(" v", env!("CARGO_PKG_VERSION"));
    let sep = "  ·  ";
    let sep_len = sep.chars().count();
    let base_prefix_len = "◆ tokemon".chars().count() + version_str.chars().count();

    let badge = app.provider_filter_badge();
    let badge_reserved = badge.as_ref().map_or(0, |b| sep_len + b.chars().count());

    // Left: branding, version, live/today active burn rate (truncated before provider badge)
    let mut brand_spans = vec![
        Span::styled("◆ ", theme::header()),
        Span::styled("tokemon", theme::text_bold()),
        Span::styled(version_str, theme::text_dim()),
    ];

    let rate_text = if app.burn_rate.is_active() {
        crate::pacemaker::format_burn_rate(&app.burn_rate)
    } else if app.today_active_pace.is_active() {
        format!(
            "idle · today {}",
            crate::pacemaker::format_burn_rate(&app.today_active_pace)
        )
    } else {
        "idle".to_string()
    };

    let left_width = usize::from(left.width);
    let rate_budget = left_width.saturating_sub(base_prefix_len + sep_len + badge_reserved);
    if rate_budget >= 4 {
        let fitted_rate = truncate_chars(&rate_text, rate_budget);
        brand_spans.push(Span::styled(sep, theme::text_dim()));
        brand_spans.push(Span::styled(fitted_rate, theme::text_dim()));
    }

    if let Some(badge_text) = badge {
        brand_spans.push(Span::styled(sep, theme::text_dim()));
        brand_spans.push(Span::styled(
            badge_text,
            ratatui::style::Style::default()
                .fg(theme::YELLOW)
                .bg(theme::BG),
        ));
    }
    let brand = Line::from(brand_spans);
    frame.render_widget(brand, left);

    // Right: current date
    let today = timestamp::today_in(app.config.timezone);
    let date_str = today.format("%d %b %Y").to_string();
    let date_line = Line::from(Span::styled(date_str, theme::text_dim())).right_aligned();
    frame.render_widget(date_line, right);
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
