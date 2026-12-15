use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use crate::timestamp;
use crate::tui::app::App;
use crate::tui::theme;

/// Render the top header bar.
///
/// ```text
/// ◆ tokemon v0.x.y  ·  $1.42/hr · 14.5k/m  ·  ● 2 active           10 Mar 2026
/// ```
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let [left, right] =
        Layout::horizontal([Constraint::Min(20), Constraint::Length(12)]).areas(area);

    // Left: branding, version, live/today active burn rate, and live active sessions pulse
    let mut brand_spans = vec![
        Span::styled("◆ ", theme::header()),
        Span::styled("tokemon", theme::text_bold()),
        Span::styled(concat!(" v", env!("CARGO_PKG_VERSION")), theme::text_dim()),
    ];
    if app.sample_mode {
        brand_spans.push(Span::styled(" [sample]", theme::header()));
    }
    brand_spans.push(Span::styled("  ·  ", theme::text_dim()));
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
    brand_spans.push(Span::styled(rate_text, theme::text_dim()));

    if app.active_session_count > 0 {
        let used_width: usize = brand_spans
            .iter()
            .map(|span| span.content.chars().count())
            .sum();
        let full_badge = format!("● {} active", app.active_session_count);
        let compact_badge = format!("● {}", app.active_session_count);
        let left_width = usize::from(left.width);
        let (sep, badge) = if used_width + 5 + full_badge.chars().count() <= left_width {
            ("  ·  ", full_badge)
        } else if used_width + 5 + compact_badge.chars().count() <= left_width {
            ("  ·  ", compact_badge)
        } else {
            (" · ", compact_badge)
        };
        brand_spans.push(Span::styled(sep, theme::text_dim()));
        brand_spans.push(Span::styled(
            badge,
            Style::default()
                .fg(theme::green())
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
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
