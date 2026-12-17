use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use super::activity_profile::{
    build_hour_axis, level_glyph_and_color, percentile_f64, WEEKDAY_LABELS,
};
use super::heatmap::{render_cell_span_interactive, HeatmapDay};
use super::spike_chart::SpikeViewMode;
use super::usage_table::SortColumn;
use super::{intensity_level, provider_name, render_vertical_bars_colored, vertical_bar_slot_at};
use crate::config::TimezoneMode;
use crate::cost::PricingEngine;
use crate::pacemaker;
use crate::render::{format_cache_hit, format_cost, format_tokens_short};
use crate::rollup;
use crate::timestamp;
use crate::tui::app::{App, FullscreenView, HoverTarget, Scope};
use crate::tui::hit::{
    block_top_title_area, default_hover_style, rect_contains, surface_pill_hover_style, LineBuilder,
};
use crate::tui::theme;
use crate::types::{Record, SessionSummary};

/// Identifier for interactive Bento dashboard tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BentoTileId {
    Breakdown,
    Velocity,
    BottomRight,
    Profile,
}

/// Interactive token segment inside the Cache & Token Mix tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenMixSegment {
    Input,
    CacheRead,
    CacheWrite,
    Output,
    Thinking,
    CacheHit,
}

impl TokenMixSegment {
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Input => "Input",
            Self::CacheRead => "Cache Read",
            Self::CacheWrite => "Cache Write",
            Self::Output => "Output",
            Self::Thinking => "Thinking",
            Self::CacheHit => "Cache hit",
        }
    }

    #[must_use]
    pub(crate) const fn sort_column(self) -> SortColumn {
        match self {
            Self::Input => SortColumn::Input,
            Self::CacheRead => SortColumn::CacheRead,
            Self::CacheWrite => SortColumn::CacheWrite,
            Self::Output => SortColumn::Output,
            Self::Thinking => SortColumn::Thinking,
            Self::CacheHit => SortColumn::CacheHit,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProfileControl {
    Close,
    Expand,
}

pub use crate::config::{BottomRightMode, BreakdownMode, InlineProfileMode, VelocityMode};

/// Click action resolved inside a Bento tile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BentoClick {
    SetBreakdownMode(BreakdownMode),
    ToggleClientSolo(String),
    ToggleApiFilter(String),
    ClearBreakdownFilter,
    SortTable(SortColumn),
    SetVelocityMode(VelocityMode),
    SetBottomRightMode(BottomRightMode),
    OpenFullscreen(FullscreenView),
    OpenSpikeChart {
        mode: SpikeViewMode,
        pinned_bucket: Option<usize>,
    },
    OpenBudgetSettings,
    CloseInlineProfile,
    OpenSession(usize),
    ShowSessionsView,
    SelectDate(NaiveDate),
}

/// Token composition and cache economics for the active scope.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenMixMetrics {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub thinking: u64,
    pub total_tokens: u64,
    pub total_cost: f64,
    pub total_requests: u64,
    pub unpriced_requests: u64,
    pub cache_savings_usd: Option<f64>,
}

/// Single ranked client or API-provider row in the breakdown tile.
#[derive(Debug, Clone, PartialEq)]
pub struct BreakdownItem {
    pub filter_query: String,
    pub label: String,
    pub cost: f64,
    pub tokens: u64,
    pub requests: u64,
    pub share_pct: f64,
}

/// One day in the compact 14-day trend bar chart.
#[derive(Debug, Clone, PartialEq)]
pub struct DailyTrendPoint {
    pub date: NaiveDate,
    pub cost: f64,
    pub tokens: u64,
    pub requests: u64,
    pub dominant_provider: Option<String>,
}

/// Precomputed multi-tile analytics backing the adaptive Bento dashboard.
#[derive(Debug, Clone, Default)]
pub struct BentoData {
    pub token_mix: TokenMixMetrics,
    pub clients: Vec<BreakdownItem>,
    pub api_providers: Vec<BreakdownItem>,
    pub today_hourly_tokens: [u64; 24],
    pub today_hourly_cost: [f64; 24],
    pub today_hourly_dominant: [Option<String>; 24],
    pub daily_trend: Vec<DailyTrendPoint>,
    pub top_sessions: Vec<SessionSummary>,
    pub rhythm_matrix: [[u64; 24]; 7],
    pub peak_hour: Option<u8>,
    pub weekday_share_pct: f64,
    pub session_count: usize,
    pub median_session_cost: f64,
    pub p90_session_cost: f64,
    pub median_session_requests: f64,
    pub p90_session_requests: f64,
    pub avg_session_tokens: u64,
    pub active_streak_days: u32,
    pub best_day_cost: f64,
    pub best_day_tokens: u64,
    pub mini_heatmap: Vec<(NaiveDate, u64)>,
    pub mini_heatmap_days: Vec<HeatmapDay>,
    pub projected_scope_cost: Option<f64>,
    pub insight_hint: String,
}

#[derive(Default)]
struct BreakdownAccum {
    label: String,
    cost: f64,
    tokens: u64,
    requests: u64,
}

/// Build all Bento tile analytics in a single lightweight pass over already-loaded records.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
#[must_use]
pub fn build_bento_data(
    scope_records: &[&Record],
    client_range_records: &[Record],
    window_records: &[Record],
    disabled_providers: &std::collections::BTreeSet<String>,
    pricing: Option<&PricingEngine>,
    tz: TimezoneMode,
    scope: Scope,
    scope_since: NaiveDate,
    scope_until: Option<NaiveDate>,
    today: NaiveDate,
    no_cost: bool,
    workdays_only: bool,
    now: DateTime<Utc>,
    suppress_projection: bool,
    scope_total_cost: f64,
    scope_total_tokens: u64,
    scope_total_requests: u64,
    scope_total_unpriced: u64,
    scope_input: u64,
    scope_output: u64,
    scope_cache_read: u64,
    scope_cache_write: u64,
    scope_thinking: u64,
) -> BentoData {
    let cache_savings_usd = if no_cost {
        None
    } else {
        pricing
            .map(|p| p.estimate_cache_savings_refs(scope_records))
            .filter(|&s| s > 0.005)
    };

    let token_mix = TokenMixMetrics {
        input: scope_input,
        cache_read: scope_cache_read,
        cache_write: scope_cache_write,
        output: scope_output,
        thinking: scope_thinking,
        total_tokens: scope_total_tokens,
        total_cost: scope_total_cost,
        total_requests: scope_total_requests,
        unpriced_requests: scope_total_unpriced,
        cache_savings_usd,
    };

    // Breakdown by Client (all clients in active date range so dimmed ones stay clickable)
    // and by API Provider (active enabled scope records).
    let mut client_map: BTreeMap<String, BreakdownAccum> = BTreeMap::new();
    for r in client_range_records {
        let d = timestamp::date_for(r.timestamp, tz);
        if d < scope_since || scope_until.is_some_and(|u| d > u) {
            continue;
        }
        let tok = r.total_tokens();
        let cost = if no_cost {
            0.0
        } else {
            r.cost_usd.unwrap_or(0.0)
        };
        let client_id = r.provider.to_string();
        let client_entry = client_map
            .entry(client_id.clone())
            .or_insert_with(|| BreakdownAccum {
                label: crate::display::display_client(&client_id).into_owned(),
                ..Default::default()
            });
        client_entry.cost += cost;
        client_entry.tokens = client_entry.tokens.saturating_add(tok);
        client_entry.requests = client_entry.requests.saturating_add(1);
    }

    let mut session_req_map: HashMap<&str, u64> = HashMap::new();
    for r in scope_records {
        if let Some(sid) = r
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let count = session_req_map.entry(sid).or_insert(0);
            *count = count.saturating_add(1);
        }
    }

    let clients = finalize_breakdown(client_map, no_cost);
    let api_providers = build_api_breakdown(scope_records, no_cost);

    // Top sessions in active scope
    let mut top_sessions = rollup::aggregate_by_session_refs_in(scope_records, tz);
    if no_cost {
        top_sessions.sort_by(|a, b| {
            b.total_tokens
                .cmp(&a.total_tokens)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
    } else {
        top_sessions.sort_by(|a, b| {
            b.cost
                .total_cmp(&a.cost)
                .then_with(|| b.total_tokens.cmp(&a.total_tokens))
        });
    }
    let session_count = top_sessions.len();
    let mut session_costs: Vec<f64> = top_sessions.iter().map(|s| s.cost).collect();
    session_costs.sort_by(f64::total_cmp);
    let median_session_cost = percentile_f64(&session_costs, 50.0);
    let p90_session_cost = percentile_f64(&session_costs, 90.0);
    let mut req_counts: Vec<f64> = session_req_map.values().map(|&c| c as f64).collect();
    req_counts.sort_by(f64::total_cmp);
    let median_session_requests = percentile_f64(&req_counts, 50.0);
    let p90_session_requests = percentile_f64(&req_counts, 90.0);
    let total_session_tokens = top_sessions
        .iter()
        .fold(0_u64, |acc, s| acc.saturating_add(s.total_tokens));
    let avg_session_tokens = total_session_tokens
        .checked_div(session_count as u64)
        .unwrap_or(0);
    top_sessions.truncate(12);

    // Window-wide temporal telemetry: today hourly, 14-day daily trend, 24x7 rhythm, mini heatmap
    let mut today_hourly_tokens = [0_u64; 24];
    let mut today_hourly_cost = [0.0_f64; 24];
    let mut today_hourly_providers: [BTreeMap<String, u64>; 24] =
        std::array::from_fn(|_| BTreeMap::new());
    let mut rhythm_matrix = [[0_u64; 24]; 7];
    let mut daily_map: HashMap<NaiveDate, (f64, u64, u64)> = HashMap::new();
    let mut daily_providers: HashMap<NaiveDate, BTreeMap<String, u64>> = HashMap::new();
    let mut weekday_tokens = 0_u64;
    let mut weekend_tokens = 0_u64;

    for r in window_records {
        if disabled_providers.contains(r.provider.as_ref()) {
            continue;
        }
        let date = timestamp::date_for(r.timestamp, tz);
        let tok = r.total_tokens();
        let cost = if no_cost {
            0.0
        } else {
            r.cost_usd.unwrap_or(0.0)
        };
        let api = provider_name(r);
        let (hour, _) = timestamp::hour_minute_in(r.timestamp, tz);
        let h_idx = (hour as usize).min(23);
        let w_idx = date.weekday().num_days_from_monday() as usize;

        rhythm_matrix[w_idx][h_idx] = rhythm_matrix[w_idx][h_idx].saturating_add(tok);
        if w_idx < 5 {
            weekday_tokens = weekday_tokens.saturating_add(tok);
        } else {
            weekend_tokens = weekend_tokens.saturating_add(tok);
        }

        if date == today {
            today_hourly_tokens[h_idx] = today_hourly_tokens[h_idx].saturating_add(tok);
            today_hourly_cost[h_idx] += cost;
            if tok > 0 {
                let p_entry = today_hourly_providers[h_idx]
                    .entry(api.clone())
                    .or_default();
                *p_entry = p_entry.saturating_add(tok);
            }
        }

        let day = daily_map.entry(date).or_insert((0.0, 0, 0));
        day.0 += cost;
        day.1 = day.1.saturating_add(tok);
        day.2 = day.2.saturating_add(1);
        if tok > 0 {
            let dp_entry = daily_providers
                .entry(date)
                .or_default()
                .entry(api)
                .or_default();
            *dp_entry = dp_entry.saturating_add(tok);
        }
    }

    let today_hourly_dominant: [Option<String>; 24] =
        std::array::from_fn(|h| dominant_provider_from_map(&today_hourly_providers[h]));

    let mut hour_totals = [0_u64; 24];
    for row in &rhythm_matrix {
        for (h, &v) in row.iter().enumerate() {
            hour_totals[h] = hour_totals[h].saturating_add(v);
        }
    }
    let peak_hour = hour_totals
        .iter()
        .enumerate()
        .max_by_key(|&(_, v)| v)
        .filter(|&(_, &v)| v > 0)
        .map(|(h, _)| h as u8);

    let total_rhythm = weekday_tokens.saturating_add(weekend_tokens);
    let weekday_share_pct = if total_rhythm > 0 {
        (weekday_tokens as f64 / total_rhythm as f64) * 100.0
    } else {
        0.0
    };

    let daily_trend: Vec<DailyTrendPoint> = (0..14)
        .rev()
        .map(|days_ago| {
            let date = today - Duration::days(days_ago);
            let (cost, tokens, requests) = daily_map.get(&date).copied().unwrap_or((0.0, 0, 0));
            let dominant_provider = daily_providers
                .get(&date)
                .and_then(dominant_provider_from_map);
            DailyTrendPoint {
                date,
                cost,
                tokens,
                requests,
                dominant_provider,
            }
        })
        .collect();

    // Mini heatmap: last 16 weeks (112 days)
    let mini_heatmap: Vec<(NaiveDate, u64)> = (0..112)
        .rev()
        .map(|days_ago| {
            let date = today - Duration::days(days_ago);
            let tokens = daily_map.get(&date).map_or(0, |d| d.1);
            (date, tokens)
        })
        .collect();
    let mini_heatmap_days: Vec<HeatmapDay> = (0..112)
        .rev()
        .filter_map(|days_ago| {
            let date = today - Duration::days(days_ago);
            let (total_cost, total_tokens, request_count) = daily_map.get(&date).copied()?;
            if total_tokens == 0 {
                return None;
            }
            let dominant_provider = daily_providers
                .get(&date)
                .and_then(dominant_provider_from_map)
                .unwrap_or_else(|| "Other".to_string());
            Some(HeatmapDay {
                date,
                total_tokens,
                total_cost,
                request_count,
                dominant_provider,
            })
        })
        .collect();

    let active_streak_days = compute_active_streak(&daily_map, today);
    let best_day_cost = daily_map.values().map(|d| d.0).fold(0.0_f64, f64::max);
    let best_day_tokens = daily_map.values().map(|d| d.1).max().unwrap_or(0);

    let projected_scope_cost = if no_cost || suppress_projection {
        None
    } else {
        project_scope_spend(scope, scope_total_cost, today, tz, now, workdays_only)
    };

    let insight_hint = compute_insight_hint(&token_mix, &clients, no_cost);

    BentoData {
        token_mix,
        clients,
        api_providers,
        today_hourly_tokens,
        today_hourly_cost,
        today_hourly_dominant,
        daily_trend,
        top_sessions,
        rhythm_matrix,
        peak_hour,
        weekday_share_pct,
        session_count,
        median_session_cost,
        p90_session_cost,
        median_session_requests,
        p90_session_requests,
        avg_session_tokens,
        active_streak_days,
        best_day_cost,
        best_day_tokens,
        mini_heatmap,
        mini_heatmap_days,
        projected_scope_cost,
        insight_hint,
    }
}

fn dominant_provider_from_map(map: &BTreeMap<String, u64>) -> Option<String> {
    map.iter()
        .max_by(|(pa, ta), (pb, tb)| ta.cmp(tb).then_with(|| pb.cmp(pa)))
        .map(|(p, _)| p.clone())
}

fn compute_active_streak(daily_map: &HashMap<NaiveDate, (f64, u64, u64)>, today: NaiveDate) -> u32 {
    let start = if daily_map.get(&today).is_some_and(|d| d.1 > 0) {
        today
    } else if let Some(yesterday) = today.pred_opt() {
        if daily_map.get(&yesterday).is_some_and(|d| d.1 > 0) {
            yesterday
        } else {
            return 0;
        }
    } else {
        return 0;
    };

    let mut streak = 0_u32;
    let mut cursor = start;
    while streak < 366 && daily_map.get(&cursor).is_some_and(|d| d.1 > 0) {
        streak += 1;
        let Some(prev) = cursor.pred_opt() else {
            break;
        };
        cursor = prev;
    }
    streak
}

/// Compute ranked API-provider spend breakdown for the active scope records.
#[must_use]
pub(crate) fn build_api_breakdown(scope_records: &[&Record], no_cost: bool) -> Vec<BreakdownItem> {
    let mut api_map: BTreeMap<String, BreakdownAccum> = BTreeMap::new();
    for r in scope_records {
        let tok = r.total_tokens();
        let cost = if no_cost {
            0.0
        } else {
            r.cost_usd.unwrap_or(0.0)
        };
        let api = provider_name(r);
        let api_entry = api_map
            .entry(api.clone())
            .or_insert_with(|| BreakdownAccum {
                label: api,
                ..Default::default()
            });
        api_entry.cost += cost;
        api_entry.tokens = api_entry.tokens.saturating_add(tok);
        api_entry.requests = api_entry.requests.saturating_add(1);
    }
    finalize_breakdown(api_map, no_cost)
}

fn finalize_breakdown(map: BTreeMap<String, BreakdownAccum>, no_cost: bool) -> Vec<BreakdownItem> {
    let total_metric: f64 = map
        .values()
        .map(|a| if no_cost { a.tokens as f64 } else { a.cost })
        .sum();
    let fallback_tokens: f64 = map.values().map(|a| a.tokens as f64).sum();
    let use_tokens = no_cost || total_metric <= 1e-9;
    let denom = if use_tokens {
        fallback_tokens
    } else {
        total_metric
    };

    let mut items: Vec<BreakdownItem> = map
        .into_iter()
        .map(|(key, acc)| {
            let num = if use_tokens {
                acc.tokens as f64
            } else {
                acc.cost
            };
            let share_pct = if denom > 1e-9 {
                (num / denom) * 100.0
            } else {
                0.0
            };
            BreakdownItem {
                filter_query: key,
                label: acc.label,
                cost: acc.cost,
                tokens: acc.tokens,
                requests: acc.requests,
                share_pct,
            }
        })
        .collect();

    items.sort_by(|a, b| {
        if use_tokens {
            b.tokens.cmp(&a.tokens)
        } else {
            b.cost
                .total_cmp(&a.cost)
                .then_with(|| b.tokens.cmp(&a.tokens))
        }
        .then_with(|| a.label.cmp(&b.label))
    });
    items
}

fn project_scope_spend(
    scope: Scope,
    current_cost: f64,
    today: NaiveDate,
    tz: TimezoneMode,
    now: DateTime<Utc>,
    workdays_only: bool,
) -> Option<f64> {
    if current_cost <= 1e-9 {
        return None;
    }
    let (start_date, end_date, use_workdays) = match scope {
        Scope::Today => (today, today.succ_opt().unwrap_or(today), false),
        Scope::Week => {
            let start = today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
            (start, start + Duration::days(7), workdays_only)
        }
        Scope::Month => {
            let start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
            (
                start,
                next_month_start(today.year(), today.month()),
                workdays_only,
            )
        }
        Scope::AllTime => return None,
    };
    let elapsed_frac = pacemaker::elapsed_fraction(start_date, end_date, tz, now, use_workdays);
    // Suppress noisy early-window projections before 8% elapsed.
    if elapsed_frac < 0.08 {
        return None;
    }
    Some(current_cost / elapsed_frac)
}

fn next_month_start(year: i32, month: u32) -> NaiveDate {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    next.unwrap_or_else(|| {
        NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(NaiveDate::MIN) + Duration::days(30)
    })
}

fn compute_insight_hint(mix: &TokenMixMetrics, clients: &[BreakdownItem], no_cost: bool) -> String {
    if mix.total_requests == 0 {
        return "No activity in selected scope".to_string();
    }
    let cache_denom = mix
        .input
        .saturating_add(mix.cache_read)
        .saturating_add(mix.cache_write);
    let cache_pct = if cache_denom > 0 {
        (mix.cache_read as f64 / cache_denom as f64) * 100.0
    } else {
        0.0
    };
    let think_denom = mix.output.saturating_add(mix.thinking);
    let think_pct = if think_denom > 0 {
        (mix.thinking as f64 / think_denom as f64) * 100.0
    } else {
        0.0
    };

    if let Some(saved) = mix
        .cache_savings_usd
        .filter(|&s| s >= 0.10 && cache_pct >= 50.0)
    {
        return format!("Cache saved ~{} ({cache_pct:.0}% hit)", format_cost(saved));
    }
    if cache_denom >= 50_000 && cache_pct < 30.0 {
        return format!("Low cache hit ({cache_pct:.0}%) — check idle gaps");
    }
    if think_pct >= 35.0 && mix.thinking >= 10_000 {
        return format!("Heavy reasoning: {think_pct:.0}% of output tokens");
    }
    if let Some(top) = clients.first().filter(|c| c.share_pct >= 60.0) {
        if no_cost {
            return format!("{} leads ({:.0}% of tokens)", top.label, top.share_pct);
        }
        return format!("{} leads ({:.0}% of spend)", top.label, top.share_pct);
    }
    format!(
        "{} reqs · {} avg/req",
        mix.total_requests,
        format_tokens_short(mix.total_tokens / mix.total_requests.max(1))
    )
}

fn tile_border_style(hovered: bool) -> Style {
    if hovered {
        Style::default().fg(theme::accent()).bg(theme::bg())
    } else {
        theme::border()
    }
}

// ── Tile 1: Cache & Token Mix ─────────────────────────────────────────────

fn token_mix_bar_segments(
    mix: &TokenMixMetrics,
    width: usize,
) -> [(TokenMixSegment, u64, Color, usize); 5] {
    let raw = [
        (TokenMixSegment::Input, mix.input, theme::accent()),
        (TokenMixSegment::CacheRead, mix.cache_read, theme::green()),
        (
            TokenMixSegment::CacheWrite,
            mix.cache_write,
            theme::yellow(),
        ),
        (TokenMixSegment::Output, mix.output, theme::cyan()),
        (TokenMixSegment::Thinking, mix.thinking, theme::purple()),
    ];
    let mut counts = [0_usize; 5];
    if width > 0 && mix.total_tokens > 0 {
        let tot = mix.total_tokens as f64;
        let mut assigned = 0_usize;
        for (i, &(_, val, _)) in raw.iter().enumerate() {
            if val > 0 {
                let w = (((val as f64) / tot) * (width as f64)).round() as usize;
                let clamped = w.max(1).min(width.saturating_sub(assigned));
                counts[i] = clamped;
                assigned = assigned.saturating_add(clamped);
            }
        }
        if assigned < width {
            if let Some((best_i, _)) = raw.iter().enumerate().max_by_key(|&(_, (_, v, _))| v) {
                counts[best_i] = counts[best_i].saturating_add(width - assigned);
            }
        }
    }
    [
        (raw[0].0, raw[0].1, raw[0].2, counts[0]),
        (raw[1].0, raw[1].1, raw[1].2, counts[1]),
        (raw[2].0, raw[2].1, raw[2].2, counts[2]),
        (raw[3].0, raw[3].1, raw[3].2, counts[3]),
        (raw[4].0, raw[4].1, raw[4].2, counts[4]),
    ]
}

fn push_legend_entry(
    b: &mut LineBuilder<TokenMixSegment>,
    dim: Style,
    color: Color,
    label: String,
    seg: TokenMixSegment,
) {
    let dot_base = Style::default().fg(color).bg(theme::bg());
    let dot_hover = Style::default()
        .fg(color)
        .bg(theme::surface_hover())
        .add_modifier(Modifier::BOLD);
    b.push_action("■", dot_base, dot_hover, seg);
    b.push_action(label, dim, surface_pill_hover_style(dim), seg);
}

fn token_mix_legend_builder(
    mix: &TokenMixMetrics,
    inner_width: u16,
) -> LineBuilder<TokenMixSegment> {
    let tot = mix.total_tokens.max(1) as f64;
    let pct_str = |v: u64| -> String { format!("{:.0}%", (v as f64 / tot) * 100.0) };
    let (c_read_lbl, c_write_lbl, think_lbl) = if inner_width >= 44 {
        ("C.Read", "C.Write", "Think")
    } else {
        ("C.R", "C.W", "Th")
    };
    let dim = theme::text_dim();
    let mut b = LineBuilder::new();
    push_legend_entry(
        &mut b,
        dim,
        theme::accent(),
        format!("In {} ", pct_str(mix.input)),
        TokenMixSegment::Input,
    );
    push_legend_entry(
        &mut b,
        dim,
        theme::green(),
        format!("{c_read_lbl} {} ", pct_str(mix.cache_read)),
        TokenMixSegment::CacheRead,
    );
    push_legend_entry(
        &mut b,
        dim,
        theme::yellow(),
        format!("{c_write_lbl} {} ", pct_str(mix.cache_write)),
        TokenMixSegment::CacheWrite,
    );
    push_legend_entry(
        &mut b,
        dim,
        theme::cyan(),
        format!("Out {}", pct_str(mix.output)),
        TokenMixSegment::Output,
    );
    if mix.thinking > 0 && inner_width >= 38 {
        b.push_raw(" ", dim);
        push_legend_entry(
            &mut b,
            dim,
            theme::purple(),
            format!("{think_lbl} {}", pct_str(mix.thinking)),
            TokenMixSegment::Thinking,
        );
    }
    b
}

fn token_mix_hover_tooltip(
    mix: &TokenMixMetrics,
    seg: TokenMixSegment,
    cache_str: &str,
) -> Line<'static> {
    let accent = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let dim = theme::text_dim();
    if seg == TokenMixSegment::CacheHit {
        return Line::from(vec![
            Span::styled("Cache hit: ", accent),
            Span::styled(format!("{cache_str} · click to sort"), dim),
        ]);
    }
    let tokens = match seg {
        TokenMixSegment::Input => mix.input,
        TokenMixSegment::CacheRead => mix.cache_read,
        TokenMixSegment::CacheWrite => mix.cache_write,
        TokenMixSegment::Output => mix.output,
        TokenMixSegment::Thinking => mix.thinking,
        TokenMixSegment::CacheHit => 0,
    };
    let pct = (tokens as f64 / mix.total_tokens.max(1) as f64) * 100.0;
    Line::from(vec![
        Span::styled(format!("{}: ", seg.label()), accent),
        Span::styled(
            format!(
                "{} ({pct:.1}%) · click to sort",
                format_tokens_short(tokens)
            ),
            theme::text(),
        ),
    ])
}

/// Render the Cache & Token Mix tile in the right sidebar.
pub fn render_cache_mix(frame: &mut Frame, area: Rect, app: &App, _hovered: bool) {
    let hovered_seg = match app.hovered {
        Some(HoverTarget::CacheMixSegment(seg)) => Some(seg),
        _ => None,
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style(hovered_seg.is_some()))
        .title(Span::styled(" Cache & Token Mix ", theme::header()))
        .style(theme::text());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 2 || inner.width < 16 {
        return;
    }

    let mix = &app.bento.token_mix;
    if mix.total_tokens == 0 {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No tokens in scope",
                theme::text_dim(),
            ))),
            inner,
        );
        return;
    }

    let cache_str = format_cache_hit(mix.input, mix.cache_read, mix.cache_write);
    let mut lines: Vec<Line> = Vec::with_capacity(5);

    // Row 1: Stacked proportional bar + cache hit %
    let suffix = format!("  {cache_str} hit");
    let bar_w = usize::from(inner.width).saturating_sub(suffix.chars().count());
    let mut row1 = build_token_mix_bar(mix, bar_w, hovered_seg);
    let cache_color = cache_hit_color(mix);
    let cache_style = Style::default()
        .fg(cache_color)
        .bg(if hovered_seg == Some(TokenMixSegment::CacheHit) {
            theme::surface_hover()
        } else {
            theme::bg()
        })
        .add_modifier(Modifier::BOLD);
    row1.push(Span::styled(suffix, cache_style));
    lines.push(Line::from(row1));

    // Row 2: Interactive color-coded legend (% shares)
    lines.push(
        token_mix_legend_builder(mix, inner.width).into_line(hovered_seg.as_ref(), Alignment::Left),
    );

    // Row 3 & 4: Dollar economics / hover tooltip readout
    if inner.height >= 4 {
        lines.push(cache_mix_economics_line(mix, app.no_cost));
        if let Some(seg) = hovered_seg {
            lines.push(token_mix_hover_tooltip(mix, seg, &cache_str));
        } else {
            lines.push(cache_mix_ratio_line(mix, app.no_cost));
        }
    } else if inner.height >= 3 {
        if let Some(seg) = hovered_seg {
            lines.push(token_mix_hover_tooltip(mix, seg, &cache_str));
        } else {
            lines.push(cache_mix_economics_line(mix, app.no_cost));
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

/// Resolve pointer hover inside the Cache & Token Mix tile (`None` on borders/empty rows).
#[must_use]
pub(crate) fn cache_mix_hover(area: Rect, app: &App, col: u16, row: u16) -> Option<HoverTarget> {
    cache_mix_segment_at(area, app, col, row).map(HoverTarget::CacheMixSegment)
}

/// Resolve a left click inside the Cache & Token Mix tile (sorts main table by clicked class).
#[must_use]
pub(crate) fn cache_mix_hit(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    cache_mix_segment_at(area, app, col, row).map(|seg| BentoClick::SortTable(seg.sort_column()))
}

fn cache_mix_segment_at(area: Rect, app: &App, col: u16, row: u16) -> Option<TokenMixSegment> {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    let mix = &app.bento.token_mix;
    if !rect_contains(inner, col, row)
        || inner.height < 2
        || inner.width < 16
        || mix.total_tokens == 0
    {
        return None;
    }
    if row == inner.y {
        let cache_str = format_cache_hit(mix.input, mix.cache_read, mix.cache_write);
        let suffix = format!("  {cache_str} hit");
        let suffix_w = suffix.chars().count();
        let bar_w = usize::from(inner.width).saturating_sub(suffix_w);
        let rel_x = usize::from(col - inner.x);
        let mut cursor = 0usize;
        for (seg, _, _, count) in token_mix_bar_segments(mix, bar_w) {
            if count > 0 {
                if rel_x >= cursor && rel_x < cursor + count {
                    return Some(seg);
                }
                cursor += count;
            }
        }
        if rel_x >= bar_w && rel_x < bar_w + suffix_w {
            return Some(TokenMixSegment::CacheHit);
        }
        return None;
    }
    if row == inner.y + 1 {
        return token_mix_legend_builder(mix, inner.width).hit_at(
            Rect::new(inner.x, inner.y + 1, inner.width, 1),
            Alignment::Left,
            col,
            row,
        );
    }
    None
}

fn cache_mix_economics_line(mix: &TokenMixMetrics, no_cost: bool) -> Line<'static> {
    if no_cost {
        let avg_tok = mix.total_tokens / mix.total_requests.max(1);
        return Line::from(vec![
            Span::styled("Avg/req ", theme::text_dim()),
            Span::styled(format_tokens_short(avg_tok), theme::text_bold()),
            Span::styled(" · Reqs ", theme::text_dim()),
            Span::styled(format!("{}", mix.total_requests), theme::text()),
        ]);
    }
    let per_m = if mix.total_tokens > 0 {
        mix.total_cost / (mix.total_tokens as f64 / 1_000_000.0)
    } else {
        0.0
    };
    let mut spans = Vec::new();
    if let Some(saved) = mix.cache_savings_usd {
        spans.push(Span::styled("Saved ", theme::text_dim()));
        spans.push(Span::styled(
            format!("~{}", format_cost(saved)),
            Style::default()
                .fg(theme::green())
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(" · ", theme::text_dim()));
    }
    spans.push(Span::styled(
        format!("{}/1M", format_cost(per_m)),
        theme::text_bold(),
    ));
    if mix.total_requests > 0 {
        let per_req = mix.total_cost / (mix.total_requests as f64);
        spans.push(Span::styled(" · ", theme::text_dim()));
        spans.push(Span::styled(
            format!("{}/req", format_cost(per_req)),
            theme::text_dim(),
        ));
    }
    Line::from(spans)
}

fn cache_mix_ratio_line(mix: &TokenMixMetrics, no_cost: bool) -> Line<'static> {
    let non_cached_in = mix.input.max(1) as f64;
    let out_in_ratio = mix.output as f64 / non_cached_in;
    let mut spans = vec![
        Span::styled("Out/In ", theme::text_dim()),
        Span::styled(format!("{out_in_ratio:.2}×"), theme::text()),
    ];
    if mix.thinking > 0 {
        let th_share =
            (mix.thinking as f64 / mix.output.saturating_add(mix.thinking).max(1) as f64) * 100.0;
        spans.push(Span::styled(" · Think ", theme::text_dim()));
        spans.push(Span::styled(format!("{th_share:.0}%"), theme::text()));
    }
    if !no_cost && mix.unpriced_requests > 0 {
        spans.push(Span::styled(
            format!(" · {} unpriced", mix.unpriced_requests),
            Style::default().fg(theme::yellow()).bg(theme::bg()),
        ));
    }
    Line::from(spans)
}

fn build_token_mix_bar(
    mix: &TokenMixMetrics,
    width: usize,
    hovered_seg: Option<TokenMixSegment>,
) -> Vec<Span<'static>> {
    if width == 0 || mix.total_tokens == 0 {
        return Vec::new();
    }
    token_mix_bar_segments(mix, width)
        .into_iter()
        .filter(|&(_, _, _, count)| count > 0)
        .map(|(seg, _, color, count)| {
            let mut style = Style::default().fg(color).bg(theme::bg());
            if hovered_seg == Some(seg) {
                style = style
                    .bg(theme::surface_hover())
                    .add_modifier(Modifier::BOLD);
            }
            Span::styled("█".repeat(count), style)
        })
        .collect()
}

fn cache_hit_color(mix: &TokenMixMetrics) -> Color {
    let denom = mix
        .input
        .saturating_add(mix.cache_read)
        .saturating_add(mix.cache_write);
    if denom == 0 {
        return theme::dim();
    }
    let pct = (mix.cache_read as f64 / denom as f64) * 100.0;
    if pct >= 70.0 {
        theme::green()
    } else if pct >= 35.0 {
        theme::yellow()
    } else {
        theme::dim()
    }
}

// ── Tile 2: Clients / API Providers Breakdown ─────────────────────────────

const CLIENTS_TAB: &str = "Clients";
const APIS_TAB: &str = "APIs";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BreakdownHeaderAction {
    Mode(BreakdownMode),
    Clear,
}

fn breakdown_header_builder(app: &App) -> LineBuilder<BreakdownHeaderAction> {
    let active_tab = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let inactive_tab = theme::text_dim();
    let clients_style = if app.breakdown_mode == BreakdownMode::Clients {
        active_tab
    } else {
        inactive_tab
    };
    let apis_style = if app.breakdown_mode == BreakdownMode::ApiProviders {
        active_tab
    } else {
        inactive_tab
    };
    let mut b = LineBuilder::new();
    b.push_raw(" ", inactive_tab);
    b.push_action(
        CLIENTS_TAB,
        clients_style,
        default_hover_style(clients_style),
        BreakdownHeaderAction::Mode(BreakdownMode::Clients),
    );
    b.push_raw(" │ ", inactive_tab);
    b.push_action(
        APIS_TAB,
        apis_style,
        default_hover_style(apis_style),
        BreakdownHeaderAction::Mode(BreakdownMode::ApiProviders),
    );
    b.push_raw(" ", inactive_tab);
    b
}

fn breakdown_clear_builder(app: &App) -> Option<LineBuilder<BreakdownHeaderAction>> {
    let active_clear = match app.breakdown_mode {
        BreakdownMode::Clients => !app.disabled_providers.is_empty(),
        BreakdownMode::ApiProviders => app.api_filter.is_some(),
    };
    if !active_clear {
        return None;
    }
    let style = Style::default()
        .fg(theme::yellow())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let mut b = LineBuilder::new();
    b.push_raw(" ", theme::text_dim());
    b.push_action(
        "[× Clear]",
        style,
        default_hover_style(style),
        BreakdownHeaderAction::Clear,
    );
    b.push_raw(" ", theme::text_dim());
    Some(b)
}

/// Render the clickable Client / API-Provider Spend Mix tile.
pub fn render_breakdown(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    let hovered_hdr = match app.hovered {
        Some(HoverTarget::BreakdownTab(m)) => Some(BreakdownHeaderAction::Mode(m)),
        Some(HoverTarget::BreakdownClear) => Some(BreakdownHeaderAction::Clear),
        _ => None,
    };
    let title_builder = breakdown_header_builder(app);
    let title = title_builder.into_line(hovered_hdr.as_ref(), Alignment::Left);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style(hovered))
        .title(title)
        .style(theme::text());
    if area.width >= 30 {
        if let Some(clear_b) = breakdown_clear_builder(app) {
            block = block.title_top(clear_b.into_line(hovered_hdr.as_ref(), Alignment::Right));
        }
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width < 18 {
        return;
    }

    let items = active_breakdown_items(app);
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No client activity",
                theme::text_dim(),
            ))),
            inner,
        );
        return;
    }

    let max_rows = usize::from(inner.height);
    let scroll = app
        .breakdown_scroll
        .min(items.len().saturating_sub(max_rows));
    let total_w = usize::from(inner.width);
    let label_w = (total_w / 3).clamp(10, 14);
    let val_w = 8_usize;
    let pct_w = 5_usize;
    let bar_w = total_w.saturating_sub(label_w + val_w + pct_w + 3);
    let filter_lower = app.applied_filter.to_lowercase();
    let hovered_row = match app.hovered {
        Some(HoverTarget::BreakdownRow(idx)) => Some(idx),
        _ => None,
    };

    let lines: Vec<Line> = items
        .iter()
        .enumerate()
        .skip(scroll)
        .take(max_rows)
        .map(|(idx, item)| {
            render_breakdown_row(
                app,
                idx,
                item,
                &filter_lower,
                label_w,
                bar_w,
                val_w,
                total_w,
                hovered_row == Some(idx),
            )
        })
        .collect();

    frame.render_widget(Paragraph::new(lines), inner);
}

#[allow(clippy::too_many_arguments)]
fn render_breakdown_row(
    app: &App,
    idx: usize,
    item: &BreakdownItem,
    filter_lower: &str,
    label_w: usize,
    bar_w: usize,
    val_w: usize,
    total_w: usize,
    row_hovered: bool,
) -> Line<'static> {
    let (is_active_filter, is_dimmed) = match app.breakdown_mode {
        BreakdownMode::Clients => (
            !app.disabled_providers.is_empty() && app.provider_enabled(&item.filter_query),
            !app.provider_enabled(&item.filter_query),
        ),
        BreakdownMode::ApiProviders => {
            if let Some(ref api) = app.api_filter {
                let matched = api.eq_ignore_ascii_case(&item.filter_query);
                (matched, !matched)
            } else {
                let matched = !filter_lower.is_empty()
                    && (filter_lower == item.filter_query.to_lowercase()
                        || filter_lower == item.label.to_lowercase());
                (matched, false)
            }
        }
    };
    let row_bg = if row_hovered {
        theme::surface_hover()
    } else {
        theme::bg()
    };
    let name = truncate_str(&item.label, label_w);
    let filled = ((item.share_pct / 100.0) * (bar_w as f64)).round() as usize;
    let filled = filled.min(bar_w);
    let empty = bar_w.saturating_sub(filled);
    let val_text = if app.no_cost {
        format_tokens_short(item.tokens)
    } else {
        format_cost(item.cost)
    };
    let bar_color = if is_dimmed {
        theme::dim()
    } else if app.breakdown_mode == BreakdownMode::ApiProviders {
        theme::provider_color(&item.filter_query)
    } else {
        breakdown_bar_color(idx)
    };
    let name_style = if is_active_filter {
        Style::default()
            .fg(theme::yellow())
            .bg(row_bg)
            .add_modifier(Modifier::BOLD)
    } else if row_hovered {
        Style::default()
            .fg(theme::fg_bright())
            .bg(row_bg)
            .add_modifier(Modifier::BOLD)
    } else if is_dimmed {
        Style::default().fg(theme::dim()).bg(row_bg)
    } else {
        Style::default().fg(theme::fg()).bg(row_bg)
    };
    let val_style = if is_dimmed {
        Style::default().fg(theme::dim()).bg(row_bg)
    } else {
        Style::default()
            .fg(theme::fg_bright())
            .bg(row_bg)
            .add_modifier(Modifier::BOLD)
    };
    let val_padded = crate::render::helpers::pad_left_width(&val_text, val_w);
    let mut spans = vec![
        Span::styled(format!("{name:<label_w$}"), name_style),
        Span::styled(" ", Style::default().fg(theme::dim()).bg(row_bg)),
        Span::styled(
            "█".repeat(filled),
            Style::default().fg(bar_color).bg(row_bg),
        ),
        Span::styled(
            "░".repeat(empty),
            Style::default().fg(theme::empty_cell_color()).bg(row_bg),
        ),
        Span::styled(
            format!(" {:>3.0}%", item.share_pct),
            Style::default().fg(theme::dim()).bg(row_bg),
        ),
        Span::styled(format!(" {val_padded}"), val_style),
    ];
    let used_w: usize = spans.iter().map(Span::width).sum();
    if total_w > used_w {
        spans.push(Span::styled(
            " ".repeat(total_w - used_w),
            Style::default().bg(row_bg),
        ));
    }
    Line::from(spans)
}

fn active_breakdown_items(app: &App) -> &[BreakdownItem] {
    match app.breakdown_mode {
        BreakdownMode::Clients => &app.bento.clients,
        BreakdownMode::ApiProviders => &app.bento.api_providers,
    }
}

/// Resolve a left click inside the Breakdown tile (header tabs, clear pill, or filter rows).
#[must_use]
pub(crate) fn breakdown_hit(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    if row == area.y {
        let title_area = block_top_title_area(area);
        if area.width >= 30 {
            if let Some(clear_b) = breakdown_clear_builder(app) {
                if let Some(BreakdownHeaderAction::Clear) =
                    clear_b.hit_at(title_area, Alignment::Right, col, row)
                {
                    return Some(BentoClick::ClearBreakdownFilter);
                }
            }
        }
        if let Some(BreakdownHeaderAction::Mode(mode)) =
            breakdown_header_builder(app).hit_at(title_area, Alignment::Left, col, row)
        {
            return Some(BentoClick::SetBreakdownMode(mode));
        }
        return None;
    }
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if rect_contains(inner, col, row) && inner.height > 0 && inner.width >= 18 {
        let items = active_breakdown_items(app);
        let max_rows = usize::from(inner.height);
        let scroll = app
            .breakdown_scroll
            .min(items.len().saturating_sub(max_rows));
        let idx = scroll.saturating_add(usize::from(row - inner.y));
        if let Some(item) = items.get(idx) {
            return Some(match app.breakdown_mode {
                BreakdownMode::Clients => BentoClick::ToggleClientSolo(item.filter_query.clone()),
                BreakdownMode::ApiProviders => {
                    BentoClick::ToggleApiFilter(item.filter_query.clone())
                }
            });
        }
    }
    None
}

/// Resolve pointer hover inside the Breakdown tile.
#[must_use]
pub(crate) fn breakdown_hover(area: Rect, app: &App, col: u16, row: u16) -> Option<HoverTarget> {
    if !rect_contains(area, col, row) {
        return None;
    }
    if row == area.y {
        let title_area = block_top_title_area(area);
        if area.width >= 30 {
            if let Some(clear_b) = breakdown_clear_builder(app) {
                if clear_b
                    .hit_at(title_area, Alignment::Right, col, row)
                    .is_some()
                {
                    return Some(HoverTarget::BreakdownClear);
                }
            }
        }
        if let Some(BreakdownHeaderAction::Mode(mode)) =
            breakdown_header_builder(app).hit_at(title_area, Alignment::Left, col, row)
        {
            return Some(HoverTarget::BreakdownTab(mode));
        }
        return Some(HoverTarget::Tile(BentoTileId::Breakdown));
    }
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if rect_contains(inner, col, row) && inner.height > 0 && inner.width >= 18 {
        let items = active_breakdown_items(app);
        let max_rows = usize::from(inner.height);
        let scroll = app
            .breakdown_scroll
            .min(items.len().saturating_sub(max_rows));
        let idx = scroll.saturating_add(usize::from(row - inner.y));
        if idx < items.len() {
            return Some(HoverTarget::BreakdownRow(idx));
        }
    }
    Some(HoverTarget::Tile(BentoTileId::Breakdown))
}

fn breakdown_bar_color(idx: usize) -> Color {
    match idx % 5 {
        0 => theme::accent(),
        1 => theme::cyan(),
        2 => theme::green(),
        3 => theme::yellow(),
        _ => theme::purple(),
    }
}

// ── Tile 3: Pace, Forecast & Insights ─────────────────────────────────────

fn pace_projected_spans(app: &App) -> Vec<Span<'static>> {
    if let Some(proj) = app.bento.projected_scope_cost {
        let scope_word = match app.scope {
            Scope::Today => "today",
            Scope::Week => "week",
            Scope::Month => "month",
            Scope::AllTime => "period",
        };
        let mut spans = vec![
            Span::styled(format!("Projected {scope_word} "), theme::text_dim()),
            Span::styled(
                format!("~{}", format_cost(proj)),
                Style::default()
                    .fg(theme::accent())
                    .bg(theme::bg())
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some(budget) = super::budget_bar::active_budget(app) {
            let matching_scope = (app.scope == Scope::Today && budget.label == "Daily budget")
                || (app.scope == Scope::Week && budget.label == "Weekly budget")
                || (app.scope == Scope::Month && budget.label == "Monthly budget");
            if matching_scope && budget.limit > 0.0 {
                let delta = proj - budget.limit;
                let (tag, color) = if delta > 0.01 {
                    (format!(" (+{} over)", format_cost(delta)), theme::red())
                } else {
                    (
                        format!(" ({} under)", format_cost(delta.abs())),
                        theme::green(),
                    )
                };
                spans.push(Span::styled(
                    tag,
                    Style::default().fg(color).bg(theme::bg()),
                ));
            }
        }
        spans
    } else {
        vec![
            Span::styled("Sessions ", theme::text_dim()),
            Span::styled(format!("{}", app.bento.session_count), theme::text_bold()),
            Span::styled(" · Reqs ", theme::text_dim()),
            Span::styled(format!("{}", app.detail_total_requests), theme::text()),
        ]
    }
}

fn pace_best_day_text(app: &App) -> Option<String> {
    if app.no_cost {
        (app.bento.best_day_tokens > 0).then(|| format_tokens_short(app.bento.best_day_tokens))
    } else if app.bento.best_day_cost > 0.0 {
        Some(format_cost(app.bento.best_day_cost))
    } else {
        (app.bento.best_day_tokens > 0).then(|| format_tokens_short(app.bento.best_day_tokens))
    }
}

fn pace_streak_and_best_spans(app: &App) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if app.bento.active_streak_days > 0 {
        spans.push(Span::styled("Streak ", theme::text_dim()));
        spans.push(Span::styled(
            format!("{}d", app.bento.active_streak_days),
            theme::text_bold(),
        ));
    }
    if let Some(best) = pace_best_day_text(app) {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", theme::text_dim()));
        }
        spans.push(Span::styled("Best day ", theme::text_dim()));
        spans.push(Span::styled(best, theme::text()));
    }
    if spans.is_empty() {
        spans.push(Span::styled(
            format!(
                "Avg/req {} tok",
                format_tokens_short(
                    app.bento.token_mix.total_tokens / app.bento.token_mix.total_requests.max(1)
                )
            ),
            theme::text_dim(),
        ));
    }
    spans
}

fn apply_row_hover_bg(spans: &mut [Span<'static>], hovered: bool) {
    if hovered {
        for span in spans {
            span.style = span.style.bg(theme::surface_hover());
        }
    }
}

fn render_pace_compact_strip(frame: &mut Frame, inner: Rect, app: &App) {
    let wide = inner.width >= 74;
    let sep = if wide { "  │  " } else { " · " };
    let mut row1 = pace_projected_spans(app);

    let sb_spans = pace_streak_and_best_spans(app);
    let used_w: usize = row1.iter().map(|s| s.content.chars().count()).sum();
    let need_w: usize = sb_spans.iter().map(|s| s.content.chars().count()).sum();
    if used_w + sep.chars().count() + need_w <= usize::from(inner.width) {
        row1.push(Span::styled(sep, theme::text_dim()));
        row1.extend(sb_spans);
    }
    apply_row_hover_bg(
        &mut row1,
        app.hovered == Some(HoverTarget::PaceBudget)
            || app.hovered == Some(HoverTarget::PaceSessions),
    );

    let peak = app
        .bento
        .peak_hour
        .map_or_else(|| "—".to_string(), |h| format!("{h:02}:00"));
    let prefix = format!(
        "Peak {peak} · Wkday {:.0}%{sep}▸ ",
        app.bento.weekday_share_pct
    );
    let hint_w = usize::from(inner.width).saturating_sub(prefix.chars().count());
    let hint = truncate_str(&app.bento.insight_hint, hint_w);
    let mut row2_spans = vec![
        Span::styled("Peak ", theme::text_dim()),
        Span::styled(peak, theme::text_bold()),
        Span::styled(
            format!(" · Wkday {:.0}%{sep}", app.bento.weekday_share_pct),
            theme::text_dim(),
        ),
        Span::styled("▸ ", Style::default().fg(theme::cyan()).bg(theme::bg())),
        Span::styled(hint, theme::text()),
    ];
    apply_row_hover_bg(&mut row2_spans, app.hovered == Some(HoverTarget::PacePeak));

    frame.render_widget(
        Paragraph::new(vec![Line::from(row1), Line::from(row2_spans)]),
        inner,
    );
}

fn pace_row5_line(app: &App) -> Option<Line<'static>> {
    if app.no_cost {
        if app.bento.session_count > 0 {
            return Some(Line::from(vec![
                Span::styled("Session ", theme::text_dim()),
                Span::styled(
                    format!(
                        "p50 {:.1} req · avg {} tok",
                        app.bento.median_session_requests,
                        format_tokens_short(app.bento.avg_session_tokens)
                    ),
                    theme::text(),
                ),
            ]));
        }
        return None;
    }
    let reqs = app.bento.token_mix.total_requests;
    if reqs == 0 {
        return None;
    }
    let avg_tok = app.bento.token_mix.total_tokens / reqs;
    let avg_cost = app.bento.token_mix.total_cost / (reqs as f64);
    Some(Line::from(vec![
        Span::styled("Avg/req ", theme::text_dim()),
        Span::styled(format_cost(avg_cost), theme::text_bold()),
        Span::styled(
            format!(" ({} tok) · {} reqs", format_tokens_short(avg_tok), reqs),
            theme::text_dim(),
        ),
    ]))
}

/// Render the Pace, Forecast & Deterministic Insights tile without duplicating Header or Budget Bar badges.
pub fn render_pace_forecast(frame: &mut Frame, area: Rect, app: &App, _hovered: bool) {
    let pace_hovered = matches!(
        app.hovered,
        Some(
            HoverTarget::PaceBudget
                | HoverTarget::PaceSessions
                | HoverTarget::PaceStreak
                | HoverTarget::PacePeak
        )
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style(pace_hovered))
        .title(Span::styled(" Pace & Forecast ", theme::header()))
        .style(theme::text());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 2 || inner.width < 18 {
        return;
    }

    // Wide 2-line telemetry strip used when reflowed below the table on tight narrow-tall panes.
    if inner.height == 2 && inner.width >= 60 {
        render_pace_compact_strip(frame, inner, app);
        return;
    }

    let mut lines: Vec<Line> = Vec::with_capacity(5);
    // Row 1: Projected end-of-period spend (+ budget headroom) or scope session/request summary
    let mut row1 = pace_projected_spans(app);
    apply_row_hover_bg(
        &mut row1,
        app.hovered == Some(HoverTarget::PaceBudget)
            || app.hovered == Some(HoverTarget::PaceSessions),
    );
    lines.push(Line::from(row1));

    // Row 2: Streak & Best day (or avg/req fallback) -> clicks to Fullscreen Heatmap
    let mut row2 = pace_streak_and_best_spans(app);
    apply_row_hover_bg(&mut row2, app.hovered == Some(HoverTarget::PaceStreak));
    lines.push(Line::from(row2));

    // Row 3: Peak hour + weekday share + median/p90 session cost -> clicks to Fullscreen 24×7 Profile
    if inner.height >= 3 {
        let peak = app
            .bento
            .peak_hour
            .map_or_else(|| "—".to_string(), |h| format!("{h:02}:00"));
        let mut spans = vec![
            Span::styled("Peak ", theme::text_dim()),
            Span::styled(peak, theme::text_bold()),
            Span::styled(
                format!(" · Wkday {:.0}%", app.bento.weekday_share_pct),
                theme::text_dim(),
            ),
        ];
        if !app.no_cost && app.bento.session_count > 0 && inner.width >= 34 {
            let sess_stats = if inner.width >= 44 && app.bento.p90_session_cost > 0.0 {
                format!(
                    " · p50 {} p90 {}",
                    format_cost(app.bento.median_session_cost),
                    format_cost(app.bento.p90_session_cost)
                )
            } else {
                format!(" · p50 {}", format_cost(app.bento.median_session_cost))
            };
            spans.push(Span::styled(sess_stats, theme::text_dim()));
        }
        apply_row_hover_bg(&mut spans, app.hovered == Some(HoverTarget::PacePeak));
        lines.push(Line::from(spans));
    }

    // Row 4: Deterministic insight callout
    if inner.height >= 4 {
        let hint = truncate_str(
            &app.bento.insight_hint,
            usize::from(inner.width).saturating_sub(2),
        );
        lines.push(Line::from(vec![
            Span::styled("▸ ", Style::default().fg(theme::cyan()).bg(theme::bg())),
            Span::styled(hint, theme::text()),
        ]));
    }

    // Row 5 (when tall in sidebar): Per-request economics (unique to Pace & Forecast)
    if inner.height >= 5 {
        if let Some(line) = pace_row5_line(app) {
            lines.push(line);
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

/// Resolve a left click inside the Pace & Forecast tile.
#[must_use]
pub(crate) fn pace_hit(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if !rect_contains(inner, col, row) || inner.height < 2 || inner.width < 18 {
        return None;
    }
    let rel_row = row - inner.y;
    if rel_row == 0 {
        return if !app.no_cost && app.bento.projected_scope_cost.is_some() {
            Some(BentoClick::OpenBudgetSettings)
        } else {
            Some(BentoClick::ShowSessionsView)
        };
    }
    if inner.height == 2 && inner.width >= 60 {
        return (rel_row == 1)
            .then_some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile));
    }
    if rel_row == 1 {
        return Some(BentoClick::OpenFullscreen(FullscreenView::Heatmap));
    }
    if inner.height >= 3 && rel_row == 2 {
        return Some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile));
    }
    None
}

/// Resolve pointer hover inside the Pace & Forecast tile (`None` on borders/static rows).
#[must_use]
pub(crate) fn pace_hover(area: Rect, app: &App, col: u16, row: u16) -> Option<HoverTarget> {
    match pace_hit(area, app, col, row) {
        Some(BentoClick::OpenBudgetSettings) => Some(HoverTarget::PaceBudget),
        Some(BentoClick::ShowSessionsView) => Some(HoverTarget::PaceSessions),
        Some(BentoClick::OpenFullscreen(FullscreenView::Heatmap)) => Some(HoverTarget::PaceStreak),
        Some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile)) => {
            Some(HoverTarget::PacePeak)
        }
        _ => None,
    }
}

// ── Bottom-Left Tile: Velocity (Today Hourly / 14d Daily Trend) ───────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VelocityHeaderAction {
    Mode(VelocityMode),
    Expand,
}

fn velocity_tabs_builder(app: &App) -> LineBuilder<VelocityHeaderAction> {
    let active_tab = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let inactive_tab = theme::text_dim();
    let today_style = if app.velocity_mode == VelocityMode::Today {
        active_tab
    } else {
        inactive_tab
    };
    let trend_style = if app.velocity_mode == VelocityMode::Daily14d {
        active_tab
    } else {
        inactive_tab
    };
    let mut b = LineBuilder::new();
    b.push_raw(" ", inactive_tab);
    b.push_action(
        "Today",
        today_style,
        default_hover_style(today_style),
        VelocityHeaderAction::Mode(VelocityMode::Today),
    );
    b.push_raw(" │ ", inactive_tab);
    b.push_action(
        "14d Trend",
        trend_style,
        default_hover_style(trend_style),
        VelocityHeaderAction::Mode(VelocityMode::Daily14d),
    );
    b.push_raw(" ", inactive_tab);
    b
}

fn velocity_expand_builder() -> LineBuilder<VelocityHeaderAction> {
    let dim = theme::text_dim();
    let mut b = LineBuilder::new();
    b.push_raw(" ", dim);
    b.push_action(
        "[↗]",
        dim,
        default_hover_style(dim),
        VelocityHeaderAction::Expand,
    );
    b.push_raw(" ", dim);
    b
}

/// Render the bottom-left Velocity chart tile (`[Today] │ [14d Trend]` + `[↗]`).
pub fn render_velocity(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    let hovered_hdr = match app.hovered {
        Some(HoverTarget::VelocityTab(mode)) => Some(VelocityHeaderAction::Mode(mode)),
        Some(HoverTarget::VelocityExpand) => Some(VelocityHeaderAction::Expand),
        _ => None,
    };

    let title = velocity_tabs_builder(app).into_line(hovered_hdr.as_ref(), Alignment::Left);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style(hovered))
        .title(title)
        .style(theme::text());
    if area.width >= 26 {
        block = block
            .title_top(velocity_expand_builder().into_line(hovered_hdr.as_ref(), Alignment::Right));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 3 || inner.width < 20 {
        return;
    }

    match app.velocity_mode {
        VelocityMode::Today => render_today_velocity(frame, inner, app),
        VelocityMode::Daily14d => render_daily_trend(frame, inner, app),
    }
}

fn render_today_velocity(frame: &mut Frame, inner: Rect, app: &App) {
    let use_tokens = app.no_cost || !app.bento.today_hourly_cost.iter().any(|&c| c > 0.0);
    let values: Vec<(f64, Color)> = (0..24)
        .map(|h| {
            let val = if use_tokens {
                app.bento.today_hourly_tokens[h] as f64
            } else {
                app.bento.today_hourly_cost[h]
            };
            let color = match app.bento.today_hourly_dominant[h].as_deref() {
                Some(prov) => theme::provider_color(prov),
                None => theme::cyan(),
            };
            (val, color)
        })
        .collect();

    let hovered_slot = match app.hovered {
        Some(HoverTarget::VelocityBar(slot)) if app.velocity_mode == VelocityMode::Today => {
            Some(slot)
        }
        _ => None,
    };

    let chart_h = usize::from(inner.height.saturating_sub(2)).max(1);
    let bar_lines = render_vertical_bars_colored(
        &values,
        usize::from(inner.width),
        chart_h,
        None,
        hovered_slot,
    );

    let peak_idx = values
        .iter()
        .enumerate()
        .max_by(|(_, (a, _)), (_, (b, _))| a.total_cmp(b))
        .filter(|(_, &(v, _))| v > 0.0)
        .map(|(i, _)| i);
    let footer_line = if let Some(h) = hovered_slot.filter(|&h| h < 24) {
        let tok = app.bento.today_hourly_tokens[h];
        let cost = app.bento.today_hourly_cost[h];
        let metric = if app.no_cost || cost <= 0.0 {
            format!("{} tok", format_tokens_short(tok))
        } else {
            format!("{} ({} tok)", format_cost(cost), format_tokens_short(tok))
        };
        Line::from(vec![
            Span::styled(format!("{h:02}:00 · "), theme::text_dim()),
            Span::styled(metric, theme::text_bold()),
            Span::styled(" · click to inspect", theme::text_dim()),
        ])
    } else {
        let peak_str = peak_idx.map_or_else(
            || "No activity today".to_string(),
            |h| {
                let metric = if app.no_cost || app.bento.today_hourly_cost[h] <= 0.0 {
                    format_tokens_short(app.bento.today_hourly_tokens[h])
                } else {
                    format_cost(app.bento.today_hourly_cost[h])
                };
                format!("Peak {h:02}:00 ({metric})")
            },
        );
        Line::from(vec![
            Span::styled("Today hourly · ", theme::text_dim()),
            Span::styled(peak_str, theme::text()),
        ])
    };

    let mut lines = bar_lines;
    lines.push(Line::from(Span::styled(
        axis_labels(
            usize::from(inner.width),
            &["00h", "06h", "12h", "18h", "23h"],
        ),
        theme::text_dim(),
    )));
    if inner.height >= 4 {
        lines.push(footer_line);
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_daily_trend(frame: &mut Frame, inner: Rect, app: &App) {
    let trend = &app.bento.daily_trend;
    let use_tokens = app.no_cost || !trend.iter().any(|d| d.cost > 0.0);
    let values: Vec<(f64, Color)> = trend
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
    let selected_idx = app
        .custom_range
        .as_ref()
        .filter(|r| !r.all_time && r.since == r.until)
        .and_then(|r| trend.iter().position(|d| d.date == r.since));
    let hovered_slot = match app.hovered {
        Some(HoverTarget::VelocityBar(slot)) if app.velocity_mode == VelocityMode::Daily14d => {
            Some(slot)
        }
        _ => None,
    };

    let chart_h = usize::from(inner.height.saturating_sub(2)).max(1);
    let bar_lines = render_vertical_bars_colored(
        &values,
        usize::from(inner.width),
        chart_h,
        selected_idx,
        hovered_slot,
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

    let footer_line = if let Some(point) = hovered_slot.and_then(|idx| trend.get(idx)) {
        let metric = if use_tokens {
            format!("{} tok", format_tokens_short(point.tokens))
        } else {
            format!(
                "{} ({} tok)",
                format_cost(point.cost),
                format_tokens_short(point.tokens)
            )
        };
        Line::from(vec![
            Span::styled(
                format!("{} · ", point.date.format("%b %d")),
                theme::text_dim(),
            ),
            Span::styled(metric, theme::text_bold()),
            Span::styled(" · click to filter", theme::text_dim()),
        ])
    } else {
        let peak = trend
            .iter()
            .max_by(|a, b| {
                if use_tokens {
                    a.tokens.cmp(&b.tokens)
                } else {
                    a.cost.total_cmp(&b.cost)
                }
            })
            .filter(|d| d.tokens > 0);
        let summary = peak.map_or_else(
            || "No activity in last 14d".to_string(),
            |d| {
                let val = if use_tokens {
                    format_tokens_short(d.tokens)
                } else {
                    format_cost(d.cost)
                };
                format!("Peak {} ({val})", d.date.format("%b %d"))
            },
        );
        Line::from(vec![
            Span::styled("Last 14d · ", theme::text_dim()),
            Span::styled(summary, theme::text()),
        ])
    };

    let mut lines = bar_lines;
    lines.push(Line::from(Span::styled(
        axis_labels(usize::from(inner.width), &[&first_lbl, &mid_lbl, &last_lbl]),
        theme::text_dim(),
    )));
    if inner.height >= 4 {
        lines.push(footer_line);
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

#[must_use]
pub(crate) fn axis_labels(width: usize, labels: &[&str]) -> String {
    if width == 0 || labels.is_empty() {
        return String::new();
    }
    let mut buf = vec![' '; width];
    let n = labels.len();
    for (i, label) in labels.iter().enumerate() {
        let chars: Vec<char> = label.chars().collect();
        let pos = if n == 1 {
            0
        } else if i == n - 1 {
            width.saturating_sub(chars.len())
        } else {
            ((i * width.saturating_sub(chars.len())) / (n - 1))
                .min(width.saturating_sub(chars.len()))
        };
        for (j, ch) in chars.into_iter().enumerate() {
            if pos + j < width {
                buf[pos + j] = ch;
            }
        }
    }
    buf.into_iter().collect()
}

pub(crate) use axis_labels as axis_labels_pub;

fn velocity_bar_slot(area: Rect, app: &App, col: u16, row: u16) -> Option<usize> {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    let chart_h = inner.height.saturating_sub(2).max(1);
    if inner.height < 3
        || inner.width < 20
        || !rect_contains(Rect::new(inner.x, inner.y, inner.width, chart_h), col, row)
    {
        return None;
    }
    let count = match app.velocity_mode {
        VelocityMode::Today => {
            let has_data = app.bento.today_hourly_tokens.iter().any(|&t| t > 0)
                || app.bento.today_hourly_cost.iter().any(|&c| c > 0.0);
            if !has_data {
                return None;
            }
            24
        }
        VelocityMode::Daily14d => {
            if app.bento.daily_trend.iter().all(|d| d.tokens == 0) {
                return None;
            }
            app.bento.daily_trend.len()
        }
    };
    let rel_x = usize::from(col - inner.x);
    vertical_bar_slot_at(usize::from(inner.width), count, rel_x)
}

/// Resolve a left click inside the Velocity tile (`Today`, `14d Trend`, `[↗]`, or a chart bar).
#[must_use]
pub(crate) fn velocity_hit(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    if row == area.y {
        let title_area = block_top_title_area(area);
        if area.width >= 26
            && velocity_expand_builder()
                .hit_at(title_area, Alignment::Right, col, row)
                .is_some()
        {
            let mode = match app.velocity_mode {
                VelocityMode::Today => SpikeViewMode::HourlyToday,
                VelocityMode::Daily14d => SpikeViewMode::Daily14d,
            };
            return Some(BentoClick::OpenSpikeChart {
                mode,
                pinned_bucket: None,
            });
        }
        if let Some(VelocityHeaderAction::Mode(mode)) =
            velocity_tabs_builder(app).hit_at(title_area, Alignment::Left, col, row)
        {
            return Some(BentoClick::SetVelocityMode(mode));
        }
        return None;
    }
    if let Some(slot) = velocity_bar_slot(area, app, col, row) {
        return match app.velocity_mode {
            VelocityMode::Daily14d => app
                .bento
                .daily_trend
                .get(slot)
                .map(|p| BentoClick::SelectDate(p.date)),
            VelocityMode::Today => Some(BentoClick::OpenSpikeChart {
                mode: SpikeViewMode::HourlyToday,
                pinned_bucket: Some(slot),
            }),
        };
    }
    None
}

/// Resolve pointer hover inside the Velocity tile.
#[must_use]
pub(crate) fn velocity_hover(area: Rect, app: &App, col: u16, row: u16) -> Option<HoverTarget> {
    if !rect_contains(area, col, row) {
        return None;
    }
    if row == area.y {
        let title_area = block_top_title_area(area);
        if area.width >= 26
            && velocity_expand_builder()
                .hit_at(title_area, Alignment::Right, col, row)
                .is_some()
        {
            return Some(HoverTarget::VelocityExpand);
        }
        if let Some(VelocityHeaderAction::Mode(mode)) =
            velocity_tabs_builder(app).hit_at(title_area, Alignment::Left, col, row)
        {
            return Some(HoverTarget::VelocityTab(mode));
        }
        return Some(HoverTarget::Tile(BentoTileId::Velocity));
    }
    if let Some(slot) = velocity_bar_slot(area, app, col, row) {
        return Some(HoverTarget::VelocityBar(slot));
    }
    Some(HoverTarget::Tile(BentoTileId::Velocity))
}

// ── Bottom-Right Tile: Top Sessions / Mini Heatmap / 24×7 Rhythm ──────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BottomRightHeaderAction {
    Mode(BottomRightMode),
    Expand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BottomRightFooterAction {
    ShowSessions,
    OpenFullscreen(FullscreenView),
}

#[must_use]
fn effective_bottom_right_mode(
    mode: BottomRightMode,
    inline_profile_visible: bool,
) -> BottomRightMode {
    if inline_profile_visible && mode == BottomRightMode::Rhythm24x7 {
        BottomRightMode::Heatmap
    } else {
        mode
    }
}

fn bottom_right_tabs_builder(
    effective_mode: BottomRightMode,
    inline_profile_visible: bool,
) -> LineBuilder<BottomRightHeaderAction> {
    let active_tab = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let inactive_tab = theme::text_dim();
    let style_for = |m: BottomRightMode| {
        if effective_mode == m {
            active_tab
        } else {
            inactive_tab
        }
    };
    let mut b = LineBuilder::new();
    b.push_raw(" ", inactive_tab);
    let sess_style = style_for(BottomRightMode::Sessions);
    b.push_action(
        "Top Sessions",
        sess_style,
        default_hover_style(sess_style),
        BottomRightHeaderAction::Mode(BottomRightMode::Sessions),
    );
    b.push_raw(" │ ", inactive_tab);
    let heat_style = style_for(BottomRightMode::Heatmap);
    b.push_action(
        "Heatmap",
        heat_style,
        default_hover_style(heat_style),
        BottomRightHeaderAction::Mode(BottomRightMode::Heatmap),
    );
    if !inline_profile_visible {
        b.push_raw(" │ ", inactive_tab);
        let rhythm_style = style_for(BottomRightMode::Rhythm24x7);
        b.push_action(
            "24×7",
            rhythm_style,
            default_hover_style(rhythm_style),
            BottomRightHeaderAction::Mode(BottomRightMode::Rhythm24x7),
        );
    }
    b.push_raw(" ", inactive_tab);
    b
}

fn bottom_right_expand_builder(
    effective_mode: BottomRightMode,
    tile_width: u16,
    tabs_width: usize,
) -> Option<LineBuilder<BottomRightHeaderAction>> {
    let dim = theme::text_dim();
    let full_label = match effective_mode {
        BottomRightMode::Sessions => "[All ↗]",
        BottomRightMode::Heatmap | BottomRightMode::Rhythm24x7 => "[Full ↗]",
    };
    let full_need = tabs_width + full_label.chars().count() + 5;
    let short_need = tabs_width + 7;
    if usize::from(tile_width) < short_need {
        return None;
    }
    let label = if usize::from(tile_width) >= full_need {
        full_label
    } else {
        "[↗]"
    };
    let mut b = LineBuilder::new();
    b.push_raw(" ", dim);
    b.push_action(
        label,
        dim,
        default_hover_style(dim),
        BottomRightHeaderAction::Expand,
    );
    b.push_raw(" ", dim);
    Some(b)
}

/// Render the bottom-right interactive tile (`[Top Sessions] │ [Heatmap] │ [24×7]`).
#[cfg(test)]
pub fn render_bottom_right(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    render_bottom_right_with_options(frame, area, app, hovered, false);
}

/// Render the bottom-right interactive tile, suppressing duplicate `24×7` content when
/// the inline `24×7 Activity Profile` Bento tile is already displayed.
pub fn render_bottom_right_with_options(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    hovered: bool,
    inline_profile_visible: bool,
) {
    let effective_mode = effective_bottom_right_mode(app.bottom_right_mode, inline_profile_visible);
    let hovered_hdr = match app.hovered {
        Some(HoverTarget::BottomRightTab(mode)) => Some(BottomRightHeaderAction::Mode(mode)),
        Some(HoverTarget::BottomRightExpandHeader) => Some(BottomRightHeaderAction::Expand),
        _ => None,
    };

    let tabs = bottom_right_tabs_builder(effective_mode, inline_profile_visible);
    let tabs_w = tabs.width();
    let title = tabs.into_line(hovered_hdr.as_ref(), Alignment::Left);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style(hovered))
        .title(title)
        .style(theme::text());
    if let Some(expand_b) = bottom_right_expand_builder(effective_mode, area.width, tabs_w) {
        block = block.title_top(expand_b.into_line(hovered_hdr.as_ref(), Alignment::Right));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 2 || inner.width < 20 {
        return;
    }

    match effective_mode {
        BottomRightMode::Sessions => render_top_sessions(frame, inner, app),
        BottomRightMode::Heatmap => render_mini_heatmap(frame, inner, app),
        BottomRightMode::Rhythm24x7 => render_mini_rhythm(frame, inner, app),
    }
}

fn top_sessions_shown(total_sessions: usize, inner_height: u16) -> usize {
    let max_rows = if inner_height >= 6 {
        usize::from(inner_height.saturating_sub(1))
    } else {
        usize::from(inner_height)
    };
    total_sessions.min(max_rows)
}

fn top_sessions_footer_builder(
    total_sessions: usize,
    total_height: u16,
) -> Option<LineBuilder<BottomRightFooterAction>> {
    if total_sessions == 0 || total_height < 2 {
        return None;
    }
    let shown = top_sessions_shown(total_sessions, total_height);
    if shown >= usize::from(total_height) {
        return None;
    }
    let dim = theme::text_dim();
    let pill = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let mut b = LineBuilder::new();
    b.push_raw("Open full Sessions tab ", dim);
    b.push_action(
        "[View all →]",
        pill,
        default_hover_style(pill),
        BottomRightFooterAction::ShowSessions,
    );
    Some(b)
}

struct TopSessionRowLayout {
    total_w: usize,
    model_w: usize,
    client_w: usize,
    cache_w: usize,
    val_w: usize,
    bar_w: usize,
}

fn render_top_session_row(
    idx: usize,
    s: &SessionSummary,
    no_cost: bool,
    max_metric: f64,
    hovered: bool,
    l: &TopSessionRowLayout,
) -> Line<'static> {
    let model = truncate_str(&s.dominant_model, l.model_w);
    let client = truncate_str(&s.client, l.client_w);
    let cache = format_cache_hit(s.input_tokens, s.cache_read_tokens, s.cache_creation_tokens);
    let val = if no_cost {
        format_tokens_short(s.total_tokens)
    } else {
        format_cost(s.cost)
    };
    let metric = if no_cost {
        s.total_tokens as f64
    } else {
        s.cost
    };
    let row_bg = if hovered {
        theme::surface_hover()
    } else {
        theme::bg()
    };
    let mut spans = vec![
        Span::styled(
            format!("#{:<2} ", idx + 1),
            Style::default().fg(theme::dim()).bg(row_bg),
        ),
        Span::styled(
            format!("{:<width$}", model, width = l.model_w),
            Style::default().fg(theme::fg()).bg(row_bg),
        ),
    ];
    if l.client_w > 0 {
        spans.push(Span::styled(
            format!(" {:<width$}", client, width = l.client_w),
            Style::default().fg(theme::dim()).bg(row_bg),
        ));
    }
    spans.push(Span::styled(
        format!(" {:>width$}", cache, width = l.cache_w),
        Style::default().fg(theme::dim()).bg(row_bg),
    ));
    spans.push(Span::styled(
        format!(" {:>width$}", val, width = l.val_w),
        Style::default()
            .fg(theme::fg())
            .bg(row_bg)
            .add_modifier(Modifier::BOLD),
    ));
    if l.bar_w > 0 {
        let filled = if max_metric > 0.0 {
            ((metric / max_metric) * (l.bar_w as f64)).round() as usize
        } else {
            0
        };
        let filled = filled.min(l.bar_w);
        spans.push(Span::styled(
            " ",
            Style::default().fg(theme::dim()).bg(row_bg),
        ));
        spans.push(Span::styled(
            "▓".repeat(filled),
            Style::default().fg(theme::accent()).bg(row_bg),
        ));
        spans.push(Span::styled(
            "░".repeat(l.bar_w - filled),
            Style::default().fg(theme::empty_cell_color()).bg(row_bg),
        ));
    }
    let used_w: usize = spans.iter().map(Span::width).sum();
    if l.total_w > used_w {
        spans.push(Span::styled(
            " ".repeat(l.total_w - used_w),
            Style::default().bg(row_bg),
        ));
    }
    Line::from(spans)
}

fn render_top_sessions(frame: &mut Frame, inner: Rect, app: &App) {
    let sessions = &app.bento.top_sessions;
    if sessions.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No sessions in selected scope",
                theme::text_dim(),
            ))),
            inner,
        );
        return;
    }

    let max_metric = sessions
        .iter()
        .map(|s| {
            if app.no_cost {
                s.total_tokens as f64
            } else {
                s.cost
            }
        })
        .fold(0.0_f64, f64::max);
    let total_w = usize::from(inner.width);
    let val_w = 8_usize;
    let bar_w = if total_w >= 54 { 6 } else { 0 };
    let client_w = if total_w >= 46 { 11 } else { 0 };
    let cache_w = 5_usize;
    let row_layout = TopSessionRowLayout {
        total_w,
        model_w: total_w
            .saturating_sub(4 + client_w + cache_w + val_w + bar_w + 4)
            .max(10),
        client_w,
        cache_w,
        val_w,
        bar_w,
    };
    let hovered_idx = match app.hovered {
        Some(HoverTarget::BottomRightSession(idx)) => Some(idx),
        _ => None,
    };

    let shown = top_sessions_shown(sessions.len(), inner.height);
    let scroll = app
        .top_sessions_scroll
        .min(sessions.len().saturating_sub(shown));
    let mut lines: Vec<Line> = sessions
        .iter()
        .enumerate()
        .skip(scroll)
        .take(shown)
        .map(|(idx, s)| {
            render_top_session_row(
                idx,
                s,
                app.no_cost,
                max_metric,
                hovered_idx == Some(idx),
                &row_layout,
            )
        })
        .collect();

    if let Some(footer_b) = top_sessions_footer_builder(sessions.len(), inner.height) {
        while lines.len() + 1 < usize::from(inner.height) {
            lines.push(Line::default());
        }
        let hovered_footer = match app.hovered {
            Some(HoverTarget::BottomRightExpandFooter) => {
                Some(BottomRightFooterAction::ShowSessions)
            }
            _ => None,
        };
        lines.push(footer_b.into_line(hovered_footer.as_ref(), Alignment::Left));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg_attr(not(test), allow(dead_code))]
struct MiniHeatmapGrid {
    weeks: usize,
    rows: Vec<Vec<Option<(NaiveDate, u64)>>>,
}

#[cfg_attr(not(test), allow(dead_code))]
fn mini_heatmap_grid(points: &[(NaiveDate, u64)], inner_width: u16) -> MiniHeatmapGrid {
    let label_w = 4_usize;
    let max_weeks = usize::from(inner_width).saturating_sub(label_w) / 2;
    let weeks = max_weeks.clamp(4, 16);

    let mut rows = vec![vec![None; weeks]; 7];
    if let Some(&(last_date, _)) = points.last() {
        let today_wd = last_date.weekday().num_days_from_monday() as usize;
        let max_days = (weeks - 1) * 7 + today_wd + 1;
        let slice = &points[points.len().saturating_sub(max_days)..];
        let last_slot = (weeks - 1) * 7 + today_wd;
        for (i, &(cell_date, tok)) in slice.iter().enumerate() {
            let rev = slice.len() - 1 - i;
            if let Some(slot) = last_slot.checked_sub(rev) {
                let w = slot / 7;
                let d = slot % 7;
                if w < weeks {
                    rows[d][w] = Some((cell_date, tok));
                }
            }
        }
    }
    MiniHeatmapGrid { weeks, rows }
}

fn bento_today(app: &App) -> NaiveDate {
    if let Some(&(date, _)) = app.bento.mini_heatmap.last() {
        return date;
    }
    timestamp::today_in(app.config.timezone)
}

fn mini_heatmap_days(app: &App) -> &[HeatmapDay] {
    if app.heatmap_data.is_empty() {
        &app.bento.mini_heatmap_days
    } else {
        &app.heatmap_data
    }
}

fn mini_heatmap_window(today: NaiveDate, inner_width: u16) -> (usize, NaiveDate) {
    let label_w = 4_usize;
    let max_weeks = usize::from(inner_width).saturating_sub(label_w) / 2;
    let weeks = max_weeks.clamp(4, 16);
    let current_monday = today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
    let display_start = current_monday - Duration::weeks(i64::try_from(weeks - 1).unwrap_or(0));
    (weeks, display_start)
}

fn mini_heatmap_footer_builder(
    weeks: usize,
    active_days: usize,
    hovered_cell_day: Option<(NaiveDate, Option<&HeatmapDay>)>,
    no_cost: bool,
) -> LineBuilder<BottomRightFooterAction> {
    let dim = theme::text_dim();
    let pill = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let mut b = LineBuilder::new();
    if let Some((date, day_opt)) = hovered_cell_day {
        let detail = match day_opt.filter(|d| d.total_tokens > 0) {
            Some(day) => {
                if no_cost {
                    format!(
                        "{} · {} tok",
                        date.format("%b %d"),
                        format_tokens_short(day.total_tokens)
                    )
                } else {
                    format!(
                        "{} · {} ({} tok)",
                        date.format("%b %d"),
                        format_cost(day.total_cost),
                        format_tokens_short(day.total_tokens)
                    )
                }
            }
            None => format!("{} · no activity", date.format("%b %d")),
        };
        b.push_raw(detail, theme::text());
    } else {
        b.push_raw(format!("Last {weeks}w · "), dim);
        b.push_raw(format!("{active_days} active days"), theme::text_bold());
    }
    b.push_raw("  ", dim);
    b.push_action(
        "[Full ↗]",
        pill,
        default_hover_style(pill),
        BottomRightFooterAction::OpenFullscreen(FullscreenView::Heatmap),
    );
    b
}

fn render_mini_heatmap(frame: &mut Frame, inner: Rect, app: &App) {
    let today = bento_today(app);
    let days = mini_heatmap_days(app);
    let (weeks, display_start) = mini_heatmap_window(today, inner.width);
    let day_map: HashMap<NaiveDate, &HeatmapDay> = days.iter().map(|d| (d.date, d)).collect();
    let max_tok = days
        .iter()
        .filter(|d| d.date >= display_start && d.date <= today)
        .map(|d| d.total_tokens)
        .max()
        .unwrap_or(0);
    let active_days = days
        .iter()
        .filter(|d| d.date >= display_start && d.date <= today && d.total_tokens > 0)
        .count();
    let selected_date = app
        .custom_range
        .as_ref()
        .filter(|r| !r.all_time && r.since == r.until)
        .map(|r| r.since);
    let hovered_cell = match app.hovered {
        Some(HoverTarget::MiniHeatmapCell(d, w)) => Some((d, w)),
        _ => None,
    };

    let day_labels = ["Mon", "   ", "Wed", "   ", "Fri", "   ", "Sun"];
    let max_rows = usize::from(inner.height);
    let mut lines: Vec<Line> = Vec::with_capacity(max_rows);
    for (d, label) in day_labels.iter().enumerate().take(max_rows.min(7)) {
        let mut spans = Vec::with_capacity(weeks + 1);
        spans.push(Span::styled(format!("{label} "), theme::text_dim()));
        for w in 0..weeks {
            let cell_date = display_start
                + Duration::weeks(i64::try_from(w).unwrap_or(0))
                + Duration::days(d as i64);
            spans.push(render_cell_span_interactive(
                cell_date,
                today,
                selected_date,
                hovered_cell == Some((d, w)),
                day_map.get(&cell_date).copied(),
                max_tok,
                2,
            ));
        }
        lines.push(Line::from(spans));
    }
    if max_rows >= 8 {
        while lines.len() + 1 < max_rows {
            lines.push(Line::default());
        }
        let hovered_cell_day = hovered_cell.and_then(|(d, w)| {
            let cell_date = display_start
                + Duration::weeks(i64::try_from(w).unwrap_or(0))
                + Duration::days(d as i64);
            (cell_date <= today).then(|| (cell_date, day_map.get(&cell_date).copied()))
        });
        let hovered_footer = match app.hovered {
            Some(HoverTarget::BottomRightExpandFooter) => Some(
                BottomRightFooterAction::OpenFullscreen(FullscreenView::Heatmap),
            ),
            _ => None,
        };
        let footer_b =
            mini_heatmap_footer_builder(weeks, active_days, hovered_cell_day, app.no_cost);
        lines.push(footer_b.into_line(hovered_footer.as_ref(), Alignment::Left));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn mini_rhythm_footer_builder(
    peak_hour: Option<u8>,
    weekday_share_pct: f64,
    hovered_cell: Option<(usize, usize, u64)>,
) -> LineBuilder<BottomRightFooterAction> {
    let dim = theme::text_dim();
    let pill = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let mut b = LineBuilder::new();
    if let Some((day_idx, hour_idx, tok)) = hovered_cell {
        let day_lbl = WEEKDAY_LABELS.get(day_idx).copied().unwrap_or("Day");
        b.push_raw(format!("{day_lbl} {hour_idx:02}:00 · "), theme::text_dim());
        b.push_raw(
            format!("{} tok  ", format_tokens_short(tok)),
            theme::text_bold(),
        );
    } else {
        let peak = peak_hour.map_or_else(|| "—".to_string(), |h| format!("{h:02}:00"));
        b.push_raw("00..23 · Peak ", dim);
        b.push_raw(peak, theme::text_bold());
        b.push_raw(format!(" · Wkday {weekday_share_pct:.0}%  "), dim);
    }
    b.push_action(
        "[Full ↗]",
        pill,
        default_hover_style(pill),
        BottomRightFooterAction::OpenFullscreen(FullscreenView::ActivityProfile),
    );
    b
}

fn render_mini_rhythm(frame: &mut Frame, inner: Rect, app: &App) {
    let (matrix, peak_hour, weekday_share_pct) = match app.activity_profile.as_ref() {
        Some(p) => (&p.matrix, p.peak_hour, p.weekday_share_pct),
        None => (
            &app.bento.rhythm_matrix,
            app.bento.peak_hour,
            app.bento.weekday_share_pct,
        ),
    };
    let max_cell = matrix
        .iter()
        .flat_map(|r| r.iter())
        .copied()
        .max()
        .unwrap_or(0);
    let cell_w: u16 = if usize::from(inner.width) >= 54 { 2 } else { 1 };
    let max_rows = usize::from(inner.height);
    let hovered_cell = match app.hovered {
        Some(HoverTarget::MiniRhythmCell(d, h)) if d < 7 && h < 24 => Some((d, h)),
        _ => None,
    };

    let mut lines: Vec<Line> = Vec::with_capacity(max_rows);
    for (d, label) in WEEKDAY_LABELS.iter().enumerate().take(max_rows.min(7)) {
        let mut spans = Vec::with_capacity(25);
        spans.push(Span::styled(
            format!("{label} "),
            if d >= 5 {
                Style::default().fg(theme::accent_dim()).bg(theme::bg())
            } else {
                theme::text_dim()
            },
        ));
        for (h, &cell) in matrix[d].iter().enumerate() {
            let lvl = intensity_level(cell, max_cell);
            let (glyph, color) = level_glyph_and_color(lvl, cell_w);
            let style = if hovered_cell == Some((d, h)) {
                Style::default()
                    .fg(theme::fg_bright())
                    .bg(theme::surface_hover())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(color).bg(theme::bg())
            };
            spans.push(Span::styled(glyph, style));
        }
        lines.push(Line::from(spans));
    }
    if max_rows >= 8 {
        while lines.len() + 1 < max_rows {
            lines.push(Line::default());
        }
        let hovered_footer = match app.hovered {
            Some(HoverTarget::BottomRightExpandFooter) => Some(
                BottomRightFooterAction::OpenFullscreen(FullscreenView::ActivityProfile),
            ),
            _ => None,
        };
        let hovered_detail = hovered_cell.map(|(d, h)| (d, h, matrix[d][h]));
        let footer_b = mini_rhythm_footer_builder(peak_hour, weekday_share_pct, hovered_detail);
        lines.push(footer_b.into_line(hovered_footer.as_ref(), Alignment::Left));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn bottom_right_footer_hit(
    inner: Rect,
    app: &App,
    effective_mode: BottomRightMode,
    col: u16,
    row: u16,
) -> Option<BottomRightFooterAction> {
    if inner.height < 2 {
        return None;
    }
    let footer_row = inner.y + inner.height - 1;
    if row != footer_row {
        return None;
    }
    let footer_rect = Rect::new(inner.x, footer_row, inner.width, 1);
    match effective_mode {
        BottomRightMode::Sessions => {
            let builder = top_sessions_footer_builder(app.bento.top_sessions.len(), inner.height)?;
            builder.hit_at(footer_rect, Alignment::Left, col, row)
        }
        BottomRightMode::Heatmap => {
            if inner.height < 8 {
                return None;
            }
            let today = bento_today(app);
            let days = mini_heatmap_days(app);
            let (weeks, display_start) = mini_heatmap_window(today, inner.width);
            let active_days = days
                .iter()
                .filter(|d| d.date >= display_start && d.date <= today && d.total_tokens > 0)
                .count();
            mini_heatmap_footer_builder(weeks, active_days, None, app.no_cost).hit_at(
                footer_rect,
                Alignment::Left,
                col,
                row,
            )
        }
        BottomRightMode::Rhythm24x7 => {
            if inner.height < 8 {
                return None;
            }
            let (peak_hour, weekday_share_pct) = match app.activity_profile.as_ref() {
                Some(p) => (p.peak_hour, p.weekday_share_pct),
                None => (app.bento.peak_hour, app.bento.weekday_share_pct),
            };
            mini_rhythm_footer_builder(peak_hour, weekday_share_pct, None).hit_at(
                footer_rect,
                Alignment::Left,
                col,
                row,
            )
        }
    }
}

/// Resolve a left click inside the bottom-right tile (tabs, expand pills, session rows, or grid cells).
#[cfg(test)]
#[must_use]
pub(crate) fn bottom_right_hit(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    bottom_right_hit_with_options(area, app, col, row, false)
}

/// Resolve a left click inside the bottom-right tile with awareness of inline 24×7 profile visibility.
#[must_use]
pub(crate) fn bottom_right_hit_with_options(
    area: Rect,
    app: &App,
    col: u16,
    row: u16,
    inline_profile_visible: bool,
) -> Option<BentoClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    let effective_mode = effective_bottom_right_mode(app.bottom_right_mode, inline_profile_visible);
    if row == area.y {
        let title_area = block_top_title_area(area);
        let tabs = bottom_right_tabs_builder(effective_mode, inline_profile_visible);
        if let Some(expand_b) =
            bottom_right_expand_builder(effective_mode, area.width, tabs.width())
        {
            if expand_b
                .hit_at(title_area, Alignment::Right, col, row)
                .is_some()
            {
                return Some(match effective_mode {
                    BottomRightMode::Sessions => BentoClick::ShowSessionsView,
                    BottomRightMode::Heatmap => BentoClick::OpenFullscreen(FullscreenView::Heatmap),
                    BottomRightMode::Rhythm24x7 => {
                        BentoClick::OpenFullscreen(FullscreenView::ActivityProfile)
                    }
                });
            }
        }
        if let Some(BottomRightHeaderAction::Mode(mode)) =
            tabs.hit_at(title_area, Alignment::Left, col, row)
        {
            return Some(BentoClick::SetBottomRightMode(mode));
        }
        return None;
    }

    let inner = Block::default().borders(Borders::ALL).inner(area);
    if !rect_contains(inner, col, row) || inner.height < 2 || inner.width < 20 {
        return None;
    }
    if let Some(footer_act) = bottom_right_footer_hit(inner, app, effective_mode, col, row) {
        return Some(match footer_act {
            BottomRightFooterAction::ShowSessions => BentoClick::ShowSessionsView,
            BottomRightFooterAction::OpenFullscreen(view) => BentoClick::OpenFullscreen(view),
        });
    }

    match effective_mode {
        BottomRightMode::Sessions => {
            let shown = top_sessions_shown(app.bento.top_sessions.len(), inner.height);
            let scroll = app
                .top_sessions_scroll
                .min(app.bento.top_sessions.len().saturating_sub(shown));
            let vis_idx = usize::from(row - inner.y);
            if vis_idx < shown {
                return Some(BentoClick::OpenSession(scroll.saturating_add(vis_idx)));
            }
        }
        BottomRightMode::Heatmap => {
            let d = usize::from(row - inner.y);
            let rel_x = usize::from(col - inner.x);
            if d < 7 && rel_x >= 4 {
                let today = bento_today(app);
                let w = (rel_x - 4) / 2;
                let (weeks, display_start) = mini_heatmap_window(today, inner.width);
                if w < weeks {
                    let cell_date = display_start
                        + Duration::weeks(i64::try_from(w).unwrap_or(0))
                        + Duration::days(d as i64);
                    if cell_date <= today {
                        return Some(BentoClick::SelectDate(cell_date));
                    }
                }
            }
        }
        BottomRightMode::Rhythm24x7 => {
            let d = usize::from(row - inner.y);
            let rel_x = usize::from(col - inner.x);
            let cell_w = if usize::from(inner.width) >= 54 { 2 } else { 1 };
            if d < 7 && rel_x >= 4 {
                let h = (rel_x - 4) / cell_w;
                if h < 24 {
                    return Some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile));
                }
            }
        }
    }
    None
}

/// Resolve pointer hover inside the bottom-right tile.
#[must_use]
pub(crate) fn bottom_right_hover_with_options(
    area: Rect,
    app: &App,
    col: u16,
    row: u16,
    inline_profile_visible: bool,
) -> Option<HoverTarget> {
    if !rect_contains(area, col, row) {
        return None;
    }
    let effective_mode = effective_bottom_right_mode(app.bottom_right_mode, inline_profile_visible);
    if row == area.y {
        let title_area = block_top_title_area(area);
        let tabs = bottom_right_tabs_builder(effective_mode, inline_profile_visible);
        if let Some(expand_b) =
            bottom_right_expand_builder(effective_mode, area.width, tabs.width())
        {
            if expand_b
                .hit_at(title_area, Alignment::Right, col, row)
                .is_some()
            {
                return Some(HoverTarget::BottomRightExpandHeader);
            }
        }
        if let Some(BottomRightHeaderAction::Mode(mode)) =
            tabs.hit_at(title_area, Alignment::Left, col, row)
        {
            return Some(HoverTarget::BottomRightTab(mode));
        }
        return Some(HoverTarget::Tile(BentoTileId::BottomRight));
    }

    let inner = Block::default().borders(Borders::ALL).inner(area);
    if rect_contains(inner, col, row) && inner.height >= 2 && inner.width >= 20 {
        if bottom_right_footer_hit(inner, app, effective_mode, col, row).is_some() {
            return Some(HoverTarget::BottomRightExpandFooter);
        }
        match effective_mode {
            BottomRightMode::Sessions => {
                let shown = top_sessions_shown(app.bento.top_sessions.len(), inner.height);
                let scroll = app
                    .top_sessions_scroll
                    .min(app.bento.top_sessions.len().saturating_sub(shown));
                let vis_idx = usize::from(row - inner.y);
                if vis_idx < shown {
                    return Some(HoverTarget::BottomRightSession(
                        scroll.saturating_add(vis_idx),
                    ));
                }
            }
            BottomRightMode::Heatmap => {
                let d = usize::from(row - inner.y);
                let rel_x = usize::from(col - inner.x);
                if d < 7 && rel_x >= 4 {
                    let today = bento_today(app);
                    let w = (rel_x - 4) / 2;
                    let (weeks, display_start) = mini_heatmap_window(today, inner.width);
                    if w < weeks {
                        let cell_date = display_start
                            + Duration::weeks(i64::try_from(w).unwrap_or(0))
                            + Duration::days(d as i64);
                        if cell_date <= today {
                            return Some(HoverTarget::MiniHeatmapCell(d, w));
                        }
                    }
                }
            }
            BottomRightMode::Rhythm24x7 => {
                let d = usize::from(row - inner.y);
                let rel_x = usize::from(col - inner.x);
                let cell_w = if usize::from(inner.width) >= 54 { 2 } else { 1 };
                if d < 7 && rel_x >= 4 {
                    let h = (rel_x - 4) / cell_w;
                    if h < 24 {
                        return Some(HoverTarget::MiniRhythmCell(d, h));
                    }
                }
            }
        }
    }
    Some(HoverTarget::Tile(BentoTileId::BottomRight))
}

// ── Inline 24×7 Activity Profile Tile ─────────────────────────────────────

struct InlineProfileSnapshot<'a> {
    matrix: &'a [[u64; 24]; 7],
    peak_hour: Option<u8>,
    weekday_share_pct: f64,
    weekend_share_pct: f64,
    session_count: usize,
    median_requests: f64,
    p90_requests: f64,
    median_cost: f64,
    p90_cost: f64,
    avg_tokens: u64,
    active_streak_days: u32,
    top_apis: Vec<(String, f64)>,
}

fn inline_profile_snapshot(app: &App) -> InlineProfileSnapshot<'_> {
    if let Some(profile) = app.activity_profile.as_ref() {
        let top_apis = profile
            .providers
            .iter()
            .take(6)
            .map(|p| (p.name.clone(), p.share_pct))
            .collect();
        return InlineProfileSnapshot {
            matrix: &profile.matrix,
            peak_hour: profile.peak_hour,
            weekday_share_pct: profile.weekday_share_pct,
            weekend_share_pct: profile.weekend_share_pct,
            session_count: profile.session_shape.session_count,
            median_requests: profile.session_shape.median_requests,
            p90_requests: profile.session_shape.p90_requests,
            median_cost: profile.session_shape.median_cost,
            p90_cost: profile.session_shape.p90_cost,
            avg_tokens: profile.session_shape.avg_tokens,
            active_streak_days: app.bento.active_streak_days,
            top_apis,
        };
    }

    let weekend_share_pct = if app.bento.peak_hour.is_some() {
        (100.0 - app.bento.weekday_share_pct).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let top_apis = app
        .bento
        .api_providers
        .iter()
        .take(6)
        .map(|p| (p.label.clone(), p.share_pct))
        .collect();
    InlineProfileSnapshot {
        matrix: &app.bento.rhythm_matrix,
        peak_hour: app.bento.peak_hour,
        weekday_share_pct: app.bento.weekday_share_pct,
        weekend_share_pct,
        session_count: app.bento.session_count,
        median_requests: app.bento.median_session_requests,
        p90_requests: app.bento.p90_session_requests,
        median_cost: app.bento.median_session_cost,
        p90_cost: app.bento.p90_session_cost,
        avg_tokens: app.bento.avg_session_tokens,
        active_streak_days: app.bento.active_streak_days,
        top_apis,
    }
}

fn profile_controls_builder() -> LineBuilder<ProfileControl> {
    let dim = theme::text_dim();
    let mut b = LineBuilder::new();
    b.push_raw(" ", dim);
    b.push_action("[×]", dim, default_hover_style(dim), ProfileControl::Close);
    b.push_raw(" ", dim);
    b.push_action("[↗]", dim, default_hover_style(dim), ProfileControl::Expand);
    b.push_raw(" ", dim);
    b
}

struct InlineProfileSections {
    matrix: Rect,
    div1: Option<Rect>,
    stats: Option<Rect>,
    div2: Option<Rect>,
    api: Option<Rect>,
    wide_cells: bool,
    show_top_api_line: bool,
}

fn inline_profile_sections(area: Rect) -> Option<InlineProfileSections> {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if inner.height < 7 || inner.width < 28 {
        return None;
    }
    if inner.width >= 118 {
        let [matrix, div1, stats, div2, api] = Layout::horizontal([
            Constraint::Length(53),
            Constraint::Length(2),
            Constraint::Length(34),
            Constraint::Length(2),
            Constraint::Min(24),
        ])
        .areas(inner);
        Some(InlineProfileSections {
            matrix,
            div1: Some(div1),
            stats: Some(stats),
            div2: Some(div2),
            api: Some(api),
            wide_cells: true,
            show_top_api_line: false,
        })
    } else if inner.width >= 88 {
        let [matrix, div1, stats] = Layout::horizontal([
            Constraint::Length(53),
            Constraint::Length(2),
            Constraint::Min(28),
        ])
        .areas(inner);
        Some(InlineProfileSections {
            matrix,
            div1: Some(div1),
            stats: Some(stats),
            div2: None,
            api: None,
            wide_cells: true,
            show_top_api_line: true,
        })
    } else if inner.width >= 56 {
        let [matrix, div1, stats] = Layout::horizontal([
            Constraint::Length(29),
            Constraint::Length(2),
            Constraint::Min(24),
        ])
        .areas(inner);
        Some(InlineProfileSections {
            matrix,
            div1: Some(div1),
            stats: Some(stats),
            div2: None,
            api: None,
            wide_cells: false,
            show_top_api_line: true,
        })
    } else {
        Some(InlineProfileSections {
            matrix: inner,
            div1: None,
            stats: None,
            div2: None,
            api: None,
            wide_cells: false,
            show_top_api_line: false,
        })
    }
}

fn inline_profile_matrix_cell(
    matrix_area: Rect,
    wide_cells: bool,
    col: u16,
    row: u16,
) -> Option<(usize, usize)> {
    if !rect_contains(matrix_area, col, row) {
        return None;
    }
    let grid_top = if matrix_area.height >= 8 {
        matrix_area.y.saturating_add(1)
    } else {
        matrix_area.y
    };
    let grid_left = matrix_area.x.saturating_add(4);
    let cell_w: u16 = if wide_cells { 2 } else { 1 };
    if row >= grid_top && row < grid_top.saturating_add(7) && col >= grid_left {
        let h = usize::from((col - grid_left) / cell_w);
        if h < 24 {
            return Some((usize::from(row - grid_top), h));
        }
    }
    None
}

/// Render the toggleable inline 24×7 Activity Profile & Session Shape Bento tile.
pub fn render_inline_profile(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    let hovered_ctrl = match app.hovered {
        Some(HoverTarget::ProfileControl(ctrl)) => Some(ctrl),
        _ => None,
    };
    let hovered_api = match app.hovered {
        Some(HoverTarget::ProfileApiRow(idx)) => Some(idx),
        _ => None,
    };
    let hovered_cell = match app.hovered {
        Some(HoverTarget::ProfileMatrixCell(d, h)) if d < 7 && h < 24 => Some((d, h)),
        _ => None,
    };
    let stats_hovered = matches!(app.hovered, Some(HoverTarget::ProfileStats));

    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style(hovered))
        .title(Span::styled(" 24×7 Profile ", theme::header()))
        .style(theme::text());
    if area.width >= 36 {
        block = block.title_top(
            profile_controls_builder().into_line(hovered_ctrl.as_ref(), Alignment::Right),
        );
    }
    frame.render_widget(block, area);

    let Some(sections) = inline_profile_sections(area) else {
        return;
    };

    let snap = inline_profile_snapshot(app);
    render_inline_profile_matrix(
        frame,
        sections.matrix,
        &snap,
        sections.wide_cells,
        hovered_cell,
    );
    if let Some(div1) = sections.div1 {
        render_vertical_divider(frame, div1);
    }
    if let Some(stats_area) = sections.stats {
        render_inline_profile_stats(
            frame,
            stats_area,
            &snap,
            InlineProfileStatsOpts {
                no_cost: app.no_cost,
                include_top_api_line: sections.show_top_api_line,
                include_rhythm_line: sections.matrix.height < 9,
                hovered: stats_hovered,
            },
        );
    }
    if let Some(div2) = sections.div2 {
        render_vertical_divider(frame, div2);
    }
    if let Some(api_area) = sections.api {
        render_inline_profile_apis(
            frame,
            api_area,
            &snap,
            app.api_filter.as_deref(),
            hovered_api,
        );
    }
}

fn render_vertical_divider(frame: &mut Frame, area: Rect) {
    let lines: Vec<Line> = (0..area.height)
        .map(|_| Line::from(Span::styled("│", theme::border())))
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_inline_profile_matrix(
    frame: &mut Frame,
    area: Rect,
    snap: &InlineProfileSnapshot<'_>,
    wide_cells: bool,
    hovered_cell: Option<(usize, usize)>,
) {
    let max_cell = snap
        .matrix
        .iter()
        .flat_map(|r| r.iter())
        .copied()
        .max()
        .unwrap_or(0);
    let cell_w: u16 = if wide_cells { 2 } else { 1 };
    let max_rows = usize::from(area.height);
    let mut lines: Vec<Line> = Vec::with_capacity(max_rows);

    if max_rows >= 8 {
        lines.push(Line::from(vec![
            Span::raw("    "),
            Span::styled(build_hour_axis(cell_w), theme::text_dim()),
        ]));
    }

    for (d, label) in WEEKDAY_LABELS.iter().enumerate() {
        let mut spans = Vec::with_capacity(25);
        spans.push(Span::styled(
            format!("{label} "),
            if d >= 5 {
                Style::default().fg(theme::accent_dim()).bg(theme::bg())
            } else {
                theme::text_dim()
            },
        ));
        for (h, &cell) in snap.matrix[d].iter().enumerate() {
            let lvl = intensity_level(cell, max_cell);
            let (glyph, color) = level_glyph_and_color(lvl, cell_w);
            let style = if hovered_cell == Some((d, h)) {
                Style::default()
                    .fg(theme::fg_bright())
                    .bg(theme::surface_hover())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(color).bg(theme::bg())
            };
            spans.push(Span::styled(glyph, style));
        }
        lines.push(Line::from(spans));
    }

    if max_rows >= 9 {
        let legend = if let Some((d, h)) = hovered_cell {
            let day_lbl = WEEKDAY_LABELS.get(d).copied().unwrap_or("Day");
            vec![
                Span::styled(format!("{day_lbl} {h:02}:00 · "), theme::text_dim()),
                Span::styled(
                    format!("{} tok", format_tokens_short(snap.matrix[d][h])),
                    theme::text_bold(),
                ),
                Span::styled(" · click ↗", theme::text_dim()),
            ]
        } else {
            let peak = snap
                .peak_hour
                .map_or_else(|| "—".to_string(), |h| format!("{h:02}:00"));
            let mut spans = vec![
                Span::styled("Peak ", theme::text_dim()),
                Span::styled(peak, theme::text_bold()),
                Span::styled(
                    format!(" · Wkday {:.0}%", snap.weekday_share_pct),
                    theme::text_dim(),
                ),
            ];
            if wide_cells {
                spans.push(Span::styled(
                    format!("/{:.0}% · ", snap.weekend_share_pct),
                    theme::text_dim(),
                ));
                for lvl in 0..=4_u8 {
                    let (glyph, color) = level_glyph_and_color(lvl, 1);
                    spans.push(Span::styled(
                        glyph,
                        Style::default().fg(color).bg(theme::bg()),
                    ));
                }
            }
            spans
        };
        lines.push(Line::from(legend));
    }

    frame.render_widget(Paragraph::new(lines), area);
}

#[derive(Clone, Copy)]
struct InlineProfileStatsOpts {
    no_cost: bool,
    include_top_api_line: bool,
    include_rhythm_line: bool,
    hovered: bool,
}

fn append_inline_profile_session_rows(
    lines: &mut Vec<Line<'static>>,
    snap: &InlineProfileSnapshot<'_>,
    no_cost: bool,
) {
    if snap.session_count == 0 {
        lines.push(Line::from(Span::styled(
            "No sessions recorded",
            theme::text_dim(),
        )));
        return;
    }
    lines.push(Line::from(vec![
        Span::styled("Sessions  ", theme::text_dim()),
        Span::styled(format!("{}", snap.session_count), theme::text_bold()),
    ]));
    lines.push(Line::from(vec![
        Span::styled("Reqs      ", theme::text_dim()),
        Span::styled(
            format!(
                "p50 {:.1} · p90 {:.1}",
                snap.median_requests, snap.p90_requests
            ),
            theme::text(),
        ),
    ]));
    if !no_cost {
        lines.push(Line::from(vec![
            Span::styled("Cost      ", theme::text_dim()),
            Span::styled(
                format!(
                    "p50 {} · p90 {}",
                    format_cost(snap.median_cost),
                    format_cost(snap.p90_cost)
                ),
                theme::text(),
            ),
        ]));
    }
    lines.push(Line::from(vec![
        Span::styled("Avg/sess  ", theme::text_dim()),
        Span::styled(
            format!("{} tok", format_tokens_short(snap.avg_tokens)),
            theme::text(),
        ),
    ]));
}

fn render_inline_profile_stats(
    frame: &mut Frame,
    area: Rect,
    snap: &InlineProfileSnapshot<'_>,
    opts: InlineProfileStatsOpts,
) {
    let max_rows = usize::from(area.height);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(max_rows);
    let hdr_style = if opts.hovered {
        Style::default()
            .fg(theme::accent())
            .bg(theme::surface_hover())
            .add_modifier(Modifier::BOLD)
    } else {
        theme::header()
    };
    let hdr_title = if opts.hovered && area.width >= 20 {
        "Session Shape · ↗"
    } else {
        "Session Shape"
    };
    lines.push(Line::from(Span::styled(hdr_title, hdr_style)));
    append_inline_profile_session_rows(&mut lines, snap, opts.no_cost);

    if opts.include_rhythm_line && lines.len() < max_rows {
        let peak = snap
            .peak_hour
            .map_or_else(|| "—".to_string(), |h| format!("{h:02}:00"));
        let mut rhythm_spans = vec![
            Span::styled("Rhythm    ", theme::text_dim()),
            Span::styled(peak, theme::text_bold()),
            Span::styled(
                format!(" · {:.0}% wkday", snap.weekday_share_pct),
                theme::text_dim(),
            ),
        ];
        if area.width >= 30 && snap.weekend_share_pct > 0.0 {
            rhythm_spans.push(Span::styled(
                format!("/{:.0}%", snap.weekend_share_pct),
                theme::text_dim(),
            ));
        }
        lines.push(Line::from(rhythm_spans));
    }

    if lines.len() < max_rows && snap.active_streak_days > 0 {
        lines.push(Line::from(vec![
            Span::styled("Streak    ", theme::text_dim()),
            Span::styled(
                format!("{}d active", snap.active_streak_days),
                theme::text_bold(),
            ),
        ]));
    }

    if opts.include_top_api_line && lines.len() < max_rows && !snap.top_apis.is_empty() {
        let summary: String = snap
            .top_apis
            .iter()
            .take(3)
            .map(|(name, pct)| format!("{name} {pct:.0}%"))
            .collect::<Vec<_>>()
            .join(" · ");
        let max_w = usize::from(area.width).saturating_sub(6);
        lines.push(Line::from(vec![
            Span::styled("APIs ", theme::text_dim()),
            Span::styled(truncate_str(&summary, max_w), theme::text()),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), area);
}

fn render_inline_profile_apis(
    frame: &mut Frame,
    area: Rect,
    snap: &InlineProfileSnapshot<'_>,
    active_api_filter: Option<&str>,
    hovered_row: Option<usize>,
) {
    let max_rows = usize::from(area.height);
    let mut lines: Vec<Line> = Vec::with_capacity(max_rows);
    lines.push(Line::from(Span::styled("API Share", theme::header())));

    if snap.top_apis.is_empty() {
        lines.push(Line::from(Span::styled("No API data", theme::text_dim())));
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }

    let total_w = usize::from(area.width);
    let label_w = (total_w / 3).clamp(9, 13);
    let pct_w = 5_usize;
    let bar_w = total_w.saturating_sub(label_w + pct_w + 2);

    for (idx, (name, share_pct)) in snap
        .top_apis
        .iter()
        .take(max_rows.saturating_sub(1))
        .enumerate()
    {
        let is_filtered = active_api_filter.is_some_and(|f| f.eq_ignore_ascii_case(name));
        let is_dimmed = active_api_filter.is_some() && !is_filtered;
        let row_bg = if hovered_row == Some(idx) {
            theme::surface_hover()
        } else {
            theme::bg()
        };
        let label = truncate_str(name, label_w);
        let filled = ((share_pct / 100.0) * (bar_w as f64)).round() as usize;
        let filled = filled.min(bar_w);
        let empty = bar_w.saturating_sub(filled);
        let bar_color = if is_dimmed {
            theme::dim()
        } else {
            theme::provider_color(name)
        };
        let name_style = if is_filtered {
            Style::default()
                .fg(theme::yellow())
                .bg(row_bg)
                .add_modifier(Modifier::BOLD)
        } else if is_dimmed {
            Style::default().fg(theme::dim()).bg(row_bg)
        } else {
            Style::default().fg(theme::fg()).bg(row_bg)
        };
        let mut row_spans = vec![
            Span::styled(format!("{label:<label_w$}"), name_style),
            Span::styled(" ", Style::default().fg(theme::dim()).bg(row_bg)),
            Span::styled(
                "█".repeat(filled),
                Style::default().fg(bar_color).bg(row_bg),
            ),
            Span::styled(
                "░".repeat(empty),
                Style::default().fg(theme::empty_cell_color()).bg(row_bg),
            ),
            Span::styled(
                format!(" {share_pct:>3.0}%"),
                Style::default().fg(theme::dim()).bg(row_bg),
            ),
        ];
        let used_w: usize = row_spans.iter().map(Span::width).sum();
        if total_w > used_w {
            row_spans.push(Span::styled(
                " ".repeat(total_w - used_w),
                Style::default().bg(row_bg),
            ));
        }
        lines.push(Line::from(row_spans));
    }

    frame.render_widget(Paragraph::new(lines), area);
}

/// Resolve a left click on the inline Activity Profile tile's `[×]` / `[↗]` controls.
#[must_use]
pub(crate) fn profile_hit(area: Rect, col: u16, row: u16) -> Option<BentoClick> {
    if !rect_contains(area, col, row) || row != area.y || area.width < 36 {
        return None;
    }
    match profile_controls_builder().hit_at(block_top_title_area(area), Alignment::Right, col, row)
    {
        Some(ProfileControl::Close) => Some(BentoClick::CloseInlineProfile),
        Some(ProfileControl::Expand) => {
            Some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile))
        }
        None => None,
    }
}

/// Resolve a left click anywhere inside the inline Activity Profile tile.
#[must_use]
pub(crate) fn profile_hit_at(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    if let Some(ctrl_click) = profile_hit(area, col, row) {
        return Some(ctrl_click);
    }
    let sections = inline_profile_sections(area)?;
    if let Some(api_area) = sections.api {
        if rect_contains(api_area, col, row) && row > api_area.y {
            let idx = usize::from(row - api_area.y - 1);
            let snap = inline_profile_snapshot(app);
            if let Some((name, _)) = snap.top_apis.get(idx) {
                return Some(BentoClick::ToggleApiFilter(name.clone()));
            }
        }
    }
    if rect_contains(sections.matrix, col, row) {
        return Some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile));
    }
    if sections.stats.is_some_and(|s| rect_contains(s, col, row)) {
        return Some(BentoClick::ShowSessionsView);
    }
    None
}

/// Resolve pointer hover inside the inline Activity Profile tile.
#[must_use]
pub(crate) fn profile_hover_at(area: Rect, app: &App, col: u16, row: u16) -> Option<HoverTarget> {
    if !rect_contains(area, col, row) {
        return None;
    }
    if row == area.y && area.width >= 36 {
        if let Some(ctrl) = profile_controls_builder().hit_at(
            block_top_title_area(area),
            Alignment::Right,
            col,
            row,
        ) {
            return Some(HoverTarget::ProfileControl(ctrl));
        }
    }
    if let Some(sections) = inline_profile_sections(area) {
        if let Some(api_area) = sections.api {
            if rect_contains(api_area, col, row) && row > api_area.y {
                let idx = usize::from(row - api_area.y - 1);
                let snap = inline_profile_snapshot(app);
                if idx < snap.top_apis.len() {
                    return Some(HoverTarget::ProfileApiRow(idx));
                }
            }
        }
        if let Some((d, h)) =
            inline_profile_matrix_cell(sections.matrix, sections.wide_cells, col, row)
        {
            return Some(HoverTarget::ProfileMatrixCell(d, h));
        }
        if sections.stats.is_some_and(|s| rect_contains(s, col, row)) {
            return Some(HoverTarget::ProfileStats);
        }
    }
    Some(HoverTarget::Tile(BentoTileId::Profile))
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::collections::BTreeSet;

    use chrono::{TimeZone, Utc};
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::Terminal;

    use super::*;
    use crate::config::Config;
    use crate::tui::app::{App, Scope};
    use crate::types::Record;

    fn make_record(
        provider: &'static str,
        model: &str,
        hour: u32,
        cost: f64,
        cache_read: u64,
    ) -> Record {
        Record {
            timestamp: Utc.with_ymd_and_hms(2026, 7, 15, hour, 10, 0).unwrap(),
            provider: Cow::Borrowed(provider),
            model: Some(model.to_string()),
            input_tokens: 1_000,
            output_tokens: 500,
            cache_read_tokens: cache_read,
            cache_creation_tokens: 200,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 100,
            cost_usd: Some(cost),
            message_id: None,
            request_id: None,
            session_id: Some(format!("sess-{provider}-{hour}")),
        }
    }

    #[test]
    fn build_bento_data_aggregates_clients_apis_hourly_trend_and_sessions() {
        let records = vec![
            make_record("claude-code", "claude-opus-4-6", 10, 4.5, 8_000),
            make_record("codex", "gpt-5.3-codex", 14, 2.5, 4_000),
            make_record("claude-code", "claude-sonnet-4", 14, 1.0, 2_000),
        ];
        let refs: Vec<&Record> = records.iter().collect();
        let today = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let now = today.and_hms_opt(15, 0, 0).unwrap().and_utc();
        let data = build_bento_data(
            &refs,
            &records,
            &records,
            &BTreeSet::new(),
            None,
            TimezoneMode::Utc,
            Scope::Today,
            today,
            Some(today),
            today,
            false,
            false,
            now,
            false,
            8.0,
            19_400,
            3,
            0,
            3_000,
            1_500,
            14_000,
            600,
            300,
        );

        assert_eq!(data.clients.len(), 2);
        assert_eq!(data.clients[0].filter_query, "claude-code");
        assert!((data.clients[0].cost - 5.5).abs() < 1e-6);
        assert_eq!(data.api_providers.len(), 2);
        assert_eq!(data.peak_hour, Some(10));
        assert_eq!(data.daily_trend.len(), 14);
        assert_eq!(data.top_sessions.len(), 3);
        assert_eq!(data.mini_heatmap.len(), 112);
        assert_eq!(data.active_streak_days, 1);
        assert!((data.best_day_cost - 8.0).abs() < 1e-6);
        assert_eq!(data.best_day_tokens, 19_400);
        assert!((data.median_session_requests - 1.0).abs() < 1e-6);
        assert!((data.p90_session_requests - 1.0).abs() < 1e-6);
        assert!(data.avg_session_tokens > 0);
    }

    #[test]
    fn inline_profile_renders_adaptively_and_hit_tests_rendered_controls() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = Config::default();
        let app = App::new_sample(&cfg, Scope::Month);

        // Render across narrow (62), medium (94), and ultra-wide (126) widths.
        for (w, h, expect_apis) in [(62, 11, false), (94, 11, false), (126, 12, true)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            let rect = Rect::new(0, 0, w, h);
            terminal
                .draw(|f| render_inline_profile(f, rect, &app, true))
                .unwrap();

            let buf = terminal.backend().buffer();
            let top_row: String = (0..w).map(|x| buf[(x, 0)].symbol()).collect();
            assert!(
                top_row.contains("24×7 Profile"),
                "top row missing title at {w}x{h}: {top_row:?}"
            );
            assert!(
                top_row.contains("[×]") && top_row.contains("[↗]"),
                "top row missing controls at {w}x{h}: {top_row:?}"
            );

            // Verify exact rendered positions of [×] and [↗] on the right match profile_hit().
            let close_x = (0..w)
                .rfind(|&x| buf[(x, 0)].symbol() == "×")
                .expect("rendered × control");
            let expand_x = (0..w)
                .rfind(|&x| buf[(x, 0)].symbol() == "↗")
                .expect("rendered ↗ control");
            assert_eq!(
                profile_hit(rect, close_x, 0),
                Some(BentoClick::CloseInlineProfile),
                "close button miss at {w}x{h} col={close_x}"
            );
            assert_eq!(
                profile_hit(rect, expand_x, 0),
                Some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile)),
                "expand button miss at {w}x{h} col={expand_x}"
            );

            let full_text: String = buf
                .content()
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect();
            assert!(full_text.contains("Mon"), "missing Mon row at {w}x{h}");
            assert!(full_text.contains("Sun"), "missing Sun row at {w}x{h}");
            assert!(
                full_text.contains("Session Shape"),
                "missing Session Shape panel at {w}x{h}"
            );
            if expect_apis {
                assert!(
                    full_text.contains("API Share"),
                    "missing 3rd-column API Share panel at {w}x{h}"
                );
            }
        }

        // Compact 4-row horizontal telemetry strip for Pace & Forecast renders cleanly.
        let mut strip_term = Terminal::new(TestBackend::new(84, 4)).unwrap();
        strip_term
            .draw(|f| render_pace_forecast(f, Rect::new(0, 0, 84, 4), &app, false))
            .unwrap();
        let strip_text: String = strip_term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(strip_text.contains("Pace & Forecast"));
        assert!(strip_text.contains("Peak "));
    }

    #[test]
    fn bento_tiles_render_and_hit_test_cleanly() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = Config::default();
        let mut app = App::new_sample(&cfg, Scope::Month);

        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        terminal
            .draw(|f| render_cache_mix(f, Rect::new(0, 0, 44, 7), &app, true))
            .unwrap();
        terminal
            .draw(|f| render_breakdown(f, Rect::new(0, 0, 44, 8), &app, false))
            .unwrap();
        terminal
            .draw(|f| render_pace_forecast(f, Rect::new(0, 0, 44, 7), &app, false))
            .unwrap();
        terminal
            .draw(|f| render_velocity(f, Rect::new(0, 0, 58, 10), &app, false))
            .unwrap();
        terminal
            .draw(|f| render_bottom_right(f, Rect::new(0, 0, 58, 10), &app, false))
            .unwrap();

        let area = Rect::new(0, 0, 44, 8);
        assert_eq!(
            breakdown_hit(area, &app, 4, 0),
            Some(BentoClick::SetBreakdownMode(BreakdownMode::Clients))
        );
        assert_eq!(
            breakdown_hit(area, &app, 14, 0),
            Some(BentoClick::SetBreakdownMode(BreakdownMode::ApiProviders))
        );
        assert!(matches!(
            breakdown_hit(area, &app, 5, 1),
            Some(BentoClick::ToggleClientSolo(_))
        ));

        let vel = Rect::new(0, 0, 58, 10);
        assert_eq!(
            velocity_hit(vel, &app, 3, 0),
            Some(BentoClick::SetVelocityMode(VelocityMode::Today))
        );
        assert_eq!(
            velocity_hit(vel, &app, 12, 0),
            Some(BentoClick::SetVelocityMode(VelocityMode::Daily14d))
        );
        assert_eq!(
            velocity_hit(vel, &app, 55, 0),
            Some(BentoClick::OpenSpikeChart {
                mode: SpikeViewMode::HourlyToday,
                pinned_bucket: None,
            })
        );
        app.velocity_mode = VelocityMode::Daily14d;
        assert!(matches!(
            velocity_hit(vel, &app, 8, 3),
            Some(BentoClick::SelectDate(_))
        ));
        app.velocity_mode = VelocityMode::Today;

        let br = Rect::new(0, 0, 58, 10);
        let col_of = |row_str: &str, needle: &str| -> u16 {
            let idx = row_str
                .find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in {row_str:?}"));
            u16::try_from(row_str[..idx].chars().count()).unwrap()
        };
        let buf = terminal.backend().buffer();
        let br_top: String = (0..58).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(br_top.contains("Top Sessions"), "top row: {br_top:?}");
        assert!(br_top.contains("[All ↗]"), "top row: {br_top:?}");
        let sess_x = col_of(&br_top, "Top Sessions") + 2;
        let heat_x = col_of(&br_top, "Heatmap") + 2;
        let rhythm_x = col_of(&br_top, "24×7") + 1;
        let expand_x = col_of(&br_top, "[All ↗]") + 2;
        assert_eq!(
            bottom_right_hit(br, &app, sess_x, 0),
            Some(BentoClick::SetBottomRightMode(BottomRightMode::Sessions))
        );
        assert_eq!(
            bottom_right_hit(br, &app, heat_x, 0),
            Some(BentoClick::SetBottomRightMode(BottomRightMode::Heatmap))
        );
        assert_eq!(
            bottom_right_hit(br, &app, rhythm_x, 0),
            Some(BentoClick::SetBottomRightMode(BottomRightMode::Rhythm24x7))
        );
        assert_eq!(
            bottom_right_hit(br, &app, expand_x, 0),
            Some(BentoClick::ShowSessionsView)
        );
        assert_eq!(
            bottom_right_hit(br, &app, 8, 1),
            Some(BentoClick::OpenSession(0))
        );
        let br_footer: String = (0..58).map(|x| buf[(x, 8)].symbol()).collect();
        let view_all_x = col_of(&br_footer, "[View all →]") + 2;
        assert_eq!(
            bottom_right_hit(br, &app, view_all_x, 8),
            Some(BentoClick::ShowSessionsView)
        );

        app.bottom_right_mode = BottomRightMode::Heatmap;
        terminal
            .draw(|f| render_bottom_right(f, br, &app, false))
            .unwrap();
        let buf = terminal.backend().buffer();
        let heat_top: String = (0..58).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(heat_top.contains("[Full ↗]"));
        let heat_footer: String = (0..58).map(|x| buf[(x, 8)].symbol()).collect();
        let full_footer_x = col_of(&heat_footer, "[Full ↗]") + 2;
        assert_eq!(
            bottom_right_hit(br, &app, full_footer_x, 8),
            Some(BentoClick::OpenFullscreen(FullscreenView::Heatmap))
        );
        assert!(matches!(
            bottom_right_hit(br, &app, 12, 3),
            Some(BentoClick::SelectDate(_))
        ));
    }

    #[test]
    fn session_percentiles_match_activity_profile_scale() {
        let today = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap();
        let now = today.and_hms_opt(18, 0, 0).unwrap().and_utc();
        let mut records = Vec::new();
        for s in 1..=10_u32 {
            for r in 0..s {
                let mut rec = make_record("claude-code", "claude-sonnet-4", 10, f64::from(s), 100);
                rec.session_id = Some(format!("sess-{s:02}"));
                rec.request_id = Some(format!("req-{s:02}-{r}"));
                records.push(rec);
            }
        }
        let refs: Vec<&Record> = records.iter().collect();
        let data = build_bento_data(
            &refs,
            &records,
            &records,
            &BTreeSet::new(),
            None,
            TimezoneMode::Utc,
            Scope::Month,
            today,
            Some(today),
            today,
            false,
            false,
            now,
            false,
            0.0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        );
        let profile = super::super::activity_profile::ActivityProfileBase::default()
            .merge_records_in(&records, TimezoneMode::Utc, None);
        assert!(
            (data.median_session_requests - profile.session_shape.median_requests).abs() < 1e-6
        );
        assert!((data.p90_session_requests - profile.session_shape.p90_requests).abs() < 1e-6);
        assert!((data.median_session_cost - profile.session_shape.median_cost).abs() < 1e-6);
        assert!((data.p90_session_cost - profile.session_shape.p90_cost).abs() < 1e-6);
        assert!(data.p90_session_requests > 8.0);
        assert!(data.median_session_requests > 5.0);
    }

    #[test]
    fn inline_profile_suppresses_duplicate_rhythm_tab_in_bottom_right_and_handles_other_api() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut cfg = Config::default();
        cfg.theme = crate::config::TuiTheme::Light;
        let orig = theme::current_theme();
        theme::set_theme(crate::config::TuiTheme::Light);

        let mut app = App::new_sample(&cfg, Scope::Month);
        app.bottom_right_mode = BottomRightMode::Rhythm24x7;
        let br = Rect::new(0, 0, 58, 10);
        let mut terminal = Terminal::new(TestBackend::new(58, 10)).unwrap();
        terminal
            .draw(|f| render_bottom_right_with_options(f, br, &app, false, true))
            .unwrap();
        let top_row: String = (0..58)
            .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
            .collect();
        assert!(top_row.contains("Top Sessions"));
        assert!(top_row.contains("Heatmap"));
        assert!(!top_row.contains("24×7"));
        let buf = terminal.backend().buffer();
        let empty_cells: Vec<_> = (0..58)
            .flat_map(|x| (1..9).map(move |y| &buf[(x, y)]))
            .filter(|c| c.symbol() == "·")
            .collect();
        assert!(!empty_cells.is_empty());
        assert!(empty_cells.iter().all(|c| c.fg == theme::dim()));

        // Verify unmapped custom models aggregate under "Other" API label cleanly.
        let rec = make_record("opencode", "my-custom-local-model", 11, 2.0, 100);
        let refs = [&rec];
        let data = build_bento_data(
            &refs,
            std::slice::from_ref(&rec),
            std::slice::from_ref(&rec),
            &BTreeSet::new(),
            None,
            TimezoneMode::Utc,
            Scope::Today,
            NaiveDate::from_ymd_opt(2026, 7, 15).unwrap(),
            Some(NaiveDate::from_ymd_opt(2026, 7, 15).unwrap()),
            NaiveDate::from_ymd_opt(2026, 7, 15).unwrap(),
            false,
            false,
            NaiveDate::from_ymd_opt(2026, 7, 15)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap()
                .and_utc(),
            false,
            2.0,
            1_800,
            1,
            0,
            1_000,
            500,
            100,
            200,
            100,
        );
        assert_eq!(data.api_providers.len(), 1);
        assert_eq!(data.api_providers[0].label, "Other");
        assert_eq!(data.api_providers[0].filter_query, "Other");

        theme::set_theme(orig);
    }

    #[test]
    fn mini_heatmap_anchors_today_to_last_column_and_projection_respects_workdays_and_suppression()
    {
        let wed = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap(); // Wednesday (weekday = 2)
        let points: Vec<(NaiveDate, u64)> = (0..112)
            .rev()
            .map(|days_ago| {
                let d = wed - Duration::days(days_ago);
                let toks = if d == wed { 999_999 } else { 100 };
                (d, toks)
            })
            .collect();
        let grid = mini_heatmap_grid(&points, 36);
        let wed_row = wed.weekday().num_days_from_monday() as usize;
        assert_eq!(wed_row, 2);
        assert_eq!(grid.rows[wed_row][grid.weeks - 1], Some((wed, 999_999)));
        for future_row in (wed_row + 1)..7 {
            assert_eq!(grid.rows[future_row][grid.weeks - 1], None);
        }

        let wed_noon = wed.and_hms_opt(12, 0, 0).unwrap().and_utc();
        let proj_workdays =
            project_scope_spend(Scope::Week, 50.0, wed, TimezoneMode::Utc, wed_noon, true)
                .expect("workday weekly projection");
        assert!((proj_workdays - 100.0).abs() < 1e-6);

        let proj_all_days =
            project_scope_spend(Scope::Week, 50.0, wed, TimezoneMode::Utc, wed_noon, false)
                .expect("7-day weekly projection");
        assert!((proj_all_days - 140.0).abs() < 1e-6);

        let rec = make_record("claude-code", "claude-sonnet-4", 11, 50.0, 1_000);
        let refs = [&rec];
        let suppressed = build_bento_data(
            &refs,
            std::slice::from_ref(&rec),
            std::slice::from_ref(&rec),
            &BTreeSet::new(),
            None,
            TimezoneMode::Utc,
            Scope::Week,
            wed,
            Some(wed),
            wed,
            false,
            true,
            wed_noon,
            true,
            50.0,
            1_000,
            1,
            0,
            500,
            500,
            0,
            0,
            0,
        );
        assert_eq!(suppressed.projected_scope_cost, None);
    }

    #[test]
    fn cache_mix_and_pace_fallback_or_compact_hit_and_hover_behave_accurately() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = Config::default();
        let app = App::new_sample(&cfg, Scope::Month);
        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();

        let mix = Rect::new(0, 0, 44, 7);
        terminal
            .draw(|f| render_cache_mix(f, mix, &app, false))
            .unwrap();
        assert_eq!(cache_mix_hover(mix, &app, 0, 0), None);
        assert_eq!(cache_mix_hit(mix, &app, 0, 0), None);
        assert!(matches!(
            cache_mix_hover(mix, &app, 4, 2),
            Some(HoverTarget::CacheMixSegment(_))
        ));
        assert!(matches!(
            cache_mix_hit(mix, &app, 4, 2),
            Some(BentoClick::SortTable(_))
        ));

        let no_budget = App::from_records_for_test(
            cfg,
            Scope::Today,
            vec![make_record("claude-code", "claude-sonnet-4", 10, 2.0, 400)],
        );
        let pace = Rect::new(0, 0, 44, 7);
        terminal
            .draw(|f| render_pace_forecast(f, pace, &no_budget, false))
            .unwrap();
        let buf = terminal.backend().buffer();
        let sess_y = (1_u16..6)
            .find(|&y| {
                let row: String = (0..44).map(|x| buf[(x, y)].symbol()).collect();
                row.contains("Sessions")
            })
            .expect("fallback Sessions row in Pace tile");
        assert_eq!(
            pace_hover(pace, &no_budget, 4, sess_y),
            Some(HoverTarget::PaceSessions)
        );
        assert_eq!(
            pace_hit(pace, &no_budget, 4, sess_y),
            Some(BentoClick::ShowSessionsView)
        );

        let compact = Rect::new(0, 0, 50, 4);
        terminal
            .draw(|f| render_pace_forecast(f, compact, &app, false))
            .unwrap();
        assert_eq!(pace_hover(compact, &app, 0, 0), None);
        assert_eq!(
            pace_hover(compact, &app, 40, 2),
            Some(HoverTarget::PaceStreak)
        );
        assert_eq!(
            pace_hit(compact, &app, 40, 2),
            Some(BentoClick::OpenFullscreen(FullscreenView::Heatmap))
        );
    }

    #[test]
    fn velocity_syncs_mode_today_bars_and_suppresses_empty_clicks() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = Config::default();
        let mut app = App::new_sample(&cfg, Scope::Month);
        let vel = Rect::new(0, 0, 58, 10);
        let mut terminal = Terminal::new(TestBackend::new(58, 10)).unwrap();
        terminal
            .draw(|f| render_velocity(f, vel, &app, false))
            .unwrap();
        assert!(matches!(
            velocity_hit(vel, &app, 12, 4),
            Some(BentoClick::OpenSpikeChart {
                mode: SpikeViewMode::HourlyToday,
                pinned_bucket: Some(_),
            })
        ));
        app.velocity_mode = VelocityMode::Daily14d;
        assert_eq!(
            velocity_hit(vel, &app, 55, 0),
            Some(BentoClick::OpenSpikeChart {
                mode: SpikeViewMode::Daily14d,
                pinned_bucket: None,
            })
        );

        let empty = App::from_records_for_test(cfg, Scope::Month, Vec::new());
        assert_eq!(velocity_hit(vel, &empty, 12, 4), None);
    }

    #[test]
    fn bottom_right_footer_rhythm_cells_and_scroll_offsets_align() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = Config::default();
        let mut app = App::new_sample(&cfg, Scope::Month);
        let br_tall = Rect::new(0, 0, 58, 12);
        let mut terminal = Terminal::new(TestBackend::new(58, 12)).unwrap();
        terminal
            .draw(|f| render_bottom_right_with_options(f, br_tall, &app, false, false))
            .unwrap();
        let buf = terminal.backend().buffer();
        let top_row: String = (0..58).map(|x| buf[(x, 0)].symbol()).collect();
        let footer_row: String = (0..58).map(|x| buf[(x, 10)].symbol()).collect();
        let hdr_x =
            u16::try_from(top_row[..top_row.find("[All ↗]").unwrap()].chars().count()).unwrap() + 2;
        let ftr_x = u16::try_from(
            footer_row[..footer_row.find("[View all →]").unwrap()]
                .chars()
                .count(),
        )
        .unwrap()
            + 2;
        assert_eq!(
            bottom_right_hover_with_options(br_tall, &app, hdr_x, 0, false),
            Some(HoverTarget::BottomRightExpandHeader)
        );
        assert_eq!(
            bottom_right_hover_with_options(br_tall, &app, ftr_x, 10, false),
            Some(HoverTarget::BottomRightExpandFooter)
        );
        assert_eq!(
            bottom_right_hit_with_options(br_tall, &app, ftr_x, 10, false),
            Some(BentoClick::ShowSessionsView)
        );

        app.top_sessions_scroll = 1;
        assert_eq!(
            bottom_right_hit_with_options(br_tall, &app, 8, 1, false),
            Some(BentoClick::OpenSession(1))
        );

        app.bottom_right_mode = BottomRightMode::Rhythm24x7;
        terminal
            .draw(|f| render_bottom_right_with_options(f, br_tall, &app, false, false))
            .unwrap();
        let rbuf = terminal.backend().buffer();
        let mon_y = (1_u16..10)
            .find(|&y| {
                let r: String = (0..8).map(|x| rbuf[(x, y)].symbol()).collect();
                r.contains("Mon")
            })
            .expect("Mon row in 24x7 Rhythm tile");
        assert!(matches!(
            bottom_right_hover_with_options(br_tall, &app, 10, mon_y, false),
            Some(HoverTarget::MiniRhythmCell(0, _))
        ));
        assert_eq!(
            bottom_right_hit_with_options(br_tall, &app, 10, mon_y, false),
            Some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile))
        );
    }

    #[test]
    fn inline_profile_matrix_cells_and_stats_support_hover_and_click() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = Config::default();
        let app = App::new_sample(&cfg, Scope::Month);
        let rect = Rect::new(0, 0, 94, 11);
        let mut terminal = Terminal::new(TestBackend::new(94, 11)).unwrap();
        terminal
            .draw(|f| render_inline_profile(f, rect, &app, true))
            .unwrap();
        let buf = terminal.backend().buffer();
        let mon_y = (1_u16..10)
            .find(|&y| {
                let r: String = (0..10).map(|x| buf[(x, y)].symbol()).collect();
                r.contains("Mon")
            })
            .expect("Mon row in inline profile");
        let (stats_x, stats_y) = (1_u16..10)
            .find_map(|y| {
                let r: String = (0..94).map(|x| buf[(x, y)].symbol()).collect();
                r.find("Session Shape")
                    .map(|idx| (u16::try_from(r[..idx].chars().count()).unwrap() + 1, y))
            })
            .expect("Session Shape header in inline profile");

        assert!(matches!(
            profile_hover_at(rect, &app, 10, mon_y),
            Some(HoverTarget::ProfileMatrixCell(0, _))
        ));
        assert_eq!(
            profile_hit_at(rect, &app, 10, mon_y),
            Some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile))
        );
        assert_eq!(
            profile_hover_at(rect, &app, stats_x, stats_y),
            Some(HoverTarget::ProfileStats)
        );
        assert_eq!(
            profile_hit_at(rect, &app, stats_x, stats_y),
            Some(BentoClick::ShowSessionsView)
        );
    }

    #[test]
    fn wave3_token_mix_legend_colors_and_cold_cache_use_semantic_palette() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        theme::set_theme(crate::config::TuiTheme::Dark);

        assert_eq!(breakdown_bar_color(4), theme::purple());

        let cold_mix = TokenMixMetrics {
            input: 9_000,
            output: 500,
            cache_read: 100,
            cache_write: 100,
            thinking: 300,
            total_tokens: 10_000,
            ..TokenMixMetrics::default()
        };
        assert_eq!(cache_hit_color(&cold_mix), theme::dim());
        let segs = token_mix_bar_segments(&cold_mix, 40);
        assert_eq!(segs[4].0, TokenMixSegment::Thinking);
        assert_eq!(segs[4].2, theme::purple());

        let wide_legend = token_mix_legend_builder(&cold_mix, 48)
            .into_line(None, Alignment::Left)
            .to_string();
        assert!(wide_legend.contains("C.Read"), "{wide_legend}");
        assert!(wide_legend.contains("C.Write"), "{wide_legend}");
        assert!(wide_legend.contains("Think"), "{wide_legend}");

        let narrow_legend = token_mix_legend_builder(&cold_mix, 40)
            .into_line(None, Alignment::Left)
            .to_string();
        assert!(narrow_legend.contains("C.R"), "{narrow_legend}");
        assert!(narrow_legend.contains("C.W"), "{narrow_legend}");
        assert!(narrow_legend.contains("Th"), "{narrow_legend}");
    }
}
