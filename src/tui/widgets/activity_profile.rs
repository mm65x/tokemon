use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, NaiveDate};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use super::{build_fullscreen_controls, intensity_level, provider_name, FullscreenControl};
use crate::config::TimezoneMode;
use crate::render::{format_cost, format_tokens_short};
use crate::timestamp;
use crate::tui::app::FullscreenView;
use crate::tui::hit::{block_top_title_area, rect_contains};
use crate::tui::theme;
use crate::types::Record;

pub(crate) const WEEKDAY_LABELS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MATRIX_LABEL_WIDTH: u16 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ActivityProfileClick {
    Control(FullscreenControl),
    ToggleProvider(String),
    OpenSessions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProfileHover {
    Control(FullscreenControl),
    MatrixCell(usize, usize),
    ProviderRow(usize),
    SessionShape,
}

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

#[derive(Debug, Clone, Default)]
struct ProviderAccum {
    tokens: u64,
    cost: f64,
    requests: u64,
}

#[derive(Debug, Clone, Default)]
struct SessionAccum {
    requests: u64,
    cost: f64,
    tokens: u64,
}

/// Pre-aggregated historical activity profile state for fast incremental merging
/// with in-memory recent records.
#[derive(Debug, Clone, Default)]
pub struct ActivityProfileBase {
    matrix: [[u64; 24]; 7],
    total_tokens: u64,
    total_cost: f64,
    total_requests: u64,
    provider_map: BTreeMap<String, ProviderAccum>,
    session_map: HashMap<String, SessionAccum>,
}

impl ActivityProfileBase {
    /// Aggregate `records` in `tz`, keeping only records whose local date is `>= min_date`
    /// when `min_date` is `Some`.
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
            let date = timestamp::date_for(record.timestamp, tz);
            if min_date.is_some_and(|min| date < min) {
                continue;
            }
            let tokens = record.total_tokens();
            let cost = record.cost_usd.unwrap_or(0.0);
            let weekday_idx = date.weekday().num_days_from_monday() as usize;
            let (hour, _) = timestamp::hour_minute_in(record.timestamp, tz);
            let hour_idx = (hour as usize).min(23);

            self.matrix[weekday_idx][hour_idx] =
                self.matrix[weekday_idx][hour_idx].saturating_add(tokens);
            self.total_tokens = self.total_tokens.saturating_add(tokens);
            self.total_cost += cost;
            self.total_requests = self.total_requests.saturating_add(1);

            let provider = provider_name(record);
            let p_acc = self.provider_map.entry(provider).or_default();
            p_acc.tokens = p_acc.tokens.saturating_add(tokens);
            p_acc.cost += cost;
            p_acc.requests = p_acc.requests.saturating_add(1);

            if let Some(sid) = record
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let s_acc = self.session_map.entry(sid.to_string()).or_default();
                s_acc.requests = s_acc.requests.saturating_add(1);
                s_acc.cost += cost;
                s_acc.tokens = s_acc.tokens.saturating_add(tokens);
            }
        }
    }

    /// Merge `recent` records onto this historical base and compute the final profile.
    #[must_use]
    pub fn merge_records_in(
        &self,
        recent: &[Record],
        tz: TimezoneMode,
        min_date: Option<NaiveDate>,
    ) -> ActivityProfileData {
        let mut combined = self.clone();
        combined.fold_records_in(recent, tz, min_date);
        combined.finalize()
    }

    #[must_use]
    fn finalize(self) -> ActivityProfileData {
        let peak_hour = compute_peak_hour(&self.matrix);
        let (weekday_share_pct, weekend_share_pct) = compute_weekday_weekend_share(&self.matrix);
        let providers =
            compute_provider_shares(self.provider_map, self.total_cost, self.total_tokens);
        let session_shape = compute_session_shape(&self.session_map);

        ActivityProfileData {
            matrix: self.matrix,
            peak_hour,
            weekday_share_pct,
            weekend_share_pct,
            total_tokens: self.total_tokens,
            total_cost: self.total_cost,
            total_requests: self.total_requests,
            providers,
            session_shape,
        }
    }
}

impl ActivityProfileData {
    /// Build a 24×7 activity profile, provider breakdown, and session KPIs from `records` in `tz`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn from_records_in(records: &[Record], tz: TimezoneMode) -> Self {
        ActivityProfileBase::from_records_in(records, tz, None).finalize()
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

fn compute_session_shape(session_map: &HashMap<String, SessionAccum>) -> SessionShape {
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
    if sorted.is_empty() || !p.is_finite() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let clamped = p.clamp(0.0, 100.0);
    #[allow(clippy::cast_precision_loss)]
    let rank = (clamped / 100.0) * (sorted.len() - 1) as f64;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let lo = (rank.floor() as usize).min(sorted.len() - 1);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let hi = (rank.ceil() as usize).min(sorted.len() - 1);
    #[allow(clippy::cast_precision_loss)]
    let frac = rank - lo as f64;
    sorted[lo] + frac * (sorted[hi] - sorted[lo])
}

#[derive(Debug, Clone, Copy)]
struct ProfileLayout {
    top_area: Rect,
    provider_area: Rect,
    session_area: Rect,
}

fn compute_profile_layout(area: Rect) -> Option<ProfileLayout> {
    if area.width < 30 || area.height < 16 {
        return None;
    }
    let horizontal_bottom = area.width >= 76;
    let top_height = if horizontal_bottom {
        if area.height >= 17 {
            11
        } else {
            10
        }
    } else if area.height >= 20 {
        11
    } else {
        10
    };

    let [top_area, bottom_area] =
        Layout::vertical([Constraint::Length(top_height), Constraint::Min(6)]).areas(area);

    let (provider_area, session_area) = if horizontal_bottom {
        let [left, right] = if area.width < 88 {
            Layout::horizontal([Constraint::Min(40), Constraint::Length(36)]).areas(bottom_area)
        } else {
            Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
                .areas(bottom_area)
        };
        (left, right)
    } else if bottom_area.height >= 9 {
        let [upper, lower] =
            Layout::vertical([Constraint::Min(3), Constraint::Length(6)]).areas(bottom_area);
        (upper, lower)
    } else {
        let [upper, lower] =
            Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)])
                .areas(bottom_area);
        (upper, lower)
    };

    Some(ProfileLayout {
        top_area,
        provider_area,
        session_area,
    })
}

/// Render the 24×7 Activity Profile & Usage Distribution view.
#[cfg_attr(not(test), allow(dead_code))]
pub fn render(frame: &mut Frame, area: Rect, data: Option<&ActivityProfileData>, no_cost: bool) {
    render_interactive(frame, area, data, no_cost, None, 0, None);
}

/// Inner rectangle for the scrollable Provider Share list when visible.
#[must_use]
pub(crate) fn provider_list_inner(area: Rect) -> Option<Rect> {
    let layout = compute_profile_layout(area)?;
    let inner = Block::default()
        .borders(Borders::ALL)
        .inner(layout.provider_area);
    (inner.height > 0 && inner.width >= 16).then_some(inner)
}

/// Render the 24×7 Activity Profile view with interactive API filter, scroll & hover highlights.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_interactive(
    frame: &mut Frame,
    area: Rect,
    data: Option<&ActivityProfileData>,
    no_cost: bool,
    active_api_filter: Option<&str>,
    provider_scroll: usize,
    hovered: Option<ProfileHover>,
) {
    let hovered_ctrl = match hovered {
        Some(ProfileHover::Control(c)) => Some(c),
        _ => None,
    };
    let Some(layout) = compute_profile_layout(area) else {
        render_placeholder(
            frame,
            area,
            "Terminal too small for activity profile",
            hovered_ctrl,
        );
        return;
    };

    let Some(profile) = data else {
        render_placeholder(
            frame,
            area,
            "No usage data available for activity profile",
            hovered_ctrl,
        );
        return;
    };
    if profile.total_requests == 0 {
        render_placeholder(
            frame,
            area,
            "No usage data available for activity profile",
            hovered_ctrl,
        );
        return;
    }

    let hovered_cell = match hovered {
        Some(ProfileHover::MatrixCell(d, h)) => Some((d, h)),
        _ => None,
    };
    let hovered_provider = match hovered {
        Some(ProfileHover::ProviderRow(idx)) => Some(idx),
        _ => None,
    };
    let session_hovered = matches!(hovered, Some(ProfileHover::SessionShape));

    render_matrix_section(frame, layout.top_area, profile, hovered_ctrl, hovered_cell);
    render_provider_share_interactive(
        frame,
        layout.provider_area,
        profile,
        no_cost,
        active_api_filter,
        provider_scroll,
        hovered_provider,
    );
    render_session_shape(
        frame,
        layout.session_area,
        &profile.session_shape,
        no_cost,
        session_hovered,
    );
}

/// Resolve a pointer click inside the fullscreen 24×7 Activity Profile view.
#[must_use]
pub(crate) fn hit_test(
    area: Rect,
    data: Option<&ActivityProfileData>,
    provider_scroll: usize,
    col: u16,
    row: u16,
) -> Option<ActivityProfileClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    let controls = build_fullscreen_controls(FullscreenView::ActivityProfile, area.width, 76);
    if area.width >= 24 && row == area.y {
        if let Some(ctrl) = controls.hit_at(block_top_title_area(area), Alignment::Right, col, row)
        {
            return Some(ActivityProfileClick::Control(ctrl));
        }
    }
    let layout = compute_profile_layout(area)?;
    let profile = data.filter(|p| p.total_requests > 0)?;
    let prov_inner = Block::default()
        .borders(Borders::ALL)
        .inner(layout.provider_area);
    if prov_inner.height > 0 && prov_inner.width >= 16 && rect_contains(prov_inner, col, row) {
        let max_scroll = profile
            .providers
            .len()
            .saturating_sub(usize::from(prov_inner.height));
        let scroll = provider_scroll.min(max_scroll);
        let idx = scroll.saturating_add(usize::from(row - prov_inner.y));
        if let Some(p) = profile.providers.get(idx) {
            return Some(ActivityProfileClick::ToggleProvider(p.name.clone()));
        }
    }
    if rect_contains(layout.session_area, col, row) {
        return Some(ActivityProfileClick::OpenSessions);
    }
    None
}

/// Resolve pointer hover inside the fullscreen 24×7 Activity Profile view.
#[must_use]
pub(crate) fn hover_at(
    area: Rect,
    data: Option<&ActivityProfileData>,
    provider_scroll: usize,
    col: u16,
    row: u16,
) -> Option<ProfileHover> {
    if !rect_contains(area, col, row) {
        return None;
    }
    let controls = build_fullscreen_controls(FullscreenView::ActivityProfile, area.width, 76);
    if area.width >= 24 && row == area.y {
        if let Some(ctrl) = controls.hit_at(block_top_title_area(area), Alignment::Right, col, row)
        {
            return Some(ProfileHover::Control(ctrl));
        }
    }
    let layout = compute_profile_layout(area)?;
    let profile = data.filter(|p| p.total_requests > 0)?;

    let matrix_inner = Block::default()
        .borders(Borders::ALL)
        .inner(layout.top_area);
    if matrix_inner.width >= 28 && matrix_inner.height >= 8 && rect_contains(matrix_inner, col, row)
    {
        let cell_width: u16 = if matrix_inner.width >= MATRIX_LABEL_WIDTH + 48 {
            2
        } else {
            1
        };
        let grid_top = matrix_inner.y.saturating_add(1);
        let grid_left = matrix_inner.x.saturating_add(MATRIX_LABEL_WIDTH);
        if row >= grid_top && row < grid_top.saturating_add(7) && col >= grid_left {
            let hour = usize::from((col - grid_left) / cell_width);
            if hour < 24 {
                return Some(ProfileHover::MatrixCell(usize::from(row - grid_top), hour));
            }
        }
    }

    let prov_inner = Block::default()
        .borders(Borders::ALL)
        .inner(layout.provider_area);
    if prov_inner.height > 0 && prov_inner.width >= 16 && rect_contains(prov_inner, col, row) {
        let max_scroll = profile
            .providers
            .len()
            .saturating_sub(usize::from(prov_inner.height));
        let scroll = provider_scroll.min(max_scroll);
        let idx = scroll.saturating_add(usize::from(row - prov_inner.y));
        if idx < profile.providers.len() {
            return Some(ProfileHover::ProviderRow(idx));
        }
    }
    if rect_contains(layout.session_area, col, row) {
        return Some(ProfileHover::SessionShape);
    }
    None
}

fn render_placeholder(
    frame: &mut Frame,
    area: Rect,
    message: &str,
    hovered_ctrl: Option<FullscreenControl>,
) {
    let controls = build_fullscreen_controls(FullscreenView::ActivityProfile, area.width, 76);
    let mut outer = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(theme::border())
        .title(Span::styled(" 24×7 Profile ", theme::header()))
        .style(theme::text());
    if area.width >= 24 {
        outer = outer.title_top(controls.into_line(hovered_ctrl.as_ref(), Alignment::Right));
    }
    let inner = outer.inner(area);
    frame.render_widget(outer, area);
    frame.render_widget(Paragraph::new(message).style(theme::text_dim()), inner);
}

fn render_matrix_section(
    frame: &mut Frame,
    area: Rect,
    profile: &ActivityProfileData,
    hovered_ctrl: Option<FullscreenControl>,
    hovered_cell: Option<(usize, usize)>,
) {
    let controls = build_fullscreen_controls(FullscreenView::ActivityProfile, area.width, 76);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(theme::border())
        .title(Span::styled(
            " 24×7 Activity Matrix (Mon–Sun × 00–23) ",
            theme::header(),
        ))
        .style(theme::text());
    if area.width >= 24 {
        block = block.title_top(controls.into_line(hovered_ctrl.as_ref(), Alignment::Right));
    }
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
                Style::default().fg(theme::accent_dim()).bg(theme::bg())
            } else {
                theme::text_dim()
            },
        ));
        for (hour_idx, &cell) in profile.matrix[day_idx].iter().enumerate() {
            let level = intensity_level(cell, max_cell);
            let (glyph, color) = level_glyph_and_color(level, cell_width);
            let is_hovered = hovered_cell == Some((day_idx, hour_idx));
            let style = if is_hovered {
                Style::default()
                    .fg(theme::fg_bright())
                    .bg(theme::surface_hover())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(color).bg(theme::bg())
            };
            spans.push(Span::styled(glyph, style));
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
        render_matrix_footer(
            frame,
            Rect::new(inner.x, inner.y + 8, inner.width, 1),
            profile,
            hovered_cell,
        );
    }
}

fn render_matrix_footer(
    frame: &mut Frame,
    area: Rect,
    profile: &ActivityProfileData,
    hovered_cell: Option<(usize, usize)>,
) {
    let peak_str = profile.peak_hour.map_or_else(
        || "—".to_string(),
        |hour| format!("{hour:02}:00–{hour:02}:59"),
    );
    let mut summary_spans = vec![
        Span::styled("Peak ", theme::text_dim()),
        Span::styled(peak_str, theme::text_bold()),
        Span::styled("  ·  Weekday ", theme::text_dim()),
        Span::styled(format!("{:.1}%", profile.weekday_share_pct), theme::text()),
        Span::styled("  ·  Weekend ", theme::text_dim()),
        Span::styled(format!("{:.1}%", profile.weekend_share_pct), theme::text()),
        Span::styled("  ·  ", theme::text_dim()),
        Span::styled("·", Style::default().fg(level_color(0)).bg(theme::bg())),
        Span::styled("░", Style::default().fg(level_color(1)).bg(theme::bg())),
        Span::styled("▒", Style::default().fg(level_color(2)).bg(theme::bg())),
        Span::styled("▓", Style::default().fg(level_color(3)).bg(theme::bg())),
        Span::styled("█", Style::default().fg(level_color(4)).bg(theme::bg())),
    ];
    if let Some((day_idx, hour_idx)) = hovered_cell {
        if day_idx < 7 && hour_idx < 24 {
            let tok = profile.matrix[day_idx][hour_idx];
            summary_spans.push(Span::styled("  ·  ", theme::text_dim()));
            summary_spans.push(Span::styled(
                format!(
                    "{} {hour_idx:02}:00 {}",
                    WEEKDAY_LABELS[day_idx],
                    format_tokens_short(tok)
                ),
                theme::text_bold(),
            ));
        }
    }
    frame.render_widget(Line::from(summary_spans), area);
}

#[cfg(test)]
fn render_provider_share(
    frame: &mut Frame,
    area: Rect,
    profile: &ActivityProfileData,
    no_cost: bool,
) {
    render_provider_share_interactive(frame, area, profile, no_cost, None, 0, None);
}

#[allow(clippy::too_many_lines)]
fn render_provider_share_interactive(
    frame: &mut Frame,
    area: Rect,
    profile: &ActivityProfileData,
    no_cost: bool,
    active_api_filter: Option<&str>,
    provider_scroll: usize,
    hovered_provider: Option<usize>,
) {
    let title = if !no_cost && profile.total_cost > 0.0 {
        " API Share (by cost) "
    } else {
        " API Share (by tokens) "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(theme::border())
        .title(Span::styled(title, theme::header()))
        .style(theme::card());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width < 16 {
        return;
    }

    if profile.providers.is_empty() {
        frame.render_widget(
            Paragraph::new("No API data").style(theme::card_secondary()),
            inner,
        );
        return;
    }

    let max_rows = inner.height as usize;
    let scroll = provider_scroll.min(profile.providers.len().saturating_sub(max_rows));
    let inner_w = usize::from(inner.width);
    let name_width = if inner.width < 28 { 8_usize } else { 11_usize };

    let formatted: Vec<_> = profile
        .providers
        .iter()
        .enumerate()
        .skip(scroll)
        .take(max_rows)
        .map(|(idx, p)| {
            let name = truncate_label(&p.name, name_width);
            let pct_str = format!("{:5.1}%", p.share_pct);
            let cost_str = format_cost(p.cost);
            let tok_str = format_tokens_short(p.tokens);
            let req_str = format!("{} req", p.requests);
            (idx, p, name, pct_str, cost_str, tok_str, req_str)
        })
        .collect();

    let max_pct_w = formatted
        .iter()
        .map(|(_, _, _, pct, _, _, _)| pct.len())
        .max()
        .unwrap_or(6);
    let max_cost_w = formatted
        .iter()
        .map(|(_, _, _, _, cost, _, _)| crate::render::helpers::display_width(cost))
        .max()
        .unwrap_or(0);
    let max_tok_w = formatted
        .iter()
        .map(|(_, _, _, _, _, tok, _)| tok.len())
        .max()
        .unwrap_or(0);
    let max_req_w = formatted
        .iter()
        .map(|(_, _, _, _, _, _, req)| req.len())
        .max()
        .unwrap_or(0);

    let show_cost = !no_cost && inner_w >= name_width + 2 + max_pct_w + 2 + max_cost_w;
    let cost_cols = if show_cost { 2 + max_cost_w } else { 0 };
    let show_tokens = (no_cost || inner.width >= 42)
        && inner_w >= name_width + 2 + max_pct_w + cost_cols + 2 + max_tok_w;
    let tok_cols = if show_tokens { 2 + max_tok_w } else { 0 };
    let show_reqs = inner.width >= 54
        && inner_w >= name_width + 2 + max_pct_w + cost_cols + tok_cols + 2 + max_req_w;
    let req_cols = if show_reqs { 2 + max_req_w } else { 0 };

    let suffix_len = 2 + max_pct_w + cost_cols + tok_cols + req_cols;
    // Account for the single space between name and bar when a bar is rendered.
    let bar_budget = inner_w.saturating_sub(name_width + 1 + suffix_len);
    let bar_width = if bar_budget >= 4 {
        bar_budget.min(24)
    } else {
        0
    };

    for (vis_row, (prov_idx, provider, name, pct_str, cost_str, tok_str, req_str)) in
        formatted.into_iter().enumerate()
    {
        let is_filtered = active_api_filter.is_some_and(|f| f.eq_ignore_ascii_case(&provider.name));
        let is_dimmed = active_api_filter.is_some() && !is_filtered;
        let is_hovered = hovered_provider == Some(prov_idx);
        let row_bg = if is_hovered {
            theme::surface_hover()
        } else {
            theme::surface()
        };
        let color = if is_dimmed {
            theme::dim()
        } else {
            theme::provider_color(&provider.name)
        };
        let name_fg = if is_filtered { theme::yellow() } else { color };
        let mut spans = vec![Span::styled(
            format!("{name:<name_width$}"),
            Style::default()
                .fg(name_fg)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD),
        )];

        if bar_width > 0 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let filled = ((provider.share_pct.clamp(0.0, 100.0) / 100.0) * bar_width as f64).round()
                as usize;
            let filled = filled.min(bar_width);
            let empty = bar_width.saturating_sub(filled);
            spans.push(Span::styled(" ", Style::default().bg(row_bg)));
            spans.push(Span::styled(
                "█".repeat(filled),
                Style::default().fg(color).bg(row_bg),
            ));
            spans.push(Span::styled(
                "░".repeat(empty),
                Style::default().fg(theme::empty_cell_color()).bg(row_bg),
            ));
        }

        spans.push(Span::styled(
            format!("  {pct_str:>max_pct_w$}"),
            theme::card_value().bg(row_bg),
        ));

        if show_cost {
            let cost_padded = crate::render::helpers::pad_left_width(&cost_str, max_cost_w);
            spans.push(Span::styled(
                format!("  {cost_padded}"),
                theme::card().bg(row_bg),
            ));
        }
        if show_tokens {
            spans.push(Span::styled(
                format!("  {tok_str:>max_tok_w$}"),
                theme::card_secondary().bg(row_bg),
            ));
        }
        if show_reqs {
            spans.push(Span::styled(
                format!("  {req_str:>max_req_w$}"),
                theme::card_secondary().bg(row_bg),
            ));
        }

        let used_w: usize = spans.iter().map(Span::width).sum();
        if inner_w > used_w {
            spans.push(Span::styled(
                " ".repeat(inner_w - used_w),
                Style::default().bg(row_bg),
            ));
        }

        frame.render_widget(
            Line::from(spans),
            Rect::new(
                inner.x,
                inner.y + u16::try_from(vis_row).unwrap_or(0),
                inner.width,
                1,
            ),
        );
    }
}

fn render_session_shape(
    frame: &mut Frame,
    area: Rect,
    shape: &SessionShape,
    no_cost: bool,
    hovered: bool,
) {
    let border_style = if hovered {
        Style::default().fg(theme::accent()).bg(theme::surface())
    } else {
        theme::border()
    };
    let title = if hovered && area.width >= 26 {
        " Session Shape · click ↗ "
    } else {
        " Session Shape "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(border_style)
        .title(Span::styled(title, theme::header()))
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

    let label_width = if inner.width < 38 { 12_usize } else { 13_usize };
    let value_budget = usize::from(inner.width).saturating_sub(label_width);
    let format_pair = |med: String, p90: String| -> String {
        let wide = format!("med {med} · p90 {p90}");
        if wide.chars().count() <= value_budget {
            wide
        } else {
            let tight = format!("med {med}·p90 {p90}");
            if tight.chars().count() <= value_budget {
                tight
            } else {
                format!("{med} / {p90}")
            }
        }
    };

    let mut rows = vec![
        ("Sessions", format!("{}", shape.session_count)),
        (
            "Reqs / sess",
            format_pair(
                format!("{:.1}", shape.median_requests),
                format!("{:.1}", shape.p90_requests),
            ),
        ),
    ];
    if !no_cost {
        rows.push((
            "Cost / sess",
            format_pair(format_cost(shape.median_cost), format_cost(shape.p90_cost)),
        ));
    }
    rows.push((
        "Avg tokens",
        format!("{} / sess", format_tokens_short(shape.avg_tokens)),
    ));

    for (idx, (label, value)) in rows.iter().take(inner.height as usize).enumerate() {
        let line = Line::from(vec![
            Span::styled(format!("{label:<label_width$}"), theme::card_label()),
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

pub(crate) fn build_hour_axis(cell_width: u16) -> String {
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

#[must_use]
pub(crate) fn level_color(level: u8) -> Color {
    if level == 0 {
        return theme::empty_cell_color();
    }
    let scale = match level {
        1 => 0.30,
        2 => 0.55,
        3 => 0.80,
        _ => 1.0,
    };
    let anchor = if theme::current_theme() == crate::config::TuiTheme::Light {
        theme::surface()
    } else {
        theme::bg()
    };
    let target = theme::cyan();
    match (anchor, target) {
        (Color::Rgb(ar, ag, ab), Color::Rgb(tr, tg, tb)) => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let blend = |a: u8, b: u8| -> u8 {
                (f64::from(a) + (f64::from(b) - f64::from(a)) * scale)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            Color::Rgb(blend(ar, tr), blend(ag, tg), blend(ab, tb))
        }
        _ => target,
    }
}

#[must_use]
pub(crate) fn level_glyph_and_color(level: u8, cell_width: u16) -> (&'static str, Color) {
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
            cache_creation_1h_tokens: 0,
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
    fn percentile_handles_empty_single_interpolated_and_non_finite_p() {
        assert!((percentile_f64(&[], 50.0) - 0.0).abs() < 1e-9);
        assert!((percentile_f64(&[42.0], 90.0) - 42.0).abs() < 1e-9);
        assert!((percentile_f64(&[1.0, 2.0, 3.0, 4.0], 50.0) - 2.5).abs() < 1e-9);
        assert!((percentile_f64(&[1.0, 2.0, 3.0], f64::NAN) - 0.0).abs() < 1e-9);
        assert!((percentile_f64(&[1.0, 2.0, 3.0], f64::INFINITY) - 0.0).abs() < 1e-9);
        assert!((percentile_f64(&[1.0, 2.0, 3.0], f64::NEG_INFINITY) - 0.0).abs() < 1e-9);
    }

    #[test]
    fn incremental_base_merge_matches_full_aggregation() {
        let historical = vec![
            rec(1, 8, "claude-opus-5", 100, 1.0, Some("split-sess")),
            rec(6, 14, "claude-opus-5", 400, 0.8, Some("split-sess")),
            rec(7, 9, "gpt-5", 200, 0.3, Some("old-sess")),
        ];
        let recent = vec![
            rec(8, 14, "claude-opus-5", 600, 1.2, Some("split-sess")),
            rec(11, 20, "gemini-2.5-flash", 300, 0.2, Some("new-sess")),
        ];
        let min_date = NaiveDate::from_ymd_opt(2026, 7, 5).unwrap();

        let base =
            ActivityProfileBase::from_records_in(&historical, TimezoneMode::Utc, Some(min_date));
        let merged = base.merge_records_in(&recent, TimezoneMode::Utc, Some(min_date));

        let filtered_all: Vec<Record> = historical
            .into_iter()
            .chain(recent)
            .filter(|r| timestamp::date_for(r.timestamp, TimezoneMode::Utc) >= min_date)
            .collect();
        let expected = ActivityProfileData::from_records_in(&filtered_all, TimezoneMode::Utc);
        assert_eq!(merged, expected);
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    fn buffer_lines(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let buf = terminal.backend().buffer();
        let area = *buf.area();
        (area.y..area.y + area.height)
            .map(|y| {
                (area.x..area.x + area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn renders_all_four_session_shape_rows_and_matrix_intact_on_80x24() {
        // Use a realistic 80x22 fullscreen content area (80x24 terminal minus header + status bar).
        let records = vec![
            rec(6, 14, "claude-opus-5", 10_000, 12.34, Some("s1")),
            rec(8, 10, "gpt-5", 5_000, 123.00, Some("s2")),
            rec(11, 18, "gemini-2.5-flash", 2_000, 1.00, Some("s3")),
        ];
        let profile = ActivityProfileData::from_records_in(&records, TimezoneMode::Utc);

        let backend = TestBackend::new(80, 22);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, area, Some(&profile), false);
            })
            .unwrap();

        let text = buffer_text(&terminal);
        // 24x7 matrix intact
        assert!(text.contains("24×7 Activity Matrix"));
        for day in WEEKDAY_LABELS {
            assert!(text.contains(day), "missing weekday {day}");
        }
        assert!(text.contains("Peak "));
        // API share subtitle
        assert!(text.contains("API Share (by cost)"));
        // All 4 Session Shape KPI rows intact without clipping
        assert!(text.contains("Session Shape"));
        assert!(text.contains("Sessions"));
        assert!(text.contains("Reqs / sess"));
        assert!(text.contains("Cost / sess"));
        assert!(text.contains("Avg tokens"));
        assert!(text.contains("$12.34"));
        assert!(text.contains("$100.87") || text.contains("p90"));
    }

    #[test]
    fn vertical_stack_renders_all_four_session_shape_rows() {
        let records = vec![
            rec(6, 14, "claude-opus-5", 10_000, 1.25, Some("s1")),
            rec(8, 10, "gpt-5", 5_000, 0.50, Some("s2")),
        ];
        let profile = ActivityProfileData::from_records_in(&records, TimezoneMode::Utc);

        let backend = TestBackend::new(64, 22);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), Some(&profile), false))
            .unwrap();

        let text = buffer_text(&terminal);
        assert!(text.contains("24×7 Activity Matrix"));
        assert!(text.contains("Sessions"));
        assert!(text.contains("Reqs / sess"));
        assert!(text.contains("Cost / sess"));
        assert!(text.contains("Avg tokens"));
    }

    #[test]
    fn tiny_terminals_never_render_blank_matrix_box() {
        let records = vec![rec(6, 14, "claude-opus-5", 10_000, 1.25, Some("s1"))];
        let profile = ActivityProfileData::from_records_in(&records, TimezoneMode::Utc);

        for (width, height) in [(29, 20), (30, 13), (31, 14), (31, 15), (80, 15)] {
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| render(frame, frame.area(), Some(&profile), false))
                .unwrap();

            let text = buffer_text(&terminal);
            assert!(
                !text.contains("24×7 Activity Matrix"),
                "rendered blank matrix box at {width}x{height}"
            );
            assert!(
                text.contains("Terminal too small"),
                "expected small-terminal guard at {width}x{height}"
            );
        }
    }

    #[test]
    fn provider_share_aligns_columns_and_omits_bar_on_narrow_widths() {
        let records = vec![
            rec(6, 14, "claude-opus-5", 100_000, 1234.56, Some("s1")),
            rec(8, 10, "gpt-5", 500, 0.05, Some("s2")),
        ];
        let profile = ActivityProfileData::from_records_in(&records, TimezoneMode::Utc);

        // Wide enough for shared bars: both rows must have the exact same percentage column.
        let backend = TestBackend::new(100, 22);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), Some(&profile), false))
            .unwrap();
        let lines = buffer_lines(&terminal);
        let anth = lines
            .iter()
            .find(|l| l.contains("Anthropic"))
            .expect("Anthropic row");
        let oai = lines
            .iter()
            .find(|l| l.contains("OpenAI"))
            .expect("OpenAI row");
        assert_eq!(
            anth.find('%'),
            oai.find('%'),
            "percentage columns should align across rows:\n{anth}\n{oai}"
        );

        // Narrow widths where bar_budget < 4 omit the bar instead of clamping up and overflowing.
        for width in [18_u16, 30, 32] {
            let narrow_backend = TestBackend::new(width, 6);
            let mut narrow_term = Terminal::new(narrow_backend).unwrap();
            narrow_term
                .draw(|frame| render_provider_share(frame, frame.area(), &profile, false))
                .unwrap();
            let narrow_text = buffer_text(&narrow_term);
            assert!(
                !narrow_text.contains('█'),
                "bar should be omitted when budget < 4 at width {width}: {narrow_text}"
            );
            assert!(narrow_text.contains('%'));
            if width >= 30 {
                assert!(
                    narrow_text.contains("$1235") && narrow_text.contains("$0.05"),
                    "costs should render intact at width {width}: {narrow_text}"
                );
            }
        }
    }

    #[test]
    fn no_cost_mode_omits_dollar_amounts_and_uses_token_subtitle() {
        let records = vec![
            rec(6, 14, "claude-opus-5", 10_000, 0.0, Some("s1")),
            rec(8, 10, "gpt-5", 5_000, 0.0, Some("s2")),
        ];
        let profile = ActivityProfileData::from_records_in(&records, TimezoneMode::Utc);

        let backend = TestBackend::new(90, 22);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), Some(&profile), true))
            .unwrap();

        let text = buffer_text(&terminal);
        assert!(text.contains("API Share (by tokens)"));
        assert!(!text.contains("$0.00"));
        assert!(!text.contains("Cost / sess"));
        assert!(text.contains("Sessions"));
        assert!(text.contains("Avg tokens"));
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
                    render(frame, area, data, false);
                })
                .unwrap();

            if width == 120 {
                let text = buffer_text(&terminal);
                assert!(text.contains("24×7 Activity Matrix"));
                assert!(text.contains("API Share (by cost)"));
                assert!(text.contains("Session Shape"));
                assert!(text.contains("Anthropic"));
                assert!(text.contains("14:00"));
            }
        }
    }

    #[test]
    fn interactive_controls_matrix_hover_and_provider_click_align() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let records = vec![
            rec(6, 14, "claude-opus-5", 10_000, 1.25, Some("s1")),
            rec(8, 10, "local-custom", 5_000, 0.50, Some("s2")),
        ];
        let profile = ActivityProfileData::from_records_in(&records, TimezoneMode::Utc);
        let area = Rect::new(0, 0, 100, 26);
        let mut terminal = Terminal::new(TestBackend::new(100, 26)).unwrap();
        terminal
            .draw(|f| {
                render_interactive(
                    f,
                    area,
                    Some(&profile),
                    false,
                    Some("Other"),
                    0,
                    Some(ProfileHover::MatrixCell(0, 14)),
                );
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let top_row: String = (0..100).map(|x| buf[(x, 0)].symbol()).collect();
        let col_of = |s: &str, needle: &str| {
            let idx = s.find(needle).unwrap();
            u16::try_from(s[..idx].chars().count()).unwrap()
        };
        let esc_x = col_of(&top_row, "[← Esc]") + 2;
        assert_eq!(
            hit_test(area, Some(&profile), 0, esc_x, 0),
            Some(ActivityProfileClick::Control(
                super::FullscreenControl::Close
            ))
        );

        let layout = compute_profile_layout(area).unwrap();
        let prov_inner = Block::default()
            .borders(Borders::ALL)
            .inner(layout.provider_area);
        let row1_str: String = (prov_inner.x..prov_inner.x + prov_inner.width)
            .map(|x| buf[(x, prov_inner.y + 1)].symbol())
            .collect();
        assert!(row1_str.contains("Other"), "{row1_str}");
        assert_eq!(
            hit_test(area, Some(&profile), 0, prov_inner.x + 2, prov_inner.y + 1),
            Some(ActivityProfileClick::ToggleProvider("Other".to_string()))
        );
        assert_eq!(
            hit_test(
                area,
                Some(&profile),
                0,
                layout.session_area.x + 3,
                layout.session_area.y + 2
            ),
            Some(ActivityProfileClick::OpenSessions)
        );
        assert_eq!(
            hover_at(
                area,
                Some(&profile),
                0,
                layout.session_area.x + 3,
                layout.session_area.y + 2
            ),
            Some(ProfileHover::SessionShape)
        );
    }
}
