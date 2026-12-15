use std::collections::{BTreeMap, HashMap};

use chrono::Datelike;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::config::TimezoneMode;
use crate::display;
use crate::render::{format_cost, format_tokens_short};
use crate::timestamp;
use crate::tui::theme;
use crate::types::Record;

const WEEKDAY_LABELS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MATRIX_LABEL_WIDTH: u16 = 4;

/// Usage breakdown for a single API provider.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderShare {
    pub name: String,
    pub share_pct: f64,
    pub tokens: u64,
    pub cost: f64,
    pub requests: u64,
}

/// Session-level distribution KPIs across observed non-empty session IDs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionShape {
    pub session_count: usize,
    pub median_requests: f64,
    pub p90_requests: f64,
    pub median_cost: f64,
    pub p90_cost: f64,
    pub avg_tokens: u64,
}

/// Aggregated 24×7 activity profile, provider share, and session shape.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityProfileData {
    /// Tokens bucketed by `[weekday (0=Mon..6=Sun)][hour (0..23)]`.
    pub matrix: [[u64; 24]; 7],
    /// Hour of day (0..23) with highest total token volume, if any activity exists.
    pub peak_hour: Option<u8>,
    /// Percentage of tokens occurring Monday–Friday (`0.0..=100.0`).
    pub weekday_share_pct: f64,
    /// Percentage of tokens occurring Saturday–Sunday (`0.0..=100.0`).
    pub weekend_share_pct: f64,
    pub total_tokens: u64,
    pub total_cost: f64,
    pub total_requests: u64,
    pub providers: Vec<ProviderShare>,
    pub session_shape: SessionShape,
}

#[derive(Default)]
struct ProviderAccum {
    tokens: u64,
    cost: f64,
    requests: u64,
}

#[derive(Default)]
struct SessionAccum {
    requests: u64,
    cost: f64,
    tokens: u64,
}

impl ActivityProfileData {
    /// Build a 24×7 activity profile, provider breakdown, and session KPIs from `records` in `tz`.
    #[must_use]
    pub fn from_records_in(records: &[Record], tz: TimezoneMode) -> Self {
        let mut matrix = [[0_u64; 24]; 7];
        let mut total_tokens = 0_u64;
        let mut total_cost = 0.0_f64;
        let mut total_requests = 0_u64;
        let mut provider_map: BTreeMap<String, ProviderAccum> = BTreeMap::new();
        let mut session_map: HashMap<&str, SessionAccum> = HashMap::new();

        for record in records {
            let tokens = record.total_tokens();
            let cost = record.cost_usd.unwrap_or(0.0);
            let date = timestamp::date_for(record.timestamp, tz);
            let weekday_idx = date.weekday().num_days_from_monday() as usize;
            let (hour, _) = timestamp::hour_minute_in(record.timestamp, tz);
            let hour_idx = (hour as usize).min(23);

            matrix[weekday_idx][hour_idx] = matrix[weekday_idx][hour_idx].saturating_add(tokens);
            total_tokens = total_tokens.saturating_add(tokens);
            total_cost += cost;
            total_requests = total_requests.saturating_add(1);

            let provider = provider_name(record);
            let p_acc = provider_map.entry(provider).or_default();
            p_acc.tokens = p_acc.tokens.saturating_add(tokens);
            p_acc.cost += cost;
            p_acc.requests = p_acc.requests.saturating_add(1);

            if let Some(sid) = record
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let s_acc = session_map.entry(sid).or_default();
                s_acc.requests = s_acc.requests.saturating_add(1);
                s_acc.cost += cost;
                s_acc.tokens = s_acc.tokens.saturating_add(tokens);
            }
        }

        let peak_hour = compute_peak_hour(&matrix);
        let (weekday_share_pct, weekend_share_pct) = compute_weekday_weekend_share(&matrix);
        let providers = compute_provider_shares(provider_map, total_cost, total_tokens);
        let session_shape = compute_session_shape(&session_map);

        Self {
            matrix,
            peak_hour,
            weekday_share_pct,
            weekend_share_pct,
            total_tokens,
            total_cost,
            total_requests,
            providers,
            session_shape,
        }
    }
}

fn compute_peak_hour(matrix: &[[u64; 24]; 7]) -> Option<u8> {
    let mut hour_totals = [0_u64; 24];
    for row in matrix {
        for (total, &tokens) in hour_totals.iter_mut().zip(row.iter()) {
            *total = total.saturating_add(tokens);
        }
    }

    let mut peak_hour: Option<u8> = None;
    let mut peak_tokens = 0_u64;
    for (hour, &tokens) in hour_totals.iter().enumerate() {
        if tokens > peak_tokens {
            peak_tokens = tokens;
            peak_hour = u8::try_from(hour).ok();
        }
    }
    peak_hour
}

fn compute_weekday_weekend_share(matrix: &[[u64; 24]; 7]) -> (f64, f64) {
    let weekday_tokens: u64 = matrix[..5]
        .iter()
        .flat_map(|row| row.iter().copied())
        .fold(0_u64, u64::saturating_add);
    let weekend_tokens: u64 = matrix[5..]
        .iter()
        .flat_map(|row| row.iter().copied())
        .fold(0_u64, u64::saturating_add);
    let matrix_total = weekday_tokens.saturating_add(weekend_tokens);
    #[allow(clippy::cast_precision_loss)]
    if matrix_total > 0 {
        let total_f = matrix_total as f64;
        (
            (weekday_tokens as f64 / total_f) * 100.0,
            (weekend_tokens as f64 / total_f) * 100.0,
        )
    } else {
        (0.0, 0.0)
    }
}

fn compute_provider_shares(
    provider_map: BTreeMap<String, ProviderAccum>,
    total_cost: f64,
    total_tokens: u64,
) -> Vec<ProviderShare> {
    let use_cost_share = total_cost > 0.0;
    let mut providers: Vec<ProviderShare> = provider_map
        .into_iter()
        .map(|(name, acc)| {
            #[allow(clippy::cast_precision_loss)]
            let share_pct = if use_cost_share {
                (acc.cost / total_cost) * 100.0
            } else if total_tokens > 0 {
                (acc.tokens as f64 / total_tokens as f64) * 100.0
            } else {
                0.0
            };
            ProviderShare {
                name,
                share_pct,
                tokens: acc.tokens,
                cost: acc.cost,
                requests: acc.requests,
            }
        })
        .collect();
    providers.sort_by(|a, b| {
        b.cost
            .total_cmp(&a.cost)
            .then_with(|| b.tokens.cmp(&a.tokens))
            .then_with(|| a.name.cmp(&b.name))
    });
    providers
}

fn compute_session_shape(session_map: &HashMap<&str, SessionAccum>) -> SessionShape {
    let session_count = session_map.len();
    if session_count == 0 {
        return SessionShape::default();
    }

    #[allow(clippy::cast_precision_loss)]
    let mut reqs: Vec<f64> = session_map.values().map(|s| s.requests as f64).collect();
    let mut costs: Vec<f64> = session_map.values().map(|s| s.cost).collect();
    let total_tokens: u64 = session_map
        .values()
        .map(|s| s.tokens)
        .fold(0_u64, u64::saturating_add);

    reqs.sort_by(f64::total_cmp);
    costs.sort_by(f64::total_cmp);

    SessionShape {
        session_count,
        median_requests: percentile_f64(&reqs, 50.0),
        p90_requests: percentile_f64(&reqs, 90.0),
        median_cost: percentile_f64(&costs, 50.0),
        p90_cost: percentile_f64(&costs, 90.0),
        avg_tokens: total_tokens / u64::try_from(session_count).unwrap_or(1),
    }
}

/// Linear-interpolation percentile (`p` in `0.0..=100.0`) over a pre-sorted slice.
#[must_use]
pub fn percentile_f64(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let clamped = p.clamp(0.0, 100.0);
    #[allow(clippy::cast_precision_loss)]
    let rank = (clamped / 100.0) * (sorted.len() - 1) as f64;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let lo = rank.floor() as usize;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let hi = rank.ceil() as usize;
    #[allow(clippy::cast_precision_loss)]
    let frac = rank - lo as f64;
    sorted[lo] + frac * (sorted[hi] - sorted[lo])
}

fn provider_name(record: &Record) -> String {
    let provider = display::infer_api_provider(record.model.as_deref().unwrap_or(""));
    if provider.is_empty() {
        "Other".to_string()
    } else {
        provider.to_string()
    }
}

/// Render the 24×7 Activity Profile & Usage Distribution view.
pub fn render(frame: &mut Frame, area: Rect, data: Option<&ActivityProfileData>) {
    let outer = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border())
        .title(Span::styled(
            " Activity profile · 24×7 distribution ",
            theme::header(),
        ))
        .style(theme::text());
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    if inner.width < 28 || inner.height < 11 {
        frame.render_widget(
            Paragraph::new("Terminal too small for activity profile").style(theme::text_dim()),
            inner,
        );
        return;
    }

    let Some(profile) = data else {
        frame.render_widget(
            Paragraph::new("No usage data available for activity profile").style(theme::text_dim()),
            inner,
        );
        return;
    };
    if profile.total_requests == 0 {
        frame.render_widget(
            Paragraph::new("No usage data available for activity profile").style(theme::text_dim()),
            inner,
        );
        return;
    }

    let top_height = if inner.height >= 18 { 11 } else { 10 };
    let [top_area, bottom_area] =
        Layout::vertical([Constraint::Length(top_height), Constraint::Min(4)]).areas(inner);

    render_matrix_section(frame, top_area, profile);

    if inner.width >= 80 {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
                .areas(bottom_area);
        render_provider_share(frame, left, profile);
        render_session_shape(frame, right, &profile.session_shape);
    } else {
        let [upper, lower] =
            Layout::vertical([Constraint::Percentage(55), Constraint::Percentage(45)])
                .areas(bottom_area);
        render_provider_share(frame, upper, profile);
        render_session_shape(frame, lower, &profile.session_shape);
    }
}

fn render_matrix_section(frame: &mut Frame, area: Rect, profile: &ActivityProfileData) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border())
        .title(Span::styled(
            " 24×7 Activity Matrix (Mon–Sun × 00–23) ",
            theme::header(),
        ))
        .style(theme::text());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 28 || inner.height < 8 {
        return;
    }

    let cell_width: u16 = if inner.width >= MATRIX_LABEL_WIDTH + 48 {
        2
    } else {
        1
    };

    // Hour axis header
    let hour_axis = build_hour_axis(cell_width);
    frame.render_widget(
        Line::from(vec![
            Span::raw(" ".repeat(MATRIX_LABEL_WIDTH as usize)),
            Span::styled(hour_axis, theme::text_dim()),
        ]),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );

    let max_cell = profile
        .matrix
        .iter()
        .flat_map(|row| row.iter().copied())
        .max()
        .unwrap_or(0);

    for (day_idx, label) in WEEKDAY_LABELS.iter().enumerate() {
        let mut spans = Vec::with_capacity(25);
        spans.push(Span::styled(
            format!("{label:<width$}", width = MATRIX_LABEL_WIDTH as usize),
            if day_idx >= 5 {
                Style::default().fg(theme::ACCENT_DIM).bg(theme::BG)
            } else {
                theme::text_dim()
            },
        ));
        for hour in 0..24 {
            let level = matrix_level(profile.matrix[day_idx][hour], max_cell);
            let (glyph, color) = level_glyph_and_color(level, cell_width);
            spans.push(Span::styled(
                glyph,
                Style::default().fg(color).bg(theme::BG),
            ));
        }
        frame.render_widget(
            Line::from(spans),
            Rect::new(
                inner.x,
                inner.y + 1 + u16::try_from(day_idx).unwrap_or(0),
                inner.width,
                1,
            ),
        );
    }

    if inner.height >= 9 {
        let peak_str = profile.peak_hour.map_or_else(
            || "—".to_string(),
            |hour| format!("{hour:02}:00–{hour:02}:59"),
        );
        let summary = Line::from(vec![
            Span::styled("Peak ", theme::text_dim()),
            Span::styled(peak_str, theme::text_bold()),
            Span::styled("  ·  Weekday ", theme::text_dim()),
            Span::styled(format!("{:.1}%", profile.weekday_share_pct), theme::text()),
            Span::styled("  ·  Weekend ", theme::text_dim()),
            Span::styled(format!("{:.1}%", profile.weekend_share_pct), theme::text()),
            Span::styled("  ·  ", theme::text_dim()),
            Span::styled("·", Style::default().fg(theme::BORDER).bg(theme::BG)),
            Span::styled("░", Style::default().fg(level_color(1)).bg(theme::BG)),
            Span::styled("▒", Style::default().fg(level_color(2)).bg(theme::BG)),
            Span::styled("▓", Style::default().fg(level_color(3)).bg(theme::BG)),
            Span::styled("█", Style::default().fg(level_color(4)).bg(theme::BG)),
        ]);
        frame.render_widget(summary, Rect::new(inner.x, inner.y + 8, inner.width, 1));
    }
}

fn render_provider_share(frame: &mut Frame, area: Rect, profile: &ActivityProfileData) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border())
        .title(Span::styled(" Provider Share ", theme::header()))
        .style(theme::card());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width < 16 {
        return;
    }

    if profile.providers.is_empty() {
        frame.render_widget(
            Paragraph::new("No provider data").style(theme::card_secondary()),
            inner,
        );
        return;
    }

    let name_width = 11_usize;
    let show_reqs = inner.width >= 54;
    let show_tokens = inner.width >= 42;
    let max_rows = inner.height as usize;

    for (row_idx, provider) in profile.providers.iter().take(max_rows).enumerate() {
        let name = truncate_label(&provider.name, name_width);
        let pct_str = format!("{:5.1}%", provider.share_pct);
        let cost_str = format_cost(provider.cost);
        let tok_str = format_tokens_short(provider.tokens);
        let req_str = format!("{} req", provider.requests);

        let mut suffix_len = 2 + pct_str.len() + 2 + cost_str.len();
        if show_tokens {
            suffix_len += 2 + tok_str.len();
        }
        if show_reqs {
            suffix_len += 2 + req_str.len();
        }

        let bar_budget = usize::from(inner.width).saturating_sub(name_width + 2 + suffix_len);
        let bar_width = bar_budget.clamp(4, 24);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let filled =
            ((provider.share_pct.clamp(0.0, 100.0) / 100.0) * bar_width as f64).round() as usize;
        let filled = filled.min(bar_width);
        let empty = bar_width.saturating_sub(filled);

        let color = theme::provider_color(&provider.name);
        let mut spans = vec![
            Span::styled(
                format!("{name:<name_width$}"),
                Style::default()
                    .fg(color)
                    .bg(theme::SURFACE)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ", theme::card()),
            Span::styled(
                "█".repeat(filled),
                Style::default().fg(color).bg(theme::SURFACE),
            ),
            Span::styled(
                "░".repeat(empty),
                Style::default().fg(theme::BORDER).bg(theme::SURFACE),
            ),
            Span::styled(format!("  {pct_str}"), theme::card_value()),
            Span::styled(format!("  {cost_str}"), theme::card()),
        ];

        if show_tokens {
            spans.push(Span::styled(
                format!("  {tok_str}"),
                theme::card_secondary(),
            ));
        }
        if show_reqs {
            spans.push(Span::styled(
                format!("  {req_str}"),
                theme::card_secondary(),
            ));
        }

        frame.render_widget(
            Line::from(spans),
            Rect::new(
                inner.x,
                inner.y + u16::try_from(row_idx).unwrap_or(0),
                inner.width,
                1,
            ),
        );
    }
}

fn render_session_shape(frame: &mut Frame, area: Rect, shape: &SessionShape) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border())
        .title(Span::styled(" Session Shape ", theme::header()))
        .style(theme::card());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width < 16 {
        return;
    }

    if shape.session_count == 0 {
        frame.render_widget(
            Paragraph::new("No session IDs recorded").style(theme::card_secondary()),
            inner,
        );
        return;
    }

    let rows = [
        ("Sessions", format!("{}", shape.session_count)),
        (
            "Reqs / sess",
            format!(
                "med {:.1} · p90 {:.1}",
                shape.median_requests, shape.p90_requests
            ),
        ),
        (
            "Cost / sess",
            format!(
                "med {} · p90 {}",
                format_cost(shape.median_cost),
                format_cost(shape.p90_cost)
            ),
        ),
        (
            "Avg tokens",
            format!("{} / sess", format_tokens_short(shape.avg_tokens)),
        ),
    ];

    for (idx, (label, value)) in rows.iter().take(inner.height as usize).enumerate() {
        let line = Line::from(vec![
            Span::styled(format!("{label:<13}"), theme::card_label()),
            Span::styled(value.clone(), theme::card_value()),
        ]);
        frame.render_widget(
            line,
            Rect::new(
                inner.x,
                inner.y + u16::try_from(idx).unwrap_or(0),
                inner.width,
                1,
            ),
        );
    }
}

fn build_hour_axis(cell_width: u16) -> String {
    let width = 24 * usize::from(cell_width);
    let mut buf = vec![b' '; width];
    let step = if cell_width >= 2 { 2 } else { 3 };
    for hour in (0..24).step_by(step) {
        let label = format!("{hour:02}");
        let pos = hour * usize::from(cell_width);
        for (i, byte) in label.bytes().enumerate() {
            if let Some(slot) = buf.get_mut(pos + i) {
                *slot = byte;
            }
        }
    }
    String::from_utf8(buf).unwrap_or_default()
}

fn matrix_level(tokens: u64, max_tokens: u64) -> u8 {
    if tokens == 0 || max_tokens == 0 {
        return 0;
    }
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let level = ((tokens as f64 / max_tokens as f64).sqrt() * 4.0).ceil() as u8;
    level.clamp(1, 4)
}

fn level_color(level: u8) -> Color {
    match level {
        0 => theme::BORDER,
        1 => Color::Rgb(42, 74, 118),
        2 => Color::Rgb(62, 118, 178),
        3 => Color::Rgb(78, 168, 212),
        _ => theme::CYAN,
    }
}

fn level_glyph_and_color(level: u8, cell_width: u16) -> (&'static str, Color) {
    let glyph = match (level, cell_width) {
        (0, 1) => "·",
        (0, _) => "· ",
        (1, 1) => "░",
        (1, _) => "░░",
        (2, 1) => "▒",
        (2, _) => "▒▒",
        (3, 1) => "▓",
        (3, _) => "▓▓",
        (_, 1) => "█",
        (_, _) => "██",
    };
    (glyph, level_color(level))
}

fn truncate_label(label: &str, max_chars: usize) -> String {
    if label.chars().count() <= max_chars {
        return label.to_string();
    }
    let mut out: String = label.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use chrono::{TimeZone, Utc};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    fn rec(
        day: u32,
        hour: u32,
        model: &str,
        tokens: u64,
        cost: f64,
        session: Option<&str>,
    ) -> Record {
        // July 2026: 2026-07-06 is Monday, 2026-07-11 is Saturday, 2026-07-12 is Sunday
        Record {
            timestamp: Utc.with_ymd_and_hms(2026, 7, day, hour, 15, 0).unwrap(),
            provider: Cow::Borrowed("test"),
            model: Some(model.to_string()),
            input_tokens: tokens,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(cost),
            message_id: None,
            request_id: None,
            session_id: session.map(str::to_string),
        }
    }

    #[test]
    fn buckets_24x7_matrix_peak_hour_and_weekday_weekend_share() {
        let records = vec![
            // Monday (day 6) at 14:00 -> 600 tokens
            rec(6, 14, "claude-opus-5", 400, 0.8, Some("s1")),
            rec(6, 14, "claude-opus-5", 200, 0.4, Some("s1")),
            // Tuesday (day 7) at 09:00 -> 200 tokens
            rec(7, 9, "gpt-5", 200, 0.3, Some("s2")),
            // Saturday (day 11) at 20:00 -> 200 tokens
            rec(11, 20, "gemini-2.5-flash", 200, 0.1, Some("s3")),
        ];

        let profile = ActivityProfileData::from_records_in(&records, TimezoneMode::Utc);
        assert_eq!(profile.matrix[0][14], 600); // Mon 14:00
        assert_eq!(profile.matrix[1][9], 200); // Tue 09:00
        assert_eq!(profile.matrix[5][20], 200); // Sat 20:00
        assert_eq!(profile.peak_hour, Some(14));
        assert!((profile.weekday_share_pct - 80.0).abs() < 1e-6);
        assert!((profile.weekend_share_pct - 20.0).abs() < 1e-6);
    }

    #[test]
    fn computes_provider_share_sorted_by_cost_descending() {
        let records = vec![
            rec(6, 10, "gpt-5", 1_000, 1.0, Some("s1")),
            rec(6, 11, "claude-sonnet-4-6", 500, 3.0, Some("s1")),
        ];

        let profile = ActivityProfileData::from_records_in(&records, TimezoneMode::Utc);
        assert_eq!(profile.providers.len(), 2);
        assert_eq!(profile.providers[0].name, "Anthropic");
        assert!((profile.providers[0].share_pct - 75.0).abs() < 1e-6);
        assert_eq!(profile.providers[1].name, "OpenAI");
        assert!((profile.providers[1].share_pct - 25.0).abs() < 1e-6);
    }

    #[test]
    fn computes_session_percentiles_and_ignores_empty_session_ids() {
        // 5 sessions with request counts [1, 2, 3, 4, 10] and costs [1.0, 2.0, 3.0, 4.0, 10.0]
        let mut records = Vec::new();
        for (idx, count) in [1_u64, 2, 3, 4, 10].into_iter().enumerate() {
            let sid = format!("sess-{idx}");
            for _ in 0..count {
                records.push(rec(6, 12, "gpt-5", 100, 1.0, Some(&sid)));
            }
        }
        // Records without session IDs should not be counted as sessions
        records.push(rec(6, 12, "gpt-5", 500, 5.0, None));
        records.push(rec(6, 12, "gpt-5", 500, 5.0, Some("   ")));

        let profile = ActivityProfileData::from_records_in(&records, TimezoneMode::Utc);
        assert_eq!(profile.session_shape.session_count, 5);
        assert!((profile.session_shape.median_requests - 3.0).abs() < 1e-6);
        // p90 of [1, 2, 3, 4, 10]: rank = 0.9 * 4 = 3.6 -> 4 + 0.6 * (10 - 4) = 7.6
        assert!((profile.session_shape.p90_requests - 7.6).abs() < 1e-6);
        assert!((profile.session_shape.median_cost - 3.0).abs() < 1e-6);
        assert!((profile.session_shape.p90_cost - 7.6).abs() < 1e-6);
        // Total session tokens = (1+2+3+4+10)*100 = 2000 -> avg = 400
        assert_eq!(profile.session_shape.avg_tokens, 400);
    }

    #[test]
    fn percentile_handles_empty_single_and_interpolated_slices() {
        assert!((percentile_f64(&[], 50.0) - 0.0).abs() < 1e-9);
        assert!((percentile_f64(&[42.0], 90.0) - 42.0).abs() < 1e-9);
        assert!((percentile_f64(&[1.0, 2.0, 3.0, 4.0], 50.0) - 2.5).abs() < 1e-9);
    }

    #[test]
    fn renders_safely_across_wide_narrow_tiny_and_empty_states() {
        let records = vec![
            rec(6, 14, "claude-opus-5", 10_000, 1.25, Some("s1")),
            rec(8, 10, "gpt-5", 5_000, 0.50, Some("s2")),
        ];
        let profile = ActivityProfileData::from_records_in(&records, TimezoneMode::Utc);

        for (width, height, data) in [
            (120, 28, Some(&profile)),
            (64, 24, Some(&profile)),
            (20, 8, Some(&profile)),
            (80, 20, None),
        ] {
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    render(frame, area, data);
                })
                .unwrap();

            if width == 120 {
                let text: String = terminal
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(ratatui::buffer::Cell::symbol)
                    .collect();
                assert!(text.contains("24×7 Activity Matrix"));
                assert!(text.contains("Provider Share"));
                assert!(text.contains("Session Shape"));
                assert!(text.contains("Anthropic"));
                assert!(text.contains("14:00"));
            }
        }
    }
}
