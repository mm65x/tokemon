use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Duration, NaiveDate, Utc};
use ratatui::layout::Rect;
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

const LABEL_WIDTH: u16 = 4;
const WEEKS_IN_YEAR: usize = 53;

/// Aggregated usage for one day in the contribution grid.
#[derive(Debug, Clone, PartialEq)]
pub struct HeatmapDay {
    pub date: NaiveDate,
    pub total_tokens: u64,
    pub total_cost: f64,
    pub request_count: u64,
    pub dominant_provider: String,
}

/// Streak and summary metrics derived from daily heatmap contributions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeatmapSummary {
    pub current_streak_days: u32,
    pub longest_streak_days: u32,
    pub active_days: usize,
    pub busiest_day: Option<(NaiveDate, u64)>,
}

/// Computed layout metrics shared between rendering, mouse hit-testing, and cursor clamping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeatmapGrid {
    pub inner: Rect,
    pub cell_width: u16,
    pub visible_weeks: usize,
    pub display_start: NaiveDate,
    pub today: NaiveDate,
}

#[derive(Default)]
struct DayAccumulator {
    total_tokens: u64,
    total_cost: f64,
    request_count: u64,
    provider_tokens: BTreeMap<String, u64>,
}

/// Aggregate records into chronological per-day contributions (UTC).
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub fn build_heatmap_data(records: &[Record]) -> Vec<HeatmapDay> {
    build_heatmap_data_in(records, TimezoneMode::Utc)
}

/// Aggregate records into chronological per-day contributions in `tz`.
#[must_use]
pub fn build_heatmap_data_in(records: &[Record], tz: TimezoneMode) -> Vec<HeatmapDay> {
    let mut days: BTreeMap<NaiveDate, DayAccumulator> = BTreeMap::new();

    for record in records {
        let tokens = record.total_tokens();
        if tokens == 0 {
            continue;
        }

        let provider = provider_name(record);
        let day = days
            .entry(timestamp::date_for(record.timestamp, tz))
            .or_default();
        day.total_tokens = day.total_tokens.saturating_add(tokens);
        day.total_cost += record.cost_usd.unwrap_or(0.0);
        day.request_count = day.request_count.saturating_add(1);
        let entry = day.provider_tokens.entry(provider).or_default();
        *entry = entry.saturating_add(tokens);
    }

    days.into_iter()
        .map(|(date, day)| {
            let dominant_provider = day
                .provider_tokens
                .into_iter()
                .max_by(|(provider_a, tokens_a), (provider_b, tokens_b)| {
                    tokens_a
                        .cmp(tokens_b)
                        .then_with(|| provider_b.cmp(provider_a))
                })
                .map_or_else(|| "Other".to_string(), |(provider, _)| provider);
            HeatmapDay {
                date,
                total_tokens: day.total_tokens,
                total_cost: day.total_cost,
                request_count: day.request_count,
                dominant_provider,
            }
        })
        .collect()
}

/// Compute streak lengths, active day count, and busiest day up to `today`.
///
/// Current streak counts consecutive active days ending on `today`, or ending
/// on `today - 1 day` if `today` has no recorded activity yet.
#[must_use]
pub fn summarize_heatmap(data: &[HeatmapDay], today: NaiveDate) -> HeatmapSummary {
    let mut active: BTreeMap<NaiveDate, u64> = BTreeMap::new();
    for day in data {
        if day.total_tokens > 0 && day.date <= today {
            let entry = active.entry(day.date).or_default();
            *entry = entry.saturating_add(day.total_tokens);
        }
    }

    let active_days = active.len();
    let busiest_day = active
        .iter()
        .max_by(|(date_a, tokens_a), (date_b, tokens_b)| {
            tokens_a.cmp(tokens_b).then_with(|| date_a.cmp(date_b))
        })
        .map(|(&date, &tokens)| (date, tokens));

    let mut longest_streak_days = 0_u32;
    let mut run = 0_u32;
    let mut prev_date: Option<NaiveDate> = None;
    for &date in active.keys() {
        if prev_date.is_some_and(|prev| prev + Duration::days(1) == date) {
            run = run.saturating_add(1);
        } else {
            run = 1;
        }
        longest_streak_days = longest_streak_days.max(run);
        prev_date = Some(date);
    }

    let mut current_streak_days = 0_u32;
    let anchor = if active.contains_key(&today) {
        Some(today)
    } else {
        let yesterday = today - Duration::days(1);
        active.contains_key(&yesterday).then_some(yesterday)
    };
    if let Some(mut cursor) = anchor {
        while active.contains_key(&cursor) {
            current_streak_days = current_streak_days.saturating_add(1);
            cursor -= Duration::days(1);
        }
    }

    HeatmapSummary {
        current_streak_days,
        longest_streak_days,
        active_days,
        busiest_day,
    }
}

/// Pick the default selected date: the latest active day on or before `today`, or `today`.
#[must_use]
pub fn default_selected_date(data: &[HeatmapDay], today: NaiveDate) -> NaiveDate {
    data.iter()
        .filter(|day| day.total_tokens > 0 && day.date <= today)
        .map(|day| day.date)
        .max()
        .unwrap_or(today)
}

/// Compute the visible grid geometry for `area` and `today`, or `None` if too small.
#[must_use]
pub fn grid_geometry(area: Rect, today: NaiveDate) -> Option<HeatmapGrid> {
    let block = Block::default().borders(Borders::ALL);
    let inner = block.inner(area);

    if inner.width < 18 || inner.height < 8 {
        return None;
    }

    let available_width = inner.width.saturating_sub(LABEL_WIDTH);
    let cell_width = u16::from(available_width >= (WEEKS_IN_YEAR as u16 * 2)) + 1;
    let visible_weeks = ((available_width / cell_width) as usize).min(WEEKS_IN_YEAR);
    if visible_weeks == 0 {
        return None;
    }

    let current_monday = monday_of_week(today);
    let display_start = current_monday - Duration::weeks((visible_weeks - 1) as i64);

    Some(HeatmapGrid {
        inner,
        cell_width,
        visible_weeks,
        display_start,
        today,
    })
}

/// Return the `(min_date, max_date)` bounds of the rendered heatmap grid.
///
/// Falls back to the full 53-week range ending `today` when `area` is too small.
#[must_use]
pub fn grid_bounds(area: Rect, today: NaiveDate) -> (NaiveDate, NaiveDate) {
    grid_geometry(area, today).map_or_else(
        || {
            let start = monday_of_week(today) - Duration::weeks((WEEKS_IN_YEAR - 1) as i64);
            (start, today)
        },
        |grid| (grid.display_start, grid.today),
    )
}

/// Move a heatmap cursor date by `delta_days`, clamped to `[min_date, max_date]`.
#[must_use]
pub fn move_cursor(
    current: NaiveDate,
    delta_days: i64,
    min_date: NaiveDate,
    max_date: NaiveDate,
) -> NaiveDate {
    (current + Duration::days(delta_days)).clamp(min_date, max_date)
}

/// Map a terminal cell `(col, row)` inside `area` to the corresponding heatmap date.
#[must_use]
pub fn date_at(area: Rect, today: NaiveDate, col: u16, row: u16) -> Option<NaiveDate> {
    let grid = grid_geometry(area, today)?;
    let grid_top = grid.inner.y.saturating_add(1);
    let grid_bottom = grid_top.saturating_add(7);
    if row < grid_top || row >= grid_bottom {
        return None;
    }

    let grid_left = grid.inner.x.saturating_add(LABEL_WIDTH);
    if col < grid_left {
        return None;
    }

    let rel_col = col - grid_left;
    let week = usize::from(rel_col / grid.cell_width);
    if week >= grid.visible_weeks {
        return None;
    }

    let day_index = usize::from(row - grid_top);
    let cell_date =
        grid.display_start + Duration::weeks(week as i64) + Duration::days(day_index as i64);
    (cell_date <= grid.today).then_some(cell_date)
}

fn provider_name(record: &Record) -> String {
    let provider = display::infer_api_provider(record.model.as_deref().unwrap_or(""));
    if provider.is_empty() {
        "Other".to_string()
    } else {
        provider.to_string()
    }
}

/// Render a responsive contribution heatmap for the twelve months ending today (UTC).
#[cfg_attr(not(test), allow(dead_code))]
pub fn render(frame: &mut Frame, area: Rect, data: &[HeatmapDay]) {
    render_in(frame, area, data, Utc::now().date_naive(), None);
}

/// Render a responsive contribution heatmap for the twelve months ending `today`.
pub fn render_in(
    frame: &mut Frame,
    area: Rect,
    data: &[HeatmapDay],
    today: NaiveDate,
    selected_date: Option<NaiveDate>,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border())
        .title(Span::styled(
            " Contributions · last 12 months ",
            theme::header(),
        ))
        .style(theme::text());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(grid) = grid_geometry(area, today) else {
        render_message(frame, inner, "Terminal too small for contribution heatmap");
        return;
    };
    if data.is_empty() {
        render_message(frame, inner, "No usage data for the last 12 months");
        return;
    }

    let day_map: HashMap<NaiveDate, &HeatmapDay> = data.iter().map(|day| (day.date, day)).collect();
    let max_tokens = data
        .iter()
        .filter(|day| day.date >= grid.display_start && day.date <= today)
        .map(|day| day.total_tokens)
        .max()
        .unwrap_or(0);
    let active_cursor = selected_date
        .unwrap_or_else(|| default_selected_date(data, today))
        .clamp(grid.display_start, today);

    let month_labels = build_month_labels(
        grid.display_start,
        grid.visible_weeks,
        grid.cell_width as usize,
    );
    frame.render_widget(
        Line::from(vec![
            Span::raw(" ".repeat(LABEL_WIDTH as usize)),
            Span::styled(month_labels, theme::text_dim()),
        ]),
        Rect::new(grid.inner.x, grid.inner.y, grid.inner.width, 1),
    );

    let labels = ["Mon", "", "Wed", "", "Fri", "", ""];
    for (day_index, label) in labels.iter().enumerate() {
        let mut spans = Vec::with_capacity(grid.visible_weeks + 1);
        spans.push(Span::styled(
            format!("{label:<width$}", width = LABEL_WIDTH as usize),
            theme::text_dim(),
        ));

        for week in 0..grid.visible_weeks {
            let cell_date = grid.display_start
                + Duration::weeks(week as i64)
                + Duration::days(day_index as i64);
            spans.push(render_cell_span(
                cell_date,
                today,
                active_cursor,
                day_map.get(&cell_date).copied(),
                max_tokens,
                grid.cell_width,
            ));
        }

        frame.render_widget(
            Line::from(spans),
            Rect::new(
                grid.inner.x,
                grid.inner.y + 1 + u16::try_from(day_index).unwrap_or(0),
                grid.inner.width,
                1,
            ),
        );
    }

    render_footer(
        frame,
        grid.inner,
        active_cursor,
        day_map.get(&active_cursor).copied(),
        &summarize_heatmap(data, today),
    );
}

fn render_cell_span(
    cell_date: NaiveDate,
    today: NaiveDate,
    active_cursor: NaiveDate,
    day: Option<&HeatmapDay>,
    max_tokens: u64,
    cell_width: u16,
) -> Span<'static> {
    if cell_date > today {
        return Span::raw(" ".repeat(usize::from(cell_width)));
    }
    let is_selected = cell_date == active_cursor;
    if let Some(day) = day {
        if is_selected {
            let glyph = if cell_width == 1 { "▣" } else { "▣ " };
            Span::styled(
                glyph,
                Style::default()
                    .fg(theme::BG)
                    .bg(theme::FG_BRIGHT)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            let level = intensity_level(day.total_tokens, max_tokens);
            let color = intensity_color(theme::provider_color(&day.dominant_provider), level);
            Span::styled(
                "█".repeat(usize::from(cell_width)),
                Style::default().fg(color),
            )
        }
    } else if is_selected {
        let glyph = if cell_width == 1 { "□" } else { "□ " };
        Span::styled(
            glyph,
            Style::default()
                .fg(theme::FG_BRIGHT)
                .bg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        let empty = if cell_width == 1 { "·" } else { "· " };
        Span::styled(empty, Style::default().fg(theme::BORDER))
    }
}

fn render_footer(
    frame: &mut Frame,
    inner: Rect,
    selected_date: NaiveDate,
    selected_day: Option<&HeatmapDay>,
    summary: &HeatmapSummary,
) {
    let footer_rows = inner.height.saturating_sub(8);
    if footer_rows == 0 {
        return;
    }

    let start_y = if footer_rows >= 3 {
        inner.y + 9
    } else {
        inner.y + 8
    };

    let date_label = selected_date.format("%Y-%m-%d (%a)").to_string();
    let mut selected_spans = vec![
        Span::styled("Selected ", theme::text_dim()),
        Span::styled(date_label, theme::text_bold()),
        Span::styled("  ·  ", theme::text_dim()),
    ];

    if let Some(day) = selected_day {
        let req_label = if day.request_count == 1 {
            "1 req".to_string()
        } else {
            format!("{} reqs", day.request_count)
        };
        selected_spans.extend([
            Span::styled(
                format!("{} tokens", format_tokens_short(day.total_tokens)),
                theme::text(),
            ),
            Span::styled("  ·  ", theme::text_dim()),
            Span::styled(format_cost(day.total_cost), theme::text_bold()),
            Span::styled("  ·  ", theme::text_dim()),
            Span::styled(req_label, theme::text()),
            Span::styled("  ·  ", theme::text_dim()),
            Span::styled(
                day.dominant_provider.clone(),
                Style::default()
                    .fg(theme::provider_color(&day.dominant_provider))
                    .bg(theme::BG)
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
    } else {
        selected_spans.push(Span::styled("No activity", theme::text_dim()));
    }

    frame.render_widget(
        Line::from(selected_spans),
        Rect::new(inner.x, start_y, inner.width, 1),
    );

    if start_y + 1 < inner.y + inner.height {
        let mut streak_spans = vec![
            Span::styled("Streak ", theme::text_dim()),
            Span::styled(
                format!("{}d current", summary.current_streak_days),
                if summary.current_streak_days > 0 {
                    Style::default()
                        .fg(theme::GREEN)
                        .bg(theme::BG)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme::text_dim()
                },
            ),
            Span::styled(" · ", theme::text_dim()),
            Span::styled(
                format!("{}d longest", summary.longest_streak_days),
                theme::text(),
            ),
            Span::styled("  ·  Active ", theme::text_dim()),
            Span::styled(format!("{} days", summary.active_days), theme::text()),
        ];

        if let Some((busiest_date, busiest_tokens)) = summary.busiest_day {
            streak_spans.extend([
                Span::styled("  ·  Busiest ", theme::text_dim()),
                Span::styled(
                    format!(
                        "{} ({})",
                        busiest_date.format("%Y-%m-%d"),
                        format_tokens_short(busiest_tokens)
                    ),
                    theme::text(),
                ),
            ]);
        }

        frame.render_widget(
            Line::from(streak_spans),
            Rect::new(inner.x, start_y + 1, inner.width, 1),
        );
    }
}

fn render_message(frame: &mut Frame, area: Rect, message: &str) {
    frame.render_widget(Paragraph::new(message).style(theme::text_dim()), area);
}

fn monday_of_week(date: NaiveDate) -> NaiveDate {
    date - Duration::days(i64::from(date.weekday().num_days_from_monday()))
}

fn build_month_labels(start: NaiveDate, weeks: usize, cell_width: usize) -> String {
    let mut line = vec![b' '; weeks * cell_width];
    let mut previous_month = None;

    for week in 0..weeks {
        let date = start + Duration::weeks(week as i64);
        if previous_month == Some(date.month()) {
            continue;
        }
        previous_month = Some(date.month());
        let label = date.format("%b").to_string();
        let offset = week * cell_width;
        for (index, byte) in label.bytes().enumerate() {
            if let Some(slot) = line.get_mut(offset + index) {
                *slot = byte;
            }
        }
    }

    String::from_utf8(line).unwrap_or_default()
}

fn intensity_level(tokens: u64, max_tokens: u64) -> u8 {
    if tokens == 0 || max_tokens == 0 {
        return 0;
    }
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let level = ((tokens as f64 / max_tokens as f64).sqrt() * 4.0).ceil() as u8;
    level.clamp(1, 4)
}

fn intensity_color(color: Color, level: u8) -> Color {
    let scale = match level {
        0 => 0.0,
        1 => 0.3,
        2 => 0.5,
        3 => 0.75,
        _ => 1.0,
    };
    match color {
        Color::Rgb(red, green, blue) =>
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Color::Rgb(
                (f64::from(red) * scale) as u8,
                (f64::from(green) * scale) as u8,
                (f64::from(blue) * scale) as u8,
            )
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use chrono::{TimeZone, Utc};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    fn record(day: u32, model: &str, input: u64, output: u64, cost: Option<f64>) -> Record {
        Record {
            timestamp: Utc.with_ymd_and_hms(2026, 7, day, 12, 0, 0).unwrap(),
            provider: Cow::Borrowed("test"),
            model: Some(model.to_string()),
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            thinking_tokens: 0,
            cost_usd: cost,
            message_id: None,
            request_id: None,
            session_id: None,
        }
    }

    fn day(y: i32, m: u32, d: u32, tokens: u64, cost: f64, reqs: u64) -> HeatmapDay {
        HeatmapDay {
            date: NaiveDate::from_ymd_opt(y, m, d).unwrap(),
            total_tokens: tokens,
            total_cost: cost,
            request_count: reqs,
            dominant_provider: "Anthropic".to_string(),
        }
    }

    #[test]
    fn aggregates_days_costs_requests_and_dominant_provider() {
        let records = vec![
            record(2, "claude-opus-5", 100, 50, Some(0.25)),
            record(2, "gpt-5", 400, 50, Some(0.75)),
            record(1, "gemini-2.5-flash", 40, 10, Some(0.05)),
        ];

        let days = build_heatmap_data(&records);

        assert_eq!(days.len(), 2);
        assert_eq!(days[0].date, NaiveDate::from_ymd_opt(2026, 7, 1).unwrap());
        assert_eq!(days[0].total_tokens, 50);
        assert!((days[0].total_cost - 0.05).abs() < 1e-9);
        assert_eq!(days[0].request_count, 1);
        assert_eq!(days[0].dominant_provider, "Google");

        assert_eq!(days[1].total_tokens, 600);
        assert!((days[1].total_cost - 1.00).abs() < 1e-9);
        assert_eq!(days[1].request_count, 2);
        assert_eq!(days[1].dominant_provider, "OpenAI");
    }

    #[test]
    fn summarize_heatmap_computes_streaks_active_days_and_busiest() {
        let today = NaiveDate::from_ymd_opt(2026, 7, 10).unwrap();
        let data = vec![
            day(2026, 7, 1, 100, 0.1, 1),
            day(2026, 7, 2, 200, 0.2, 2),
            day(2026, 7, 3, 500, 0.5, 3),
            day(2026, 7, 4, 150, 0.1, 1),
            // gap on 5, 6, 7
            day(2026, 7, 8, 300, 0.3, 2),
            day(2026, 7, 9, 400, 0.4, 2),
            day(2026, 7, 10, 250, 0.2, 1),
        ];

        let summary = summarize_heatmap(&data, today);
        assert_eq!(summary.current_streak_days, 3);
        assert_eq!(summary.longest_streak_days, 4);
        assert_eq!(summary.active_days, 7);
        assert_eq!(
            summary.busiest_day,
            Some((NaiveDate::from_ymd_opt(2026, 7, 3).unwrap(), 500))
        );
    }

    #[test]
    fn summarize_heatmap_keeps_streak_alive_when_active_yesterday_only() {
        let today = NaiveDate::from_ymd_opt(2026, 7, 10).unwrap();
        let data = vec![day(2026, 7, 8, 100, 0.1, 1), day(2026, 7, 9, 200, 0.2, 2)];

        let summary = summarize_heatmap(&data, today);
        assert_eq!(summary.current_streak_days, 2);
        assert_eq!(summary.longest_streak_days, 2);

        // Broken when neither today nor yesterday is active
        let broken = summarize_heatmap(&[day(2026, 7, 7, 100, 0.1, 1)], today);
        assert_eq!(broken.current_streak_days, 0);
        assert_eq!(broken.longest_streak_days, 1);

        // Empty dataset
        let empty = summarize_heatmap(&[], today);
        assert_eq!(empty.current_streak_days, 0);
        assert_eq!(empty.longest_streak_days, 0);
        assert_eq!(empty.active_days, 0);
        assert_eq!(empty.busiest_day, None);
    }

    #[test]
    fn cursor_navigation_clamps_to_grid_bounds() {
        let min_date = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let max_date = NaiveDate::from_ymd_opt(2026, 7, 10).unwrap();
        let mid = NaiveDate::from_ymd_opt(2026, 7, 8).unwrap();

        assert_eq!(
            move_cursor(mid, 1, min_date, max_date),
            NaiveDate::from_ymd_opt(2026, 7, 9).unwrap()
        );
        assert_eq!(
            move_cursor(mid, -1, min_date, max_date),
            NaiveDate::from_ymd_opt(2026, 7, 7).unwrap()
        );
        assert_eq!(
            move_cursor(mid, -7, min_date, max_date),
            NaiveDate::from_ymd_opt(2026, 7, 1).unwrap()
        );
        assert_eq!(move_cursor(mid, 7, min_date, max_date), max_date);
        assert_eq!(move_cursor(min_date, -7, min_date, max_date), min_date);
    }

    #[test]
    fn date_at_maps_cells_and_rejects_out_of_bounds_or_future_dates() {
        // 2026-07-15 is a Wednesday (day_index = 2)
        let today = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let area = Rect::new(0, 1, 120, 16);
        let grid = grid_geometry(area, today).expect("grid should fit");
        assert_eq!(grid.cell_width, 2);
        assert_eq!(grid.visible_weeks, WEEKS_IN_YEAR);

        let grid_left = grid.inner.x + LABEL_WIDTH;
        let grid_top = grid.inner.y + 1;

        // First cell (week 0, Monday) == display_start
        assert_eq!(
            date_at(area, today, grid_left, grid_top),
            Some(grid.display_start)
        );
        // Second character of the same 2-wide cell maps to the same date
        assert_eq!(
            date_at(area, today, grid_left + 1, grid_top),
            Some(grid.display_start)
        );
        // Last column, Wednesday (day_index = 2) == today
        let last_week_col =
            grid_left + u16::try_from(grid.visible_weeks - 1).unwrap() * grid.cell_width;
        assert_eq!(
            date_at(area, today, last_week_col, grid_top + 2),
            Some(today)
        );
        // Last column, Thursday (day_index = 3) is in the future -> None
        assert_eq!(date_at(area, today, last_week_col, grid_top + 3), None);
        // Header row, label column, and footer row -> None
        assert_eq!(date_at(area, today, grid_left, grid.inner.y), None);
        assert_eq!(date_at(area, today, grid.inner.x, grid_top), None);
        assert_eq!(date_at(area, today, grid_left, grid_top + 7), None);
    }

    #[test]
    fn intensity_is_bounded_and_handles_empty_data() {
        assert_eq!(intensity_level(0, 0), 0);
        assert_eq!(intensity_level(1, 100), 1);
        assert_eq!(intensity_level(25, 100), 2);
        assert_eq!(intensity_level(100, 100), 4);
    }

    #[test]
    fn empty_and_small_render_areas_are_safe() {
        for (width, height) in [(10, 3), (40, 12)] {
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    render(frame, area, &[]);
                })
                .unwrap();
        }
    }

    #[test]
    fn populated_heatmap_renders_cursor_and_detail_footer() {
        let today = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let data = [
            day(2026, 7, 14, 2_500, 0.42, 4),
            day(2026, 7, 15, 1_000, 0.15, 2),
        ];

        for width in [20, 120] {
            let backend = TestBackend::new(width, 14);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    render_in(
                        frame,
                        area,
                        &data,
                        today,
                        Some(NaiveDate::from_ymd_opt(2026, 7, 14).unwrap()),
                    );
                })
                .unwrap();

            if width == 120 {
                let buf = terminal.backend().buffer();
                let rendered: String = buf
                    .content()
                    .iter()
                    .map(ratatui::buffer::Cell::symbol)
                    .collect();
                assert!(rendered.contains("▣"));
                assert!(rendered.contains("2026-07-14"));
                assert!(rendered.contains("$0.42"));
                assert!(rendered.contains("4 reqs"));
                assert!(rendered.contains("Anthropic"));
                assert!(rendered.contains("2d current"));
                assert!(rendered.contains("Active 2 days"));
            }
        }
    }
}
