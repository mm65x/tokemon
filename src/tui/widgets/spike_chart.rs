use std::collections::BTreeMap;

use chrono::{DateTime, Duration, NaiveDate, Utc};
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use super::bento::BentoData;
use super::{
    build_fullscreen_controls, dominant_provider_legend_spans, provider_name,
    render_vertical_bars_with_y_axis, vertical_bar_slot_at, y_axis_gutter_width, FullscreenControl,
};
use crate::config::TimezoneMode;
use crate::render::{format_cost, format_tokens_short};
use crate::timestamp;
use crate::tui::app::FullscreenView;
use crate::tui::hit::{block_top_title_area, default_hover_style, rect_contains, LineBuilder};
use crate::tui::theme;
use crate::types::Record;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum SpikeViewMode {
    #[default]
    Spikes5m,
    HourlyToday,
    Daily14d,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpikeClick {
    Control(FullscreenControl),
    SetMode(SpikeViewMode),
    PinBucket(usize),
    SelectDate(NaiveDate),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpikeHover {
    Control(FullscreenControl),
    Mode(SpikeViewMode),
    Bucket(usize),
}

/// One token-usage bucket in the spike chart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpikeBucket {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub dominant_provider: String,
}

impl SpikeBucket {
    #[must_use]
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

/// A bounded time series ready for responsive rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpikeSeries {
    pub start: DateTime<Utc>,
    pub bucket_seconds: u32,
    pub buckets: Vec<SpikeBucket>,
}

/// Aggregate records into fixed-width time buckets.
#[must_use]
pub fn build_spike_data(
    records: &[Record],
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    bucket_seconds: u32,
) -> SpikeSeries {
    let bucket_seconds = bucket_seconds.max(1);
    let span_seconds = (end - start).num_seconds().max(0);
    let bucket_count = if span_seconds == 0 {
        0
    } else {
        ((span_seconds + i64::from(bucket_seconds) - 1) / i64::from(bucket_seconds)) as usize
    };
    let mut input = vec![0_u64; bucket_count];
    let mut output = vec![0_u64; bucket_count];
    let mut providers: Vec<BTreeMap<String, u64>> = vec![BTreeMap::new(); bucket_count];

    for record in records {
        if record.timestamp < start || record.timestamp >= end {
            continue;
        }
        let offset = (record.timestamp - start).num_seconds();
        let index = (offset / i64::from(bucket_seconds)) as usize;
        if index >= bucket_count {
            continue;
        }

        let input_tokens = record
            .input_tokens
            .saturating_add(record.cache_read_tokens)
            .saturating_add(record.cache_creation_tokens)
            .saturating_add(record.cache_creation_1h_tokens);
        let output_tokens = record.output_tokens.saturating_add(record.thinking_tokens);
        input[index] = input[index].saturating_add(input_tokens);
        output[index] = output[index].saturating_add(output_tokens);

        let provider = provider_name(record);
        let total = input_tokens.saturating_add(output_tokens);
        let entry = providers[index].entry(provider).or_default();
        *entry = entry.saturating_add(total);
    }

    let buckets = input
        .into_iter()
        .zip(output)
        .zip(providers)
        .map(|((input_tokens, output_tokens), provider_tokens)| {
            let dominant_provider = provider_tokens
                .into_iter()
                .max_by(|(provider_a, tokens_a), (provider_b, tokens_b)| {
                    tokens_a
                        .cmp(tokens_b)
                        .then_with(|| provider_b.cmp(provider_a))
                })
                .map_or_else(|| "Other".to_string(), |(provider, _)| provider);
            SpikeBucket {
                input_tokens,
                output_tokens,
                dominant_provider,
            }
        })
        .collect();

    SpikeSeries {
        start,
        bucket_seconds,
        buckets,
    }
}

fn build_mode_tabs(mode: SpikeViewMode, width: u16) -> LineBuilder<SpikeViewMode> {
    let mut b = LineBuilder::new();
    let dim = theme::text_dim();
    let active_style = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let hover = |base: Style| default_hover_style(base);
    let tab_style = |m: SpikeViewMode| if mode == m { active_style } else { dim };

    b.push_raw(" ", dim);
    if width >= 54 {
        b.push_action(
            "5m Spikes",
            tab_style(SpikeViewMode::Spikes5m),
            hover(tab_style(SpikeViewMode::Spikes5m)),
            SpikeViewMode::Spikes5m,
        );
        b.push_raw(" │ ", dim);
        b.push_action(
            "1h Today",
            tab_style(SpikeViewMode::HourlyToday),
            hover(tab_style(SpikeViewMode::HourlyToday)),
            SpikeViewMode::HourlyToday,
        );
        b.push_raw(" │ ", dim);
        b.push_action(
            "14d Trend",
            tab_style(SpikeViewMode::Daily14d),
            hover(tab_style(SpikeViewMode::Daily14d)),
            SpikeViewMode::Daily14d,
        );
    } else {
        let label = match mode {
            SpikeViewMode::Spikes5m => "Token spikes · 5m buckets",
            SpikeViewMode::HourlyToday => "Today hourly",
            SpikeViewMode::Daily14d => "14d Trend",
        };
        b.push_raw(label, theme::header());
    }
    b.push_raw(" ", dim);
    b
}

/// Render recent token volume as provider-coloured spikes (UTC footer).
#[allow(dead_code)]
pub fn render(frame: &mut Frame, area: Rect, series: Option<&SpikeSeries>) {
    render_in(frame, area, series, TimezoneMode::Utc);
}

/// Render recent token volume as provider-coloured spikes with `tz` clock labels.
pub fn render_in(frame: &mut Frame, area: Rect, series: Option<&SpikeSeries>, tz: TimezoneMode) {
    let bucket_label = series.map_or(5, |data| data.bucket_seconds / 60);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(theme::border())
        .title(Span::styled(
            format!(" Token spikes · {bucket_label}m buckets "),
            theme::header(),
        ))
        .style(theme::text());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    render_5m_spikes_body(frame, inner, series, tz, None, None);
}

/// Render the fullscreen Velocity / Token Spikes view with mode switcher, unified bars, and hover.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_interactive(
    frame: &mut Frame,
    area: Rect,
    series: Option<&SpikeSeries>,
    bento: &BentoData,
    mode: SpikeViewMode,
    tz: TimezoneMode,
    no_cost: bool,
    selected_date: Option<NaiveDate>,
    pinned_bucket: Option<usize>,
    hovered: Option<SpikeHover>,
) {
    let hovered_ctrl = match hovered {
        Some(SpikeHover::Control(c)) => Some(c),
        _ => None,
    };
    let hovered_mode = match hovered {
        Some(SpikeHover::Mode(m)) => Some(m),
        _ => None,
    };
    let hovered_bucket = match hovered {
        Some(SpikeHover::Bucket(idx)) => Some(idx),
        _ => None,
    };

    let tabs = build_mode_tabs(mode, area.width);
    let controls = build_fullscreen_controls(FullscreenView::SpikeChart, area.width, 74);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(theme::border())
        .title(tabs.into_line(hovered_mode.as_ref(), Alignment::Left))
        .style(theme::text());
    if area.width >= 24 {
        block = block.title_top(controls.into_line(hovered_ctrl.as_ref(), Alignment::Right));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    match mode {
        SpikeViewMode::Spikes5m => {
            render_5m_spikes_body(frame, inner, series, tz, pinned_bucket, hovered_bucket);
        }
        SpikeViewMode::HourlyToday => {
            render_hourly_today_body(frame, inner, bento, no_cost, pinned_bucket, hovered_bucket);
        }
        SpikeViewMode::Daily14d => {
            render_daily_14d_body(frame, inner, bento, no_cost, selected_date, hovered_bucket);
        }
    }
}

fn render_chart_legend_row<'a>(
    frame: &mut Frame,
    area: Rect,
    gutter_w: usize,
    providers: impl Iterator<Item = Option<&'a str>>,
) {
    let max_w = usize::from(area.width).saturating_sub(gutter_w);
    let legend = dominant_provider_legend_spans(providers, 5, max_w);
    if legend.is_empty() {
        return;
    }
    let mut spans = Vec::with_capacity(legend.len() + 1);
    if gutter_w > 0 {
        spans.push(Span::styled(" ".repeat(gutter_w), theme::text()));
    }
    spans.extend(legend);
    frame.render_widget(Line::from(spans), area);
}

fn render_chart_lines(frame: &mut Frame, inner: Rect, lines: Vec<Line<'static>>) {
    for (row, line) in lines.into_iter().enumerate() {
        frame.render_widget(
            line,
            Rect::new(
                inner.x,
                inner.y + u16::try_from(row).unwrap_or(0),
                inner.width,
                1,
            ),
        );
    }
}

fn render_chart_footer(frame: &mut Frame, inner: Rect, footer: String) {
    frame.render_widget(
        Paragraph::new(footer).style(theme::text_dim()),
        Rect::new(
            inner.x,
            inner.y + inner.height.saturating_sub(1),
            inner.width,
            1,
        ),
    );
}

fn render_5m_spikes_body(
    frame: &mut Frame,
    inner: Rect,
    series: Option<&SpikeSeries>,
    tz: TimezoneMode,
    pinned_bucket: Option<usize>,
    hovered_bucket: Option<usize>,
) {
    if inner.width < 12 || inner.height < 4 {
        render_message(frame, inner, "Terminal too small for spike chart");
        return;
    }
    let Some(series) = series else {
        render_message(frame, inner, "No token activity for today");
        return;
    };

    let gutter_w = y_axis_gutter_width(usize::from(inner.width), 12);
    let plot_w = usize::from(inner.width).saturating_sub(gutter_w);
    let visible_count = plot_w.min(series.buckets.len());
    let offset = series.buckets.len().saturating_sub(visible_count);
    let visible = &series.buckets[offset..];
    let max_tokens = visible
        .iter()
        .map(SpikeBucket::total_tokens)
        .max()
        .unwrap_or(0);
    if max_tokens == 0 {
        render_message(frame, inner, "No token activity for today");
        return;
    }

    let show_legend = inner.height >= 5;
    let reserve_rows: u16 = if show_legend { 2 } else { 1 };
    let chart_height = usize::from(inner.height.saturating_sub(reserve_rows)).max(1);
    let bar_inputs: Vec<(f64, ratatui::style::Color)> = visible
        .iter()
        .map(|bucket| {
            (
                bucket.total_tokens() as f64,
                theme::provider_color(&bucket.dominant_provider),
            )
        })
        .collect();
    render_chart_lines(
        frame,
        inner,
        render_vertical_bars_with_y_axis(
            &bar_inputs,
            usize::from(inner.width),
            chart_height,
            gutter_w,
            false,
            pinned_bucket.filter(|&i| i < visible.len()),
            hovered_bucket,
        ),
    );

    if show_legend {
        render_chart_legend_row(
            frame,
            Rect::new(
                inner.x,
                inner.y + u16::try_from(chart_height).unwrap_or(0),
                inner.width,
                1,
            ),
            gutter_w,
            visible.iter().map(|b| Some(b.dominant_provider.as_str())),
        );
    }

    let visible_start =
        series.start + Duration::seconds((offset as i64) * i64::from(series.bucket_seconds));
    let totals = visible
        .iter()
        .fold((0_u64, 0_u64), |(input, output), bucket| {
            (
                input.saturating_add(bucket.input_tokens),
                output.saturating_add(bucket.output_tokens),
            )
        });
    let footer = if let Some(bucket) = hovered_bucket
        .or(pinned_bucket)
        .and_then(|s| visible.get(s))
    {
        let slot = hovered_bucket.or(pinned_bucket).unwrap_or(0);
        let bucket_ts =
            visible_start + Duration::seconds((slot as i64) * i64::from(series.bucket_seconds));
        format!(
            "{} · {} · {} tok (in {} / out {})",
            timestamp::format_hhmm_in(bucket_ts, tz),
            bucket.dominant_provider,
            format_tokens_short(bucket.total_tokens()),
            format_tokens_short(bucket.input_tokens),
            format_tokens_short(bucket.output_tokens),
        )
    } else {
        format!(
            "{}  in {}  out {}  → now",
            timestamp::format_hhmm_in(visible_start, tz),
            format_tokens_short(totals.0),
            format_tokens_short(totals.1)
        )
    };
    render_chart_footer(frame, inner, footer);
}

#[allow(clippy::too_many_lines)]
fn render_hourly_today_body(
    frame: &mut Frame,
    inner: Rect,
    bento: &BentoData,
    no_cost: bool,
    pinned_bucket: Option<usize>,
    hovered_bucket: Option<usize>,
) {
    if inner.width < 24 || inner.height < 4 {
        render_message(frame, inner, "Terminal too small for hourly chart");
        return;
    }
    let use_tokens = no_cost || !bento.today_hourly_cost.iter().any(|&c| c > 0.0);
    let max_val = if use_tokens {
        bento.today_hourly_tokens.iter().copied().max().unwrap_or(0) as f64
    } else {
        bento
            .today_hourly_cost
            .iter()
            .copied()
            .fold(0.0_f64, f64::max)
    };
    if max_val <= 0.0 {
        render_message(frame, inner, "No token activity for today");
        return;
    }
    let gutter_w = y_axis_gutter_width(usize::from(inner.width), 24);
    let plot_w = usize::from(inner.width).saturating_sub(gutter_w);
    let show_legend = inner.height >= 5;
    let reserve_rows: u16 = if show_legend { 3 } else { 2 };
    let chart_h = usize::from(inner.height.saturating_sub(reserve_rows)).max(1);

    let bar_inputs: Vec<(f64, ratatui::style::Color)> = (0..24)
        .map(|h| {
            let val = if use_tokens {
                bento.today_hourly_tokens[h] as f64
            } else {
                bento.today_hourly_cost[h]
            };
            let color = match bento.today_hourly_dominant[h].as_deref() {
                Some(prov) => theme::provider_color(prov),
                None => theme::cyan(),
            };
            (val, color)
        })
        .collect();
    render_chart_lines(
        frame,
        inner,
        render_vertical_bars_with_y_axis(
            &bar_inputs,
            usize::from(inner.width),
            chart_h,
            gutter_w,
            !use_tokens,
            pinned_bucket.filter(|&h| h < 24),
            hovered_bucket,
        ),
    );

    let axis = format!(
        "{}{}",
        " ".repeat(gutter_w),
        super::bento::axis_labels_pub(plot_w, &["00h", "06h", "12h", "18h", "23h"])
    );
    frame.render_widget(
        Paragraph::new(axis).style(theme::text_dim()),
        Rect::new(
            inner.x,
            inner.y + u16::try_from(chart_h).unwrap_or(0),
            inner.width,
            1,
        ),
    );
    if show_legend {
        render_chart_legend_row(
            frame,
            Rect::new(
                inner.x,
                inner.y + u16::try_from(chart_h + 1).unwrap_or(0),
                inner.width,
                1,
            ),
            gutter_w,
            bento.today_hourly_dominant.iter().map(Option::as_deref),
        );
    }
    let summary = if let Some(h) = hovered_bucket.or(pinned_bucket).filter(|&h| h < 24) {
        let val = if use_tokens {
            format_tokens_short(bento.today_hourly_tokens[h])
        } else {
            format!(
                "{} · {}",
                format_cost(bento.today_hourly_cost[h]),
                format_tokens_short(bento.today_hourly_tokens[h])
            )
        };
        let prov = bento.today_hourly_dominant[h].as_deref().unwrap_or("—");
        format!("{h:02}:00–{h:02}:59 · {prov} · {val}")
    } else {
        let peak_h = (0..24)
            .max_by(|&a, &b| bar_inputs[a].0.total_cmp(&bar_inputs[b].0))
            .unwrap_or(0);
        let val = if use_tokens {
            format_tokens_short(bento.today_hourly_tokens[peak_h])
        } else {
            format_cost(bento.today_hourly_cost[peak_h])
        };
        format!("Today hourly · Peak {peak_h:02}:00 ({val})")
    };
    render_chart_footer(frame, inner, summary);
}

fn render_daily_14d_body(
    frame: &mut Frame,
    inner: Rect,
    bento: &BentoData,
    no_cost: bool,
    selected_date: Option<NaiveDate>,
    hovered_bucket: Option<usize>,
) {
    if inner.width < 20 || inner.height < 4 {
        render_message(frame, inner, "Terminal too small for 14d chart");
        return;
    }
    let trend = &bento.daily_trend;
    if trend.is_empty() || trend.iter().all(|d| d.tokens == 0) {
        render_message(frame, inner, "No activity in last 14 days");
        return;
    }
    let use_tokens = no_cost || !trend.iter().any(|d| d.cost > 0.0);
    let gutter_w = y_axis_gutter_width(usize::from(inner.width), 14);
    let plot_w = usize::from(inner.width).saturating_sub(gutter_w);
    let show_legend = inner.height >= 5;
    let reserve_rows: u16 = if show_legend { 3 } else { 2 };
    let chart_h = usize::from(inner.height.saturating_sub(reserve_rows)).max(1);

    let selected_idx = selected_date.and_then(|date| trend.iter().position(|d| d.date == date));
    let bar_inputs: Vec<(f64, ratatui::style::Color)> = trend
        .iter()
        .map(|d| {
            let val = if use_tokens { d.tokens as f64 } else { d.cost };
            let color = match d.dominant_provider.as_deref() {
                Some(prov) => theme::provider_color(prov),
                None => theme::accent(),
            };
            (val, color)
        })
        .collect();
    render_chart_lines(
        frame,
        inner,
        render_vertical_bars_with_y_axis(
            &bar_inputs,
            usize::from(inner.width),
            chart_h,
            gutter_w,
            !use_tokens,
            selected_idx,
            hovered_bucket,
        ),
    );

    let first_lbl = trend
        .first()
        .map_or_else(String::new, |d| d.date.format("%b %d").to_string());
    let mid_lbl = trend
        .get(trend.len() / 2)
        .map_or_else(String::new, |d| d.date.format("%b %d").to_string());
    let last_lbl = trend
        .last()
        .map_or_else(String::new, |d| d.date.format("%b %d").to_string());
    let axis = format!(
        "{}{}",
        " ".repeat(gutter_w),
        super::bento::axis_labels_pub(plot_w, &[&first_lbl, &mid_lbl, &last_lbl])
    );
    frame.render_widget(
        Paragraph::new(axis).style(theme::text_dim()),
        Rect::new(
            inner.x,
            inner.y + u16::try_from(chart_h).unwrap_or(0),
            inner.width,
            1,
        ),
    );
    if show_legend {
        render_chart_legend_row(
            frame,
            Rect::new(
                inner.x,
                inner.y + u16::try_from(chart_h + 1).unwrap_or(0),
                inner.width,
                1,
            ),
            gutter_w,
            trend.iter().map(|d| d.dominant_provider.as_deref()),
        );
    }

    let summary = if let Some(d) = hovered_bucket.and_then(|idx| trend.get(idx)) {
        let val = if use_tokens {
            format_tokens_short(d.tokens)
        } else {
            format!(
                "{} · {}",
                format_cost(d.cost),
                format_tokens_short(d.tokens)
            )
        };
        format!(
            "{} · {} · click bar to scope dashboard",
            d.date.format("%Y-%m-%d"),
            val
        )
    } else {
        "Last 14 days · click any bar to scope dashboard".to_string()
    };
    render_chart_footer(frame, inner, summary);
}

fn spike_bar_slot_at(
    inner: Rect,
    series: Option<&SpikeSeries>,
    bento: &BentoData,
    mode: SpikeViewMode,
    col: u16,
    row: u16,
) -> Option<usize> {
    let (gutter_w, col_count, chart_h) = match mode {
        SpikeViewMode::Spikes5m => {
            let series = series?;
            if inner.width < 12 || inner.height < 4 {
                return None;
            }
            let gutter_w = y_axis_gutter_width(usize::from(inner.width), 12);
            let plot_w = usize::from(inner.width).saturating_sub(gutter_w);
            let visible_count = plot_w.min(series.buckets.len());
            let offset = series.buckets.len().saturating_sub(visible_count);
            if series.buckets[offset..]
                .iter()
                .all(|b| b.total_tokens() == 0)
            {
                return None;
            }
            let reserve = if inner.height >= 5 { 2 } else { 1 };
            let chart_h = usize::from(inner.height.saturating_sub(reserve)).max(1);
            (gutter_w, visible_count, chart_h)
        }
        SpikeViewMode::HourlyToday => {
            let has_data = bento.today_hourly_tokens.iter().any(|&t| t > 0)
                || bento.today_hourly_cost.iter().any(|&c| c > 0.0);
            if !has_data || inner.width < 24 || inner.height < 4 {
                return None;
            }
            let gutter_w = y_axis_gutter_width(usize::from(inner.width), 24);
            let reserve = if inner.height >= 5 { 3 } else { 2 };
            let chart_h = usize::from(inner.height.saturating_sub(reserve)).max(1);
            (gutter_w, 24, chart_h)
        }
        SpikeViewMode::Daily14d => {
            let has_data = bento.daily_trend.iter().any(|d| d.tokens > 0);
            if !has_data || inner.width < 20 || inner.height < 4 {
                return None;
            }
            let gutter_w = y_axis_gutter_width(usize::from(inner.width), 14);
            let reserve = if inner.height >= 5 { 3 } else { 2 };
            let chart_h = usize::from(inner.height.saturating_sub(reserve)).max(1);
            (gutter_w, bento.daily_trend.len(), chart_h)
        }
    };
    let gutter_u16 = u16::try_from(gutter_w).unwrap_or(u16::MAX);
    let plot_x = inner.x.saturating_add(gutter_u16);
    let plot_w = inner.width.saturating_sub(gutter_u16);
    let chart_h_u16 = u16::try_from(chart_h).unwrap_or(0);
    if plot_w == 0
        || chart_h_u16 == 0
        || !rect_contains(Rect::new(plot_x, inner.y, plot_w, chart_h_u16), col, row)
    {
        return None;
    }
    vertical_bar_slot_at(usize::from(plot_w), col_count, usize::from(col - plot_x))
}

/// Resolve a pointer click inside the fullscreen Velocity / Token Spikes view.
#[must_use]
pub(crate) fn hit_test(
    area: Rect,
    series: Option<&SpikeSeries>,
    bento: &BentoData,
    mode: SpikeViewMode,
    col: u16,
    row: u16,
) -> Option<SpikeClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    let controls = build_fullscreen_controls(FullscreenView::SpikeChart, area.width, 74);
    if area.width >= 24 && row == area.y {
        if let Some(ctrl) = controls.hit_at(block_top_title_area(area), Alignment::Right, col, row)
        {
            return Some(SpikeClick::Control(ctrl));
        }
        if let Some(tab) = build_mode_tabs(mode, area.width).hit_at(
            block_top_title_area(area),
            Alignment::Left,
            col,
            row,
        ) {
            return Some(SpikeClick::SetMode(tab));
        }
    }
    let inner = Block::default().borders(Borders::ALL).inner(area);
    let slot = spike_bar_slot_at(inner, series, bento, mode, col, row)?;
    match mode {
        SpikeViewMode::Spikes5m | SpikeViewMode::HourlyToday => Some(SpikeClick::PinBucket(slot)),
        SpikeViewMode::Daily14d => bento
            .daily_trend
            .get(slot)
            .map(|p| SpikeClick::SelectDate(p.date)),
    }
}

/// Resolve pointer hover inside the fullscreen Velocity / Token Spikes view.
#[must_use]
pub(crate) fn hover_at(
    area: Rect,
    series: Option<&SpikeSeries>,
    bento: &BentoData,
    mode: SpikeViewMode,
    col: u16,
    row: u16,
) -> Option<SpikeHover> {
    if !rect_contains(area, col, row) {
        return None;
    }
    let controls = build_fullscreen_controls(FullscreenView::SpikeChart, area.width, 74);
    if area.width >= 24 && row == area.y {
        if let Some(ctrl) = controls.hit_at(block_top_title_area(area), Alignment::Right, col, row)
        {
            return Some(SpikeHover::Control(ctrl));
        }
        if let Some(tab) = build_mode_tabs(mode, area.width).hit_at(
            block_top_title_area(area),
            Alignment::Left,
            col,
            row,
        ) {
            return Some(SpikeHover::Mode(tab));
        }
    }
    let inner = Block::default().borders(Borders::ALL).inner(area);
    spike_bar_slot_at(inner, series, bento, mode, col, row).map(SpikeHover::Bucket)
}

fn render_message(frame: &mut Frame, area: Rect, message: &str) {
    frame.render_widget(Paragraph::new(message).style(theme::text_dim()), area);
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use chrono::{TimeZone, Utc};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    fn record(
        minute: u32,
        model: &str,
        input: u64,
        output: u64,
        cache: u64,
        thinking: u64,
    ) -> Record {
        Record {
            timestamp: Utc.with_ymd_and_hms(2026, 7, 25, 10, minute, 0).unwrap(),
            provider: Cow::Borrowed("test"),
            model: Some(model.to_string()),
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: thinking,
            cost_usd: None,
            message_id: None,
            request_id: None,
            session_id: None,
        }
    }

    #[test]
    fn buckets_records_and_counts_all_token_classes() {
        let start = Utc.with_ymd_and_hms(2026, 7, 25, 10, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 7, 25, 11, 0, 0).unwrap();
        let records = vec![
            record(0, "claude-opus-5", 100, 20, 30, 5),
            record(14, "claude-opus-5", 10, 2, 3, 1),
            record(15, "gpt-5", 200, 40, 0, 10),
            record(59, "gemini-2.5-flash", 50, 5, 0, 0),
        ];

        let series = build_spike_data(&records, start, end, 15 * 60);

        assert_eq!(series.buckets.len(), 4);
        assert_eq!(series.buckets[0].input_tokens, 143);
        assert_eq!(series.buckets[0].output_tokens, 28);
        assert_eq!(series.buckets[0].dominant_provider, "Anthropic");
        assert_eq!(series.buckets[1].total_tokens(), 250);
        assert_eq!(series.buckets[3].dominant_provider, "Google");
    }

    #[test]
    fn excludes_records_outside_the_requested_range() {
        let start = Utc.with_ymd_and_hms(2026, 7, 25, 10, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 7, 25, 10, 15, 0).unwrap();
        let records = vec![
            record(0, "gpt-5", 10, 0, 0, 0),
            record(15, "gpt-5", 100, 0, 0, 0),
        ];

        let series = build_spike_data(&records, start, end, 15 * 60);

        assert_eq!(series.buckets.len(), 1);
        assert_eq!(series.buckets[0].total_tokens(), 10);
    }

    #[test]
    fn empty_and_small_render_areas_are_safe() {
        for (width, height) in [(8, 3), (40, 12)] {
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    render(frame, area, None);
                })
                .unwrap();
        }
    }

    #[test]
    fn populated_spikes_adapt_to_available_width() {
        let start = Utc.with_ymd_and_hms(2026, 7, 25, 10, 0, 0).unwrap();
        let series = SpikeSeries {
            start,
            bucket_seconds: 300,
            buckets: (0..100)
                .map(|index| SpikeBucket {
                    input_tokens: index * 10,
                    output_tokens: index * 5,
                    dominant_provider: "OpenAI".to_string(),
                })
                .collect(),
        };

        for width in [20, 120] {
            let backend = TestBackend::new(width, 12);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    render(frame, area, Some(&series));
                })
                .unwrap();
        }
    }

    #[test]
    fn interactive_mode_tabs_controls_and_14d_bar_click_align() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut bento = BentoData::default();
        let day0 = NaiveDate::from_ymd_opt(2026, 7, 1).unwrap();
        bento.daily_trend = (0..14)
            .map(|i| super::super::bento::DailyTrendPoint {
                date: day0 + chrono::Duration::days(i),
                cost: f64::from(i as u16 + 1),
                tokens: 1_000 * (i as u64 + 1),
                requests: 2,
                dominant_provider: Some("Anthropic".to_string()),
            })
            .collect();
        let area = Rect::new(0, 0, 100, 16);
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal
            .draw(|frame| {
                render_interactive(
                    frame,
                    area,
                    None,
                    &bento,
                    SpikeViewMode::Daily14d,
                    TimezoneMode::Utc,
                    false,
                    Some(day0),
                    None,
                    Some(SpikeHover::Bucket(0)),
                );
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let top_row: String = (0..100).map(|x| buf[(x, 0)].symbol()).collect();
        let col_of = |s: &str, needle: &str| {
            let idx = s.find(needle).unwrap();
            u16::try_from(s[..idx].chars().count()).unwrap()
        };
        let today_x = col_of(&top_row, "1h Today") + 2;
        let esc_x = col_of(&top_row, "[← Esc]") + 2;
        assert_eq!(
            hit_test(area, None, &bento, SpikeViewMode::Daily14d, today_x, 0),
            Some(SpikeClick::SetMode(SpikeViewMode::HourlyToday))
        );
        assert_eq!(
            hit_test(area, None, &bento, SpikeViewMode::Daily14d, esc_x, 0),
            Some(SpikeClick::Control(super::FullscreenControl::Close))
        );
        assert!(matches!(
            hit_test(area, None, &bento, SpikeViewMode::Daily14d, 20, 4),
            Some(SpikeClick::SelectDate(_))
        ));
    }

    #[test]
    fn empty_state_suppresses_ghost_clicks_and_width_68_avoids_top_border_overlap() {
        let empty = BentoData::default();
        let area = Rect::new(0, 0, 68, 16);
        assert_eq!(
            hit_test(area, None, &empty, SpikeViewMode::Daily14d, 10, 4),
            None
        );
        assert_eq!(
            hover_at(area, None, &empty, SpikeViewMode::Daily14d, 10, 4),
            None
        );
        assert_eq!(
            hover_at(area, None, &empty, SpikeViewMode::HourlyToday, 10, 4),
            None
        );

        let mut term = Terminal::new(TestBackend::new(68, 16)).unwrap();
        term.draw(|f| {
            render_interactive(
                f,
                area,
                None,
                &empty,
                SpikeViewMode::Daily14d,
                TimezoneMode::Utc,
                false,
                None,
                None,
                None,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        let top_row: String = (0..68).map(|x| buf[(x, 0)].symbol()).collect();
        // Both tabs and controls render cleanly without colliding.
        assert!(top_row.contains("5m Spikes"), "{top_row}");
        assert!(top_row.contains("[← Esc]"), "{top_row}");
    }

    #[test]
    fn wave4_y_axis_labels_legend_and_gutter_hit_exclusion_work_across_modes() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        theme::set_theme(crate::config::TuiTheme::Dark);

        let start = Utc.with_ymd_and_hms(2026, 7, 25, 10, 0, 0).unwrap();
        let day0 = NaiveDate::from_ymd_opt(2026, 7, 25).unwrap();
        let series = SpikeSeries {
            start,
            bucket_seconds: 300,
            buckets: vec![
                SpikeBucket {
                    input_tokens: 1_000,
                    output_tokens: 500,
                    dominant_provider: "Anthropic".to_string(),
                },
                SpikeBucket {
                    input_tokens: 2_000,
                    output_tokens: 1_000,
                    dominant_provider: "OpenAI".to_string(),
                },
            ],
        };
        let mut bento = BentoData::default();
        bento.today_hourly_tokens[10] = 45_000;
        bento.today_hourly_cost[10] = 12.40;
        bento.today_hourly_dominant[10] = Some("Anthropic".to_string());
        bento.daily_trend = (0..14)
            .map(|i| super::super::bento::DailyTrendPoint {
                date: day0 + chrono::Duration::days(i),
                cost: f64::from(i as u16 + 1),
                tokens: 1_000 * (i as u64 + 1),
                requests: 2,
                dominant_provider: Some(
                    if i % 2 == 0 { "Anthropic" } else { "OpenAI" }.to_string(),
                ),
            })
            .collect();

        let area = Rect::new(0, 0, 80, 14);
        for mode in [
            SpikeViewMode::Spikes5m,
            SpikeViewMode::HourlyToday,
            SpikeViewMode::Daily14d,
        ] {
            let mut term = Terminal::new(TestBackend::new(80, 14)).unwrap();
            term.draw(|f| {
                render_interactive(
                    f,
                    area,
                    Some(&series),
                    &bento,
                    mode,
                    TimezoneMode::Utc,
                    false,
                    None,
                    None,
                    None,
                );
            })
            .unwrap();
            let buf = term.backend().buffer();
            let text: String = buf
                .content()
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect();
            assert!(text.contains("│"), "missing Y-axis rule in {mode:?}");
            assert!(
                text.contains("■ Anthropic"),
                "missing provider legend in {mode:?}: {text}"
            );
            // Gutter columns (x in 1..=7) and legend/footer rows ignore bar clicks/hovers.
            assert_eq!(hit_test(area, Some(&series), &bento, mode, 3, 4), None);
            assert_eq!(hover_at(area, Some(&series), &bento, mode, 3, 4), None);
            assert_eq!(hit_test(area, Some(&series), &bento, mode, 20, 11), None);
            assert!(hit_test(area, Some(&series), &bento, mode, 20, 4).is_some());
        }
    }
}
