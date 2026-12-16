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

    let version_str = concat!(" v", env!("CARGO_PKG_VERSION"));
    let sep = "  ·  ";
    let sep_len = sep.chars().count();

    // Left: branding, version, live/today active burn rate, active sessions pulse, provider badge
    let mut brand_spans = vec![
        Span::styled("◆ ", theme::header()),
        Span::styled("tokemon", theme::text_bold()),
        Span::styled(version_str, theme::text_dim()),
    ];
    if app.sample_mode {
        brand_spans.push(Span::styled(" [sample]", theme::header()));
    }
    let base_prefix_len: usize = brand_spans.iter().map(|s| s.content.chars().count()).sum();

    let prov_badge = app.provider_filter_badge();
    let prov_reserved = prov_badge
        .as_ref()
        .map_or(0, |b| sep_len + b.chars().count());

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
    let active_len = active_reserved
        .as_ref()
        .map_or(0, |(s, b)| s.chars().count() + b.chars().count());

    let rate_budget =
        left_width.saturating_sub(base_prefix_len + sep_len + active_len + prov_reserved);
    if rate_budget >= 4 {
        let fitted_rate = truncate_chars(&rate_text, rate_budget);
        brand_spans.push(Span::styled(sep, theme::text_dim()));
        brand_spans.push(Span::styled(fitted_rate, theme::text_dim()));
    }

    if let Some((active_sep, active_badge)) = active_reserved {
        brand_spans.push(Span::styled(active_sep, theme::text_dim()));
        brand_spans.push(Span::styled(
            active_badge,
            Style::default()
                .fg(theme::green())
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
        ));
    }

    if let Some(ref warmth) = app.cache_warmth {
        push_cache_warmth_badge(
            &mut brand_spans,
            warmth,
            sep,
            sep_len,
            prov_reserved,
            left_width,
        );
    }

    if let Some(badge_text) = prov_badge {
        brand_spans.push(Span::styled(sep, theme::text_dim()));
        brand_spans.push(Span::styled(
            badge_text,
            Style::default().fg(theme::yellow()).bg(theme::bg()),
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

fn push_cache_warmth_badge(
    brand_spans: &mut Vec<Span<'static>>,
    warmth: &crate::pacemaker::CacheWarmth,
    sep: &'static str,
    sep_len: usize,
    prov_reserved: usize,
    left_width: usize,
) {
    let used_len: usize = brand_spans.iter().map(|s| s.content.chars().count()).sum();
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
        brand_spans.push(Span::styled(sep, theme::text_dim()));
        brand_spans.push(Span::styled(
            cache_badge,
            Style::default().fg(color).bg(theme::bg()),
        ));
    }
}
