use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Duration, NaiveDate, Utc};
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use super::{build_fullscreen_controls, intensity_level, provider_name, FullscreenControl};
use crate::config::{TimezoneMode, TuiTheme};
use crate::render::{format_cost, format_tokens_short};
use crate::timestamp;
use crate::tui::app::FullscreenView;
use crate::tui::hit::{block_top_title_area, default_hover_style, rect_contains, LineBuilder};
use crate::tui::theme;
use crate::types::Record;

const LABEL_WIDTH: u16 = 4;
const WEEKS_IN_YEAR: usize = 53;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeatmapClick {
    Control(FullscreenControl),
    SelectDate(NaiveDate),
    FilterDashboard(NaiveDate),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeatmapHover {
    Control(FullscreenControl),
    Cell(NaiveDate),
    FilterPill,
}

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

#[derive(Debug, Clone, Default)]
struct DayAccumulator {
    total_tokens: u64,
    total_cost: f64,
    request_count: u64,
    provider_tokens: BTreeMap<String, u64>,
}

/// Pre-aggregated daily accumulator map for fast incremental heatmap merging.
#[derive(Debug, Clone, Default)]
pub struct HeatmapBase {
    days: BTreeMap<NaiveDate, DayAccumulator>,
}

impl HeatmapBase {
    /// Aggregate records in `tz`, keeping only records with local date `>= min_date` when given.
    #[must_use]
    pub fn from_records_in(
        records: &[Record],
        tz: TimezoneMode,
        min_date: Option<NaiveDate>,
    ) -> Self {
        let mut base = Self::default();
        base.fold_records_in(records, tz, min_date);
        base
    }

    fn fold_records_in(
        &mut self,
        records: &[Record],
        tz: TimezoneMode,
        min_date: Option<NaiveDate>,
    ) {
        for record in records {
            let tokens = record.total_tokens();
            if tokens == 0 {
                continue;
            }
            let date = timestamp::date_for(record.timestamp, tz);
            if min_date.is_some_and(|min| date < min) {
                continue;
            }
            let provider = provider_name(record);
            let day = self.days.entry(date).or_default();
            day.total_tokens = day.total_tokens.saturating_add(tokens);
            day.total_cost += record.cost_usd.unwrap_or(0.0);
            day.request_count = day.request_count.saturating_add(1);
            let entry = day.provider_tokens.entry(provider).or_default();
            *entry = entry.saturating_add(tokens);
        }
    }

    /// Merge `recent` records onto this historical base and return sorted `HeatmapDay` rows.
    #[must_use]
    pub fn merge_records_in(
        &self,
        recent: &[Record],
        tz: TimezoneMode,
        min_date: Option<NaiveDate>,
    ) -> Vec<HeatmapDay> {
        let mut combined = self.clone();
        combined.fold_records_in(recent, tz, min_date);
        combined.finalize()
    }

    #[must_use]
    fn finalize(self) -> Vec<HeatmapDay> {
        self.days
            .into_iter()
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
}

/// Aggregate records into chronological per-day contributions (UTC).
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub fn build_heatmap_data(records: &[Record]) -> Vec<HeatmapDay> {
    build_heatmap_data_in(records, TimezoneMode::Utc)
}

/// Aggregate records into chronological per-day contributions in `tz`.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub fn build_heatmap_data_in(records: &[Record], tz: TimezoneMode) -> Vec<HeatmapDay> {
    HeatmapBase::from_records_in(records, tz, None).finalize()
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

/// Return the Monday that begins the full 53-week grid ending `today`.
#[must_use]
pub fn full_year_start(today: NaiveDate) -> NaiveDate {
    monday_of_week(today) - Duration::weeks((WEEKS_IN_YEAR - 1) as i64)
}

/// Return the `(min_date, max_date)` bounds of the rendered heatmap grid.
///
/// Falls back to the full 53-week range ending `today` when `area` is too small.
#[must_use]
pub fn grid_bounds(area: Rect, today: NaiveDate) -> (NaiveDate, NaiveDate) {
    grid_geometry(area, today).map_or_else(
        || (full_year_start(today), today),
        |grid| (grid.display_start, grid.today),
    )
}

/// Move a heatmap cursor date by `delta_days` within `[min_date, max_date]`.
///
/// Horizontal week steps (`|delta_days| == 7`) stay put when the target week
/// column falls outside `[min_date, max_date]` so the cursor does not jump weekdays.
#[must_use]
pub fn move_cursor(
    current: NaiveDate,
    delta_days: i64,
    min_date: NaiveDate,
    max_date: NaiveDate,
) -> NaiveDate {
    let candidate = current + Duration::days(delta_days);
    if delta_days.abs() == 7 {
        if candidate < min_date || candidate > max_date {
            current.clamp(min_date, max_date)
        } else {
            candidate
        }
    } else {
        candidate.clamp(min_date, max_date)
    }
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

/// Render a responsive contribution heatmap for the twelve months ending today (UTC).
#[cfg_attr(not(test), allow(dead_code))]
pub fn render(frame: &mut Frame, area: Rect, data: &[HeatmapDay]) {
    render_in(frame, area, data, Utc::now().date_naive(), None, false);
}

/// Render a responsive contribution heatmap for the twelve months ending `today`.
pub fn render_in(
    frame: &mut Frame,
    area: Rect,
    data: &[HeatmapDay],
    today: NaiveDate,
    selected_date: Option<NaiveDate>,
    no_cost: bool,
) {
    render_interactive(
        frame,
        area,
        data,
        today,
        selected_date,
        no_cost,
        false,
        None,
    );
}

/// Render the contribution heatmap with fullscreen navigation controls and hover feedback.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(crate) fn render_interactive(
    frame: &mut Frame,
    area: Rect,
    data: &[HeatmapDay],
    today: NaiveDate,
    selected_date: Option<NaiveDate>,
    no_cost: bool,
    is_already_filtered: bool,
    hovered: Option<HeatmapHover>,
) {
    let hovered_ctrl = match hovered {
        Some(HeatmapHover::Control(c)) => Some(c),
        _ => None,
    };
    let hovered_cell = match hovered {
        Some(HeatmapHover::Cell(d)) => Some(d),
        _ => None,
    };
    let filter_hovered = matches!(hovered, Some(HeatmapHover::FilterPill));

    let controls = build_fullscreen_controls(FullscreenView::Heatmap, area.width, 68);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(theme::border())
        .title(Span::styled(
            " Contributions · last 12 months ",
            theme::header(),
        ))
        .style(theme::text());
    if area.width >= 24 {
        block = block.title_top(controls.into_line(hovered_ctrl.as_ref(), Alignment::Right));
    }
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
            spans.push(render_cell_span_interactive(
                cell_date,
                today,
                Some(active_cursor),
                hovered_cell == Some(cell_date),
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

    let preview = hovered_cell
        .filter(|&d| d != active_cursor)
        .map(|d| (d, day_map.get(&d).copied()));
    render_footer(
        frame,
        grid.inner,
        active_cursor,
        day_map.get(&active_cursor).copied(),
        preview,
        &summarize_heatmap(data, today),
        no_cost,
        is_already_filtered,
        filter_hovered,
    );
}

/// Resolve a pointer click inside the fullscreen contribution heatmap.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub(crate) fn hit_test(
    area: Rect,
    data: &[HeatmapDay],
    today: NaiveDate,
    selected_date: Option<NaiveDate>,
    no_cost: bool,
    is_already_filtered: bool,
    col: u16,
    row: u16,
) -> Option<HeatmapClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    let controls = build_fullscreen_controls(FullscreenView::Heatmap, area.width, 68);
    if area.width >= 24 && row == area.y {
        if let Some(ctrl) = controls.hit_at(block_top_title_area(area), Alignment::Right, col, row)
        {
            return Some(HeatmapClick::Control(ctrl));
        }
    }
    if data.is_empty() {
        return None;
    }
    if let Some(date) = date_at(area, today, col, row) {
        return Some(HeatmapClick::SelectDate(date));
    }
    let grid = grid_geometry(area, today)?;
    let active_cursor = selected_date
        .unwrap_or_else(|| default_selected_date(data, today))
        .clamp(grid.display_start, today);
    let day_map: HashMap<NaiveDate, &HeatmapDay> = data.iter().map(|d| (d.date, d)).collect();
    if let Some((line_area, builder)) = footer_selected_line_builder(
        grid.inner,
        active_cursor,
        day_map.get(&active_cursor).copied(),
        None,
        no_cost,
        is_already_filtered,
    ) {
        if builder
            .hit_at(line_area, Alignment::Left, col, row)
            .is_some()
        {
            return Some(HeatmapClick::FilterDashboard(active_cursor));
        }
    }
    None
}

/// Resolve pointer hover inside the fullscreen contribution heatmap.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub(crate) fn hover_at(
    area: Rect,
    data: &[HeatmapDay],
    today: NaiveDate,
    selected_date: Option<NaiveDate>,
    no_cost: bool,
    is_already_filtered: bool,
    col: u16,
    row: u16,
) -> Option<HeatmapHover> {
    if !rect_contains(area, col, row) {
        return None;
    }
    let controls = build_fullscreen_controls(FullscreenView::Heatmap, area.width, 68);
    if area.width >= 24 && row == area.y {
        if let Some(ctrl) = controls.hit_at(block_top_title_area(area), Alignment::Right, col, row)
        {
            return Some(HeatmapHover::Control(ctrl));
        }
    }
    if data.is_empty() {
        return None;
    }
    if let Some(date) = date_at(area, today, col, row) {
        return Some(HeatmapHover::Cell(date));
    }
    let grid = grid_geometry(area, today)?;
    let active_cursor = selected_date
        .unwrap_or_else(|| default_selected_date(data, today))
        .clamp(grid.display_start, today);
    let day_map: HashMap<NaiveDate, &HeatmapDay> = data.iter().map(|d| (d.date, d)).collect();
    if let Some((line_area, builder)) = footer_selected_line_builder(
        grid.inner,
        active_cursor,
        day_map.get(&active_cursor).copied(),
        None,
        no_cost,
        is_already_filtered,
    ) {
        if builder
            .hit_at(line_area, Alignment::Left, col, row)
            .is_some()
        {
            return Some(HeatmapHover::FilterPill);
        }
    }
    None
}

/// Render a single contribution heatmap cell span, shared across fullscreen and Bento mini heatmap.
#[must_use]
pub(crate) fn render_cell_span_interactive(
    cell_date: NaiveDate,
    today: NaiveDate,
    active_cursor: Option<NaiveDate>,
    hovered: bool,
    day: Option<&HeatmapDay>,
    max_tokens: u64,
    cell_width: u16,
) -> Span<'static> {
    if cell_date > today {
        return Span::raw(" ".repeat(usize::from(cell_width)));
    }
    let is_selected = active_cursor == Some(cell_date);
    if let Some(day) = day.filter(|d| d.total_tokens > 0) {
        if is_selected {
            let glyph = if cell_width == 1 { "▣" } else { "▣ " };
            let style = if hovered {
                Style::default()
                    .fg(theme::selection_fg())
                    .bg(theme::accent())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(theme::bg())
                    .bg(theme::fg_bright())
                    .add_modifier(Modifier::BOLD)
            };
            Span::styled(glyph, style)
        } else {
            let level = intensity_level(day.total_tokens, max_tokens);
            let color = intensity_color(theme::provider_color(&day.dominant_provider), level);
            let mut style = Style::default().fg(color);
            if hovered {
                style = style
                    .fg(theme::fg_bright())
                    .bg(theme::surface_hover())
                    .add_modifier(Modifier::BOLD);
            }
            Span::styled("█".repeat(usize::from(cell_width)), style)
        }
    } else if is_selected {
        let glyph = if cell_width == 1 { "□" } else { "□ " };
        let style = if hovered {
            Style::default()
                .fg(theme::selection_fg())
                .bg(theme::surface_hover())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(theme::fg_bright())
                .bg(theme::accent())
                .add_modifier(Modifier::BOLD)
        };
        Span::styled(glyph, style)
    } else {
        let empty = if cell_width == 1 { "·" } else { "· " };
        let empty_color = theme::empty_cell_color();
        let mut style = Style::default().fg(empty_color);
        if hovered {
            style = style
                .fg(theme::fg_bright())
                .bg(theme::surface_hover())
                .add_modifier(Modifier::BOLD);
        }
        Span::styled(empty, style)
    }
}

#[allow(clippy::too_many_lines)]
fn footer_selected_line_builder(
    inner: Rect,
    selected_date: NaiveDate,
    selected_day: Option<&HeatmapDay>,
    preview: Option<(NaiveDate, Option<&HeatmapDay>)>,
    no_cost: bool,
    is_already_filtered: bool,
) -> Option<(Rect, LineBuilder<()>)> {
    let footer_rows = inner.height.saturating_sub(8);
    if footer_rows == 0 {
        return None;
    }

    let start_y = if footer_rows >= 3 {
        inner.y + 9
    } else {
        inner.y + 8
    };

    let compact = inner.width < 88;
    let sep = if compact { " · " } else { "  ·  " };
    let sep_w = sep.chars().count();
    let (display_date, display_day, is_preview) = match preview {
        Some((d, day)) => (d, day, true),
        None => (selected_date, selected_day, false),
    };

    let pill = if is_already_filtered {
        if compact {
            "[Clear]"
        } else {
            "[Clear filter]"
        }
    } else if compact {
        "[Filter →]"
    } else {
        "[Filter day →]"
    };
    let pill_w = pill.chars().count();
    let show_pill = usize::from(inner.width) >= pill_w.saturating_add(4);
    let detail_budget = if show_pill {
        usize::from(inner.width).saturating_sub(pill_w + sep_w)
    } else {
        usize::from(inner.width)
    };

    let mut b = LineBuilder::new();
    let prefix = if is_preview { "Hover " } else { "Selected " };
    let date_label = if compact {
        display_date.format("%m-%d (%a)").to_string()
    } else {
        display_date.format("%Y-%m-%d (%a)").to_string()
    };
    if !compact && prefix.chars().count() + date_label.chars().count() <= detail_budget {
        b.push_raw(prefix, theme::text_dim());
    }
    let full_date_label = display_date.format("%Y-%m-%d (%a)").to_string();
    let chosen_date = if b.width() + full_date_label.chars().count() <= detail_budget {
        full_date_label
    } else {
        date_label
    };
    if b.width() + chosen_date.chars().count() <= detail_budget {
        b.push_raw(chosen_date, theme::text_bold());
    }

    let push_seg = |builder: &mut LineBuilder<()>, text: String, style: Style| {
        let need = if builder.width() > 0 { sep_w } else { 0 } + text.chars().count();
        if builder.width() + need <= detail_budget {
            if builder.width() > 0 {
                builder.push_raw(sep, theme::text_dim());
            }
            builder.push_raw(text, style);
        }
    };

    if let Some(day) = display_day {
        let tok_label = if compact {
            format!("{} tok", format_tokens_short(day.total_tokens))
        } else {
            format!("{} tokens", format_tokens_short(day.total_tokens))
        };
        let req_label = if compact || day.request_count == 1 {
            format!("{} req", day.request_count)
        } else {
            format!("{} reqs", day.request_count)
        };
        push_seg(&mut b, tok_label, theme::text());
        if !no_cost {
            push_seg(&mut b, format_cost(day.total_cost), theme::text_bold());
        }
        push_seg(&mut b, req_label, theme::text());
        push_seg(
            &mut b,
            day.dominant_provider.clone(),
            Style::default()
                .fg(theme::provider_color(&day.dominant_provider))
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
        );
    } else {
        push_seg(&mut b, "No activity".to_string(), theme::text_dim());
    }

    if show_pill {
        if b.width() > 0 {
            b.push_raw(sep, theme::text_dim());
        }
        let pill_style = Style::default()
            .fg(theme::accent())
            .bg(theme::bg())
            .add_modifier(Modifier::BOLD);
        b.push_action(pill, pill_style, default_hover_style(pill_style), ());
    }

    Some((Rect::new(inner.x, start_y, inner.width, 1), b))
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn render_footer(
    frame: &mut Frame,
    inner: Rect,
    selected_date: NaiveDate,
    selected_day: Option<&HeatmapDay>,
    preview: Option<(NaiveDate, Option<&HeatmapDay>)>,
    summary: &HeatmapSummary,
    no_cost: bool,
    is_already_filtered: bool,
    filter_hovered: bool,
) {
    let Some((selected_area, builder)) = footer_selected_line_builder(
        inner,
        selected_date,
        selected_day,
        preview,
        no_cost,
        is_already_filtered,
    ) else {
        return;
    };
    let hovered = filter_hovered.then_some(());
    frame.render_widget(
        builder.into_line(hovered.as_ref(), Alignment::Left),
        selected_area,
    );

    let start_y = selected_area.y;
    let compact = inner.width < 88;
    let sep = if compact { " · " } else { "  ·  " };

    if start_y + 1 < inner.y + inner.height {
        let cur_label = if compact {
            format!("{}d cur", summary.current_streak_days)
        } else {
            format!("{}d current", summary.current_streak_days)
        };
        let longest_label = if compact {
            format!("{}d max", summary.longest_streak_days)
        } else {
            format!("{}d longest", summary.longest_streak_days)
        };
        let active_label = if compact {
            format!("{}d", summary.active_days)
        } else {
            format!("{} days", summary.active_days)
        };
        let mut streak_spans = vec![
            Span::styled("Streak ", theme::text_dim()),
            Span::styled(
                cur_label,
                if summary.current_streak_days > 0 {
                    Style::default()
                        .fg(theme::green())
                        .bg(theme::bg())
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme::text_dim()
                },
            ),
            Span::styled(" · ", theme::text_dim()),
            Span::styled(longest_label, theme::text()),
            Span::styled(format!("{sep}Active "), theme::text_dim()),
            Span::styled(active_label, theme::text()),
        ];

        if let Some((busiest_date, busiest_tokens)) = summary.busiest_day {
            streak_spans.extend([
                Span::styled(format!("{sep}Busiest "), theme::text_dim()),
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
    let mut last_written_end = 0_usize;

    for week in 0..weeks {
        let date = start + Duration::weeks(week as i64);
        if previous_month == Some(date.month()) {
            continue;
        }
        previous_month = Some(date.month());
        let label = date.format("%b").to_string();
        let offset = week * cell_width;
        if offset < last_written_end || offset + label.len() > line.len() {
            continue;
        }
        for (index, byte) in label.bytes().enumerate() {
            line[offset + index] = byte;
        }
        last_written_end = offset + label.len() + 1;
    }

    String::from_utf8(line).unwrap_or_default()
}

fn intensity_color(color: Color, level: u8) -> Color {
    let scale = match level {
        0 => 0.0,
        1 => 0.3,
        2 => 0.5,
        3 => 0.75,
        _ => 1.0,
    };
    match theme::current_theme() {
        TuiTheme::Light => theme::lerp_color(theme::surface(), color, scale),
        TuiTheme::Dark | TuiTheme::Colorblind => match color {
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
        },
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
            cache_creation_1h_tokens: 0,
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
    fn cursor_navigation_preserves_weekday_at_horizontal_edges() {
        let min_date = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(); // Mon
        let max_date = NaiveDate::from_ymd_opt(2026, 7, 10).unwrap(); // Fri
        let mid = NaiveDate::from_ymd_opt(2026, 7, 8).unwrap(); // Wed
        let first_week_wed = NaiveDate::from_ymd_opt(2026, 1, 7).unwrap(); // Wed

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
        // Horizontal week step past right edge stays on Wednesday instead of jumping to Friday
        assert_eq!(move_cursor(mid, 7, min_date, max_date), mid);
        // Horizontal week step past left edge stays on Wednesday instead of jumping to Monday
        assert_eq!(
            move_cursor(first_week_wed, -7, min_date, max_date),
            first_week_wed
        );
        assert_eq!(move_cursor(min_date, -7, min_date, max_date), min_date);
        // Single-day vertical steps still clamp to bounds
        assert_eq!(move_cursor(max_date, 1, min_date, max_date), max_date);
        assert_eq!(move_cursor(min_date, -1, min_date, max_date), min_date);
    }

    #[test]
    fn month_labels_never_collide_on_short_leading_month() {
        // 2025-07-28 is Monday (Jul), next Monday 2025-08-04 is Aug (week 1).
        let start = NaiveDate::from_ymd_opt(2025, 7, 28).unwrap();
        for cell_width in [1_usize, 2] {
            let labels = build_month_labels(start, WEEKS_IN_YEAR, cell_width);
            assert!(
                !labels.contains("JAug") && !labels.contains("JaAug") && !labels.contains("JulAug"),
                "month label collision at cell_width={cell_width}: {labels:?}"
            );
            // Every contiguous alpha token must be a valid 3-char month abbreviation
            for token in labels.split_whitespace() {
                assert_eq!(
                    token.len(),
                    3,
                    "unexpected merged/truncated month label {token:?} in {labels:?}"
                );
            }
        }
    }

    #[test]
    fn incremental_heatmap_base_merges_overlapping_day_and_respects_min_date() {
        let historical = vec![
            record(1, "claude-opus-5", 100, 50, Some(0.25)),
            record(2, "claude-opus-5", 200, 0, Some(0.40)),
        ];
        let recent = vec![
            record(2, "gpt-5", 300, 0, Some(0.60)),
            record(3, "gemini-2.5-flash", 50, 50, Some(0.10)),
        ];
        let min_date = NaiveDate::from_ymd_opt(2026, 7, 2).unwrap();

        let base = HeatmapBase::from_records_in(&historical, TimezoneMode::Utc, Some(min_date));
        let merged = base.merge_records_in(&recent, TimezoneMode::Utc, Some(min_date));

        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].date, NaiveDate::from_ymd_opt(2026, 7, 2).unwrap());
        assert_eq!(merged[0].total_tokens, 500);
        assert!((merged[0].total_cost - 1.0).abs() < 1e-9);
        assert_eq!(merged[0].request_count, 2);
        assert_eq!(merged[0].dominant_provider, "OpenAI");
        assert_eq!(merged[1].date, NaiveDate::from_ymd_opt(2026, 7, 3).unwrap());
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

        for width in [20, 80, 120] {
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
                        false,
                    );
                })
                .unwrap();

            let buf = terminal.backend().buffer();
            let rendered: String = buf
                .content()
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect();

            if width == 80 {
                assert!(rendered.contains("2026-07-14 (Tue)"));
                assert!(rendered.contains("Anthropic"));
                assert!(rendered.contains("2d cur"));
                assert!(rendered.contains("2d max"));
                assert!(rendered.contains("Active 2d"));
                assert!(rendered.contains("Busiest 2026-07-14 (2.5K)"));
            }
            if width == 120 {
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

    fn rgb_luminance(color: Color) -> f64 {
        let Color::Rgb(r, g, b) = color else {
            panic!("expected RGB color, got {color:?}");
        };
        0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b)
    }

    #[test]
    fn heatmap_intensity_scales_correctly_for_light_and_dark_themes() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        theme::set_theme(TuiTheme::Light);
        let light_base = theme::provider_color("Anthropic");
        let light_l1 = intensity_color(light_base, 1);
        let light_l4 = intensity_color(light_base, 4);
        assert!(
            rgb_luminance(light_l4) < rgb_luminance(light_l1),
            "Light theme: Level 4 ({light_l4:?}) must be darker than Level 1 ({light_l1:?})"
        );
        assert_eq!(light_l4, light_base);

        theme::set_theme(TuiTheme::Dark);
        let dark_base = theme::provider_color("Anthropic");
        let dark_l1 = intensity_color(dark_base, 1);
        let dark_l4 = intensity_color(dark_base, 4);
        assert!(
            rgb_luminance(dark_l4) > rgb_luminance(dark_l1),
            "Dark theme: Level 4 ({dark_l4:?}) must be brighter than Level 1 ({dark_l1:?})"
        );
        assert_eq!(dark_l4, dark_base);
    }

    #[test]
    fn no_cost_mode_omits_dollar_amounts_in_heatmap_footer() {
        let today = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let data = [day(2026, 7, 14, 2_500, 0.0, 4)];
        let backend = TestBackend::new(100, 14);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                render_in(
                    frame,
                    frame.area(),
                    &data,
                    today,
                    Some(NaiveDate::from_ymd_opt(2026, 7, 14).unwrap()),
                    true,
                );
            })
            .unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(!rendered.contains("$0.00"));
        assert!(rendered.contains("2.5K tokens"));
        assert!(rendered.contains("Anthropic"));
    }

    #[test]
    fn fullscreen_controls_and_filter_day_pill_hit_test() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let today = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let target = NaiveDate::from_ymd_opt(2026, 7, 14).unwrap();
        let data = [day(2026, 7, 14, 2_500, 1.25, 4)];
        let area = Rect::new(0, 0, 100, 15);
        let mut terminal = Terminal::new(TestBackend::new(100, 15)).unwrap();
        terminal
            .draw(|frame| {
                render_interactive(
                    frame,
                    area,
                    &data,
                    today,
                    Some(target),
                    false,
                    false,
                    Some(HeatmapHover::FilterPill),
                );
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let top_row: String = (0..100).map(|x| buf[(x, 0)].symbol()).collect();
        let col_of = |s: &str, needle: &str| {
            let idx = s.find(needle).unwrap();
            u16::try_from(s[..idx].chars().count()).unwrap()
        };
        let spikes_x = col_of(&top_row, "Spikes") + 1;
        let esc_x = col_of(&top_row, "[← Esc]") + 2;
        assert_eq!(
            hit_test(area, &data, today, Some(target), false, false, spikes_x, 0),
            Some(HeatmapClick::Control(super::FullscreenControl::Switch(
                crate::tui::app::FullscreenView::SpikeChart
            )))
        );
        assert_eq!(
            hit_test(area, &data, today, Some(target), false, false, esc_x, 0),
            Some(HeatmapClick::Control(super::FullscreenControl::Close))
        );

        let grid = grid_geometry(area, today).unwrap();
        let filter_row = grid.inner.y + 9;
        let row_str: String = (0..100).map(|x| buf[(x, filter_row)].symbol()).collect();
        let pill_x = col_of(&row_str, "[Filter day →]") + 2;
        assert_eq!(
            hit_test(
                area,
                &data,
                today,
                Some(target),
                false,
                false,
                pill_x,
                filter_row
            ),
            Some(HeatmapClick::FilterDashboard(target))
        );
    }

    #[test]
    fn heatmap_hover_preview_clear_filter_and_narrow_pill_work() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let today = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let target = NaiveDate::from_ymd_opt(2026, 7, 14).unwrap();
        let data = [
            day(2026, 7, 14, 2_500, 1.25, 4),
            day(2026, 7, 15, 5_000, 2.50, 8),
        ];

        // 1. Hovering another cell previews its stats in footer & filtered mode shows [Clear filter].
        let area_wide = Rect::new(0, 0, 100, 15);
        let mut term = Terminal::new(TestBackend::new(100, 15)).unwrap();
        term.draw(|frame| {
            render_interactive(
                frame,
                area_wide,
                &data,
                today,
                Some(target),
                false,
                true,
                Some(HeatmapHover::Cell(today)),
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        let grid = grid_geometry(area_wide, today).unwrap();
        let filter_row = grid.inner.y + 9;
        let row_str: String = (0..100).map(|x| buf[(x, filter_row)].symbol()).collect();
        assert!(row_str.contains("Hover 2026-07-15"), "{row_str}");
        assert!(row_str.contains("[Clear filter]"), "{row_str}");

        // 2. Narrow 40-col width still fits and hit-tests the action pill cleanly.
        let area_narrow = Rect::new(0, 0, 40, 14);
        let mut narrow_term = Terminal::new(TestBackend::new(40, 14)).unwrap();
        narrow_term
            .draw(|frame| {
                render_interactive(
                    frame,
                    area_narrow,
                    &data,
                    today,
                    Some(target),
                    false,
                    false,
                    None,
                );
            })
            .unwrap();
        let n_buf = narrow_term.backend().buffer();
        let n_grid = grid_geometry(area_narrow, today).unwrap();
        let n_row = n_grid.inner.y + 9;
        let n_str: String = (0..40).map(|x| n_buf[(x, n_row)].symbol()).collect();
        assert!(n_str.contains("[Filter →]"), "{n_str}");
        let idx = n_str.find("[Filter →]").unwrap();
        let n_pill_x = u16::try_from(n_str[..idx].chars().count()).unwrap() + 1;
        assert_eq!(
            hit_test(
                area_narrow,
                &data,
                today,
                Some(target),
                false,
                false,
                n_pill_x,
                n_row
            ),
            Some(HeatmapClick::FilterDashboard(target))
        );

        // 3. Hovered selected cell uses distinct styling compared to plain selected cell.
        let plain = render_cell_span_interactive(
            target,
            today,
            Some(target),
            false,
            Some(&data[0]),
            5_000,
            2,
        );
        let hov_sel = render_cell_span_interactive(
            target,
            today,
            Some(target),
            true,
            Some(&data[0]),
            5_000,
            2,
        );
        assert_ne!(plain.style.bg, hov_sel.style.bg);
    }
}
