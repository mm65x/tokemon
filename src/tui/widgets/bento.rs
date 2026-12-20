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
use super::{
    dominant_provider_legend_spans, intensity_level, provider_name,
    render_vertical_bars_with_y_axis, vertical_bar_slot_at, y_axis_gutter_width,
    Y_AXIS_GUTTER_WIDTH,
};
use crate::config::TimezoneMode;
use crate::cost::PricingEngine;
use crate::display::{display_client, display_model};
use crate::pacemaker;
use crate::render::{format_cache_hit, format_cost, format_tokens_short};
use crate::rollup;
use crate::timestamp;
use crate::tui::app::{model_compare_key, App, FullscreenView, HistoryRow, HoverTarget, Scope};
use crate::tui::hit::{
    block_top_title_area, default_hover_style, rect_contains, surface_pill_hover_style, LineBuilder,
};
use crate::tui::theme;
use crate::types::{GroupBy, ModelUsage, PeriodSummary, Record, SessionSummary};

/// Identifier for interactive Bento dashboard tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BentoTileId {
    Breakdown,
    Quota,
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
    OpenQuotaLogin(Option<crate::quota::QuotaAuthProvider>),
    RefreshQuota,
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
    ClearSelection,
    DrillSelected,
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

#[derive(Debug, Clone)]
struct SelectedInspector {
    kind: &'static str,
    label: String,
    subtitle: String,
    token_mix: TokenMixMetrics,
    scope_share_pct: f64,
    compare_delta: Option<(String, Color)>,
    highlight_client: Option<String>,
    highlight_api: Option<String>,
    extra_summary: Option<String>,
    can_drill: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InspectorHeaderAction {
    Drill,
    Clear,
}

fn scope_share_pct(app: &App, cost: f64, tokens: u64) -> f64 {
    if app.no_cost || app.detail_total_cost <= 1e-9 {
        if app.detail_total_tokens > 0 {
            (tokens as f64 / app.detail_total_tokens as f64) * 100.0
        } else {
            0.0
        }
    } else {
        (cost / app.detail_total_cost) * 100.0
    }
}

fn inspector_from_model(app: &App, mu: &ModelUsage, with_compare: bool) -> SelectedInspector {
    let total_tokens = mu.total_tokens();
    let api = super::api_provider_label(mu.effective_raw_model());
    let client_disp = display_client(&mu.provider);
    let (kind, label, subtitle, highlight_client, highlight_api, extra_summary) = match app.group_by
    {
        GroupBy::Client => (
            "Client",
            client_disp.into_owned(),
            format!("client aggregate · {} reqs", mu.request_count),
            (!mu.provider.is_empty()).then(|| mu.provider.clone()),
            None,
            Some(format!("Client · {}", display_client(&mu.provider))),
        ),
        GroupBy::Model => (
            "Model",
            display_model(&mu.model),
            if mu.provider.is_empty() {
                format!("API {api}")
            } else {
                format!("{api} · {client_disp}")
            },
            (!mu.provider.is_empty()).then(|| mu.provider.clone()),
            Some(api.to_string()),
            Some(if mu.provider.is_empty() {
                format!("API {api}")
            } else {
                format!("API {api} · Client {client_disp}")
            }),
        ),
        GroupBy::ModelClient => (
            "Model",
            display_model(&mu.model),
            format!("{api} · {client_disp}"),
            (!mu.provider.is_empty()).then(|| mu.provider.clone()),
            Some(api.to_string()),
            Some(format!("API {api} · Client {client_disp}")),
        ),
    };
    let cache_savings_usd =
        app.estimate_model_cache_savings(mu.effective_raw_model(), mu.cache_read_tokens);
    let compare_delta = if with_compare && app.show_compare {
        let key = model_compare_key(mu, app.group_by);
        if app.no_cost {
            app.detail_prev_total_tokens.and_then(|_| {
                let prev = app.prev_model_tokens.get(&key).copied().unwrap_or(0);
                if prev == 0 && total_tokens > 0 {
                    Some(("new".to_string(), theme::yellow()))
                } else if prev > 0 {
                    let pct = ((total_tokens as f64 - prev as f64) / prev as f64) * 100.0;
                    Some(theme::format_pct_delta(pct))
                } else {
                    None
                }
            })
        } else {
            app.detail_prev_total_cost.and_then(|_| {
                let prev = app.prev_model_costs.get(&key).copied().unwrap_or(0.0);
                if prev <= 1e-9 && mu.cost_usd > 1e-9 {
                    Some(("new".to_string(), theme::yellow()))
                } else if prev > 1e-9 {
                    let pct = ((mu.cost_usd - prev) / prev) * 100.0;
                    Some(theme::format_pct_delta(pct))
                } else {
                    None
                }
            })
        }
    } else {
        None
    };
    SelectedInspector {
        kind,
        label,
        subtitle,
        token_mix: TokenMixMetrics {
            input: mu.input_tokens,
            cache_read: mu.cache_read_tokens,
            cache_write: mu.cache_creation_tokens,
            output: mu.output_tokens,
            thinking: mu.thinking_tokens,
            total_tokens,
            total_cost: mu.cost_usd,
            total_requests: mu.request_count,
            unpriced_requests: if app.no_cost { 0 } else { mu.unpriced_requests },
            cache_savings_usd,
        },
        scope_share_pct: scope_share_pct(app, mu.cost_usd, total_tokens),
        compare_delta,
        highlight_client,
        highlight_api,
        extra_summary,
        can_drill: app.can_drill_selected(),
    }
}

fn inspector_from_session(app: &App, s: &SessionSummary) -> SelectedInspector {
    let raw_model = s.effective_raw_dominant_model();
    let api = super::api_provider_label(raw_model);
    let client_ref = if s.raw_client.is_empty() {
        s.client.as_str()
    } else {
        s.raw_client.as_str()
    };
    let client_disp = display_client(client_ref);
    let sum_tokens = s
        .input_tokens
        .saturating_add(s.output_tokens)
        .saturating_add(s.cache_read_tokens)
        .saturating_add(s.cache_creation_tokens)
        .saturating_add(s.thinking_tokens);
    let total_tokens = s.total_tokens.max(sum_tokens);
    let label = super::usage_table::format_session_label(&s.session_id, &display_model(raw_model));
    SelectedInspector {
        kind: "Session",
        label,
        subtitle: format!("{client_disp} · {}", s.date.format("%Y-%m-%d")),
        token_mix: TokenMixMetrics {
            input: s.input_tokens,
            cache_read: s.cache_read_tokens,
            cache_write: s.cache_creation_tokens,
            output: s.output_tokens,
            thinking: s.thinking_tokens,
            total_tokens,
            total_cost: s.cost,
            total_requests: s.request_count,
            unpriced_requests: if app.no_cost { 0 } else { s.unpriced_requests },
            cache_savings_usd: app.estimate_model_cache_savings(raw_model, s.cache_read_tokens),
        },
        scope_share_pct: scope_share_pct(app, s.cost, total_tokens),
        compare_delta: None,
        highlight_client: (!client_ref.is_empty()).then(|| client_ref.to_string()),
        highlight_api: Some(api.to_string()),
        extra_summary: Some(format!(
            "API {api} · id {}",
            truncate_str(&s.session_id, 14)
        )),
        can_drill: app.can_drill_selected(),
    }
}

fn inspector_from_history_period(app: &App, summary: &PeriodSummary) -> SelectedInspector {
    let cache_read = summary.total_cache_read();
    let cache_write = summary.total_cache_creation();
    let total_tokens = summary
        .total_input
        .saturating_add(summary.total_output)
        .saturating_add(cache_read)
        .saturating_add(cache_write)
        .saturating_add(summary.total_thinking);
    let saved_sum: f64 = summary
        .models
        .iter()
        .filter_map(|m| {
            app.estimate_model_cache_savings(m.effective_raw_model(), m.cache_read_tokens)
        })
        .sum();
    let mut ranked: Vec<&ModelUsage> = summary.models.iter().collect();
    ranked.sort_by(|a, b| {
        if app.no_cost {
            b.total_tokens().cmp(&a.total_tokens())
        } else {
            b.cost_usd
                .total_cmp(&a.cost_usd)
                .then_with(|| b.total_tokens().cmp(&a.total_tokens()))
        }
    });
    let denom = if app.no_cost || summary.total_cost <= 1e-9 {
        total_tokens.max(1) as f64
    } else {
        summary.total_cost
    };
    let extra_summary = (!ranked.is_empty()).then(|| {
        ranked
            .into_iter()
            .take(2)
            .map(|m| {
                let num = if app.no_cost || summary.total_cost <= 1e-9 {
                    m.total_tokens() as f64
                } else {
                    m.cost_usd
                };
                format!("{} {:.0}%", display_model(&m.model), (num / denom) * 100.0)
            })
            .collect::<Vec<_>>()
            .join(" · ")
    });
    let mut distinct_clients = std::collections::BTreeSet::new();
    let mut distinct_apis = std::collections::BTreeSet::new();
    for m in &summary.models {
        if !m.provider.is_empty() {
            distinct_clients.insert(m.provider.as_str());
        }
        distinct_apis.insert(super::api_provider_label(m.effective_raw_model()));
    }
    SelectedInspector {
        kind: if app.history_uses_weekly() {
            "Week"
        } else {
            "Day"
        },
        label: summary.label.clone(),
        subtitle: format!(
            "{} {}",
            summary.models.len(),
            if summary.models.len() == 1 {
                "model"
            } else {
                "models"
            }
        ),
        token_mix: TokenMixMetrics {
            input: summary.total_input,
            cache_read,
            cache_write,
            output: summary.total_output,
            thinking: summary.total_thinking,
            total_tokens,
            total_cost: summary.total_cost,
            total_requests: summary.total_requests,
            unpriced_requests: if app.no_cost {
                0
            } else {
                summary.unpriced_requests
            },
            cache_savings_usd: (saved_sum > 0.005).then_some(saved_sum),
        },
        scope_share_pct: scope_share_pct(app, summary.total_cost, total_tokens),
        compare_delta: None,
        highlight_client: (distinct_clients.len() == 1)
            .then(|| (*distinct_clients.iter().next().unwrap_or(&"")).to_string())
            .filter(|s| !s.is_empty()),
        highlight_api: (distinct_apis.len() == 1)
            .then(|| (*distinct_apis.iter().next().unwrap_or(&"")).to_string())
            .filter(|s| !s.is_empty()),
        extra_summary,
        can_drill: app.can_drill_selected(),
    }
}

fn selected_inspector(app: &App) -> Option<SelectedInspector> {
    let idx = app.selected_row?;
    if app.show_sessions {
        return app
            .detail_sessions
            .get(idx)
            .map(|s| inspector_from_session(app, s));
    }
    if app.show_history {
        return match app.history_row_at(idx)? {
            HistoryRow::Period(summary) => Some(inspector_from_history_period(app, summary)),
            HistoryRow::Model(summary, mu) => {
                let mut insp = inspector_from_model(app, mu, false);
                insp.subtitle = format!("{} · {}", insp.subtitle, summary.label);
                Some(insp)
            }
        };
    }
    app.detail_models
        .get(idx)
        .map(|mu| inspector_from_model(app, mu, true))
}

fn inspector_clear_builder() -> LineBuilder<InspectorHeaderAction> {
    let dim = theme::text_dim();
    let mut b = LineBuilder::new();
    b.push_raw(" ", dim);
    b.push_action(
        "[×]",
        dim,
        default_hover_style(dim),
        InspectorHeaderAction::Clear,
    );
    b.push_raw(" ", dim);
    b
}

fn inspector_pace_controls_builder(
    can_drill: bool,
    tile_width: u16,
) -> Option<LineBuilder<InspectorHeaderAction>> {
    if tile_width < 32 {
        return None;
    }
    let dim = theme::text_dim();
    let pill = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let mut b = LineBuilder::new();
    b.push_raw(" ", dim);
    if can_drill && tile_width >= 38 {
        b.push_action(
            "[Drill ↗]",
            pill,
            default_hover_style(pill),
            InspectorHeaderAction::Drill,
        );
        b.push_raw(" ", dim);
    }
    b.push_action(
        "[×]",
        dim,
        default_hover_style(dim),
        InspectorHeaderAction::Clear,
    );
    b.push_raw(" ", dim);
    Some(b)
}

fn tile_border_style(hovered: bool) -> Style {
    tile_border_style_focused(hovered, false)
}

fn tile_border_style_focused(hovered: bool, focused: bool) -> Style {
    if focused {
        Style::default()
            .fg(theme::accent())
            .bg(theme::bg())
            .add_modifier(Modifier::BOLD)
    } else if hovered {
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

/// Render the Cache & Token Mix tile (or selected-row Mix when a table row is highlighted).
pub fn render_cache_mix(frame: &mut Frame, area: Rect, app: &App, _hovered: bool) {
    let hovered_seg = match app.hovered {
        Some(HoverTarget::CacheMixSegment(seg)) => Some(seg),
        _ => None,
    };
    let hovered_hdr = match app.hovered {
        Some(HoverTarget::InspectorClear) => Some(InspectorHeaderAction::Clear),
        _ => None,
    };
    let inspector = selected_inspector(app);
    let title = if let Some(ref insp) = inspector {
        let max_lbl = usize::from(area.width)
            .saturating_sub(if area.width >= 30 { 16 } else { 10 })
            .max(4);
        Line::from(vec![
            Span::styled(" Mix · ", theme::header()),
            Span::styled(
                truncate_str(&insp.label, max_lbl),
                Style::default()
                    .fg(theme::accent())
                    .bg(theme::bg())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ", theme::header()),
        ])
    } else {
        Line::from(Span::styled(" Cache & Token Mix ", theme::header()))
    };
    let focused = app.focused_pane == Some(crate::config::BentoPane::CacheMix);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style_focused(
            hovered_seg.is_some() || hovered_hdr.is_some(),
            focused,
        ))
        .title(title)
        .style(theme::text());
    if inspector.is_some() && area.width >= 30 {
        block = block
            .title_top(inspector_clear_builder().into_line(hovered_hdr.as_ref(), Alignment::Right));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 2 || inner.width < 16 {
        return;
    }

    let mix = inspector
        .as_ref()
        .map_or(&app.bento.token_mix, |insp| &insp.token_mix);
    if mix.total_tokens == 0 {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                if inspector.is_some() {
                    "No tokens for selection"
                } else {
                    "No tokens in scope"
                },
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
    if !rect_contains(area, col, row) {
        return None;
    }
    if row == area.y
        && area.width >= 30
        && selected_inspector(app).is_some()
        && inspector_clear_builder()
            .hit_at(block_top_title_area(area), Alignment::Right, col, row)
            .is_some()
    {
        return Some(HoverTarget::InspectorClear);
    }
    cache_mix_segment_at(area, app, col, row).map(HoverTarget::CacheMixSegment)
}

/// Resolve a left click inside the Cache & Token Mix tile (clears inspection or sorts by token class).
#[must_use]
pub(crate) fn cache_mix_hit(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    if row == area.y
        && area.width >= 30
        && selected_inspector(app).is_some()
        && inspector_clear_builder()
            .hit_at(block_top_title_area(area), Alignment::Right, col, row)
            .is_some()
    {
        return Some(BentoClick::ClearSelection);
    }
    cache_mix_segment_at(area, app, col, row).map(|seg| BentoClick::SortTable(seg.sort_column()))
}

fn cache_mix_segment_at(area: Rect, app: &App, col: u16, row: u16) -> Option<TokenMixSegment> {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    let inspector = selected_inspector(app);
    let mix = inspector
        .as_ref()
        .map_or(&app.bento.token_mix, |insp| &insp.token_mix);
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
        return Line::from(vec![
            Span::styled("Total ", theme::text_dim()),
            Span::styled(
                format!("{} tok", format_tokens_short(mix.total_tokens)),
                theme::text_bold(),
            ),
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
        spans.push(Span::styled(
            format!("{}/1M", format_cost(per_m)),
            theme::text_bold(),
        ));
    } else {
        spans.push(Span::styled(
            format!("{}/1M", format_cost(per_m)),
            theme::text_bold(),
        ));
        if mix.total_requests > 0 {
            spans.push(Span::styled(" · Reqs ", theme::text_dim()));
            spans.push(Span::styled(
                format!("{}", mix.total_requests),
                theme::text(),
            ));
        }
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

fn scrollable_tile_visible_rows(total: usize, inner_height: u16) -> usize {
    let h = usize::from(inner_height);
    if total > h && inner_height >= 2 {
        h - 1
    } else {
        h
    }
}

/// Number of item rows visible inside the Breakdown tile (reserving 1 row for `+N more` when overflowing).
#[must_use]
pub(crate) fn breakdown_visible_rows(total_items: usize, inner_height: u16) -> usize {
    scrollable_tile_visible_rows(total_items, inner_height)
}

/// Number of rows visible inside Top Sessions (reserving 1 row for `+N more` when overflowing).
#[must_use]
pub(crate) fn top_sessions_visible_rows(total_sessions: usize, inner_height: u16) -> usize {
    scrollable_tile_visible_rows(total_sessions, inner_height)
}

fn overflow_scroll_hint(total: usize, shown: usize, scroll: usize) -> Option<Line<'static>> {
    if total <= shown {
        return None;
    }
    let hidden_below = total.saturating_sub(scroll.saturating_add(shown));
    let label = match (scroll > 0, hidden_below > 0) {
        (false, true) => format!("+{hidden_below} more · scroll ↓"),
        (true, true) => format!("↑{scroll} · +{hidden_below} more · scroll ↕"),
        (true, false) => format!("↑{scroll} above · scroll ↑"),
        (false, false) => return None,
    };
    Some(Line::from(Span::styled(label, theme::text_dim())))
}

fn breakdown_header_builder(app: &App, tile_width: u16) -> LineBuilder<BreakdownHeaderAction> {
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
    if tile_width >= 30 {
        b.push_raw(" [1] ", inactive_tab);
    } else {
        b.push_raw(" ", inactive_tab);
    }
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
        BreakdownMode::Quota => false,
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

fn breakdown_item_matches_inspector(
    mode: BreakdownMode,
    item: &BreakdownItem,
    insp: &SelectedInspector,
) -> bool {
    let target = match mode {
        BreakdownMode::Clients => insp.highlight_client.as_deref(),
        BreakdownMode::ApiProviders => insp.highlight_api.as_deref(),
        BreakdownMode::Quota => None,
    };
    target.is_some_and(|t| {
        item.filter_query.eq_ignore_ascii_case(t) || item.label.eq_ignore_ascii_case(t)
    })
}

/// Render the clickable Client / API-Provider Spend Mix tile.
pub fn render_breakdown(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    let hovered_hdr = match app.hovered {
        Some(HoverTarget::BreakdownTab(m)) => Some(BreakdownHeaderAction::Mode(m)),
        Some(HoverTarget::BreakdownClear) => Some(BreakdownHeaderAction::Clear),
        _ => None,
    };
    let title_builder = breakdown_header_builder(app, area.width);
    let title = title_builder.into_line(hovered_hdr.as_ref(), Alignment::Left);
    let focused = app.focused_pane == Some(crate::config::BentoPane::Breakdown);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style_focused(hovered, focused))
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

    if app.breakdown_mode == BreakdownMode::Quota {
        render_quota_rows(frame, inner, app);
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

    let max_rows = breakdown_visible_rows(items.len(), inner.height);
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
    let inspector = selected_inspector(app);

    let mut lines: Vec<Line> = items
        .iter()
        .enumerate()
        .skip(scroll)
        .take(max_rows)
        .map(|(idx, item)| {
            let is_inspected = inspector.as_ref().is_some_and(|insp| {
                breakdown_item_matches_inspector(app.breakdown_mode, item, insp)
            });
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
                is_inspected,
            )
        })
        .collect();

    if let Some(overflow_line) = overflow_scroll_hint(items.len(), max_rows, scroll) {
        lines.push(overflow_line);
    }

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
    is_inspected: bool,
) -> Line<'static> {
    let (is_active_filter, is_dimmed) = match app.breakdown_mode {
        BreakdownMode::Clients => (
            !app.disabled_providers.is_empty() && app.provider_enabled(&item.filter_query),
            !app.provider_enabled(&item.filter_query),
        ),
        BreakdownMode::Quota => (false, false),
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
    } else if is_inspected {
        Style::default()
            .fg(theme::accent())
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
    let mut spans =
        breakdown_row_label_spans(&item.label, label_w, name_style, row_bg, is_inspected);
    spans.push(Span::styled(
        " ",
        Style::default().fg(theme::dim()).bg(row_bg),
    ));
    spans.push(Span::styled(
        "█".repeat(filled),
        Style::default().fg(bar_color).bg(row_bg),
    ));
    spans.push(Span::styled(
        "░".repeat(empty),
        Style::default().fg(theme::empty_cell_color()).bg(row_bg),
    ));
    spans.push(Span::styled(
        format!(" {:>3.0}%", item.share_pct),
        Style::default().fg(theme::dim()).bg(row_bg),
    ));
    spans.push(Span::styled(format!(" {val_padded}"), val_style));
    let used_w: usize = spans.iter().map(Span::width).sum();
    if total_w > used_w {
        spans.push(Span::styled(
            " ".repeat(total_w - used_w),
            Style::default().bg(row_bg),
        ));
    }
    Line::from(spans)
}

fn breakdown_row_label_spans(
    label: &str,
    label_w: usize,
    name_style: Style,
    row_bg: Color,
    is_inspected: bool,
) -> Vec<Span<'static>> {
    if is_inspected {
        let name = truncate_str(label, label_w.saturating_sub(2));
        vec![
            Span::styled(
                "▸ ",
                Style::default()
                    .fg(theme::accent())
                    .bg(row_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{name:<width$}", width = label_w.saturating_sub(2)),
                name_style,
            ),
        ]
    } else {
        let name = truncate_str(label, label_w);
        vec![Span::styled(format!("{name:<label_w$}"), name_style)]
    }
}

fn active_breakdown_items(app: &App) -> &[BreakdownItem] {
    match app.breakdown_mode {
        BreakdownMode::Clients => &app.bento.clients,
        BreakdownMode::ApiProviders => &app.bento.api_providers,
        BreakdownMode::Quota => &[],
    }
}

fn quota_remaining_color(fraction: f64) -> Color {
    if fraction >= 0.5 {
        theme::green()
    } else if fraction >= 0.2 {
        theme::yellow()
    } else {
        theme::red()
    }
}

fn format_quota_row_label(row: &crate::quota::QuotaRow, label_w: usize) -> String {
    if row.provider.eq_ignore_ascii_case(&row.label) {
        return row.label.clone();
    }
    let full = format!("{} · {}", row.provider, row.label);
    if full.chars().count() <= label_w {
        return full;
    }
    let short_provider = if row.provider.eq_ignore_ascii_case("antigravity") {
        "AGY"
    } else {
        row.provider.as_str()
    };
    let compact_group = row
        .label
        .replace(" and ", "/")
        .trim_end_matches(" models")
        .trim_end_matches(" Models")
        .to_string();
    format!("{short_provider} · {compact_group}")
}

fn quota_row_line(row: &crate::quota::QuotaRow, total_w: usize, label_w: usize) -> Line<'static> {
    let view = row.view;
    let color = quota_remaining_color(view.remaining_fraction);
    let reset = match (view.resets_in, view.reset_since_observed) {
        (Some(d), _) => crate::quota::format_reset_in(d),
        (None, true) => "reset".to_string(),
        (None, false) => "—".to_string(),
    };
    let fixed = label_w + 1 + 4 + 1 + 1 + 4 + 1 + 6;
    let bar_w = total_w.saturating_sub(fixed);
    let filled = ((view.remaining_fraction * bar_w as f64).round() as usize).min(bar_w);
    let display_label = format_quota_row_label(row, label_w);
    let mut spans = vec![
        Span::styled(
            format!("{:<label_w$}", truncate_str(&display_label, label_w)),
            theme::text(),
        ),
        Span::styled(format!(" {:<4}", row.window.short()), theme::text_dim()),
        Span::styled(" ", theme::text()),
    ];
    if bar_w > 0 {
        spans.push(Span::styled(
            "█".repeat(filled),
            Style::default().fg(color).bg(theme::bg()),
        ));
        spans.push(Span::styled(
            "░".repeat(bar_w - filled),
            Style::default()
                .fg(theme::empty_cell_color())
                .bg(theme::bg()),
        ));
    }
    spans.push(Span::styled(
        format!(" {:>3.0}%", view.remaining_fraction * 100.0),
        Style::default()
            .fg(color)
            .bg(theme::bg())
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(format!(" {reset:>6}"), theme::text_dim()));
    Line::from(spans)
}

/// Height budget for quota rows after reserving 1 line for a status/login error row.
#[must_use]
pub(crate) fn quota_rows_budget_height(
    report: &crate::quota::QuotaReport,
    inner_height: u16,
) -> u16 {
    if report.errors.is_empty() || inner_height < 2 {
        inner_height
    } else {
        inner_height - 1
    }
}

/// Relative row index inside `inner` of the clickable quota sign-in prompt, if rendered.
fn quota_login_rel_row(
    app: &App,
    inner_height: u16,
) -> Option<(usize, crate::quota::QuotaAuthProvider)> {
    if app.breakdown_mode != BreakdownMode::Quota || inner_height < 2 {
        return None;
    }
    let provider = app.quota.login_needed_provider()?;
    let row_count = crate::quota::rows(&app.quota, chrono::Utc::now()).len();
    let rel_row = row_count.max(1).min(usize::from(inner_height - 1));
    Some((rel_row, provider))
}

fn format_quota_error_line(
    err: &str,
    login_provider: Option<crate::quota::QuotaAuthProvider>,
    hovered: bool,
    total_w: usize,
) -> Line<'static> {
    let text = if let Some(p) = login_provider {
        let full = format!("! {}: sign-in required (click or :login)", p.display_name());
        if full.chars().count() <= total_w {
            full
        } else {
            format!("! {}: sign in (:login)", p.display_name())
        }
    } else if err.starts_with('!') {
        err.to_string()
    } else {
        format!("! {err}")
    };
    let clipped = truncate_str(&text, total_w);
    let padded = format!("{clipped:<total_w$}");
    let style = if hovered {
        Style::default()
            .fg(theme::fg_bright())
            .bg(theme::surface_hover())
            .add_modifier(Modifier::BOLD)
    } else if login_provider.is_some() {
        Style::default()
            .fg(theme::yellow())
            .bg(theme::bg())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::yellow()).bg(theme::bg())
    };
    Line::from(Span::styled(padded, style))
}

/// Render the subscription quota rows (percent of each limit window left).
fn render_quota_rows(frame: &mut Frame, inner: Rect, app: &App) {
    let rows = crate::quota::rows(&app.quota, chrono::Utc::now());
    let total_w = usize::from(inner.width);
    let login_provider = app.quota.login_needed_provider();
    let login_hovered = matches!(app.hovered, Some(HoverTarget::BreakdownLogin));
    if rows.is_empty() {
        let mut lines = vec![Line::from(Span::styled(
            "No subscription quota detected",
            theme::text_dim(),
        ))];
        if inner.height >= 2 {
            if let Some(err) = app.quota.errors.first() {
                lines.push(format_quota_error_line(
                    err,
                    login_provider,
                    login_hovered,
                    total_w,
                ));
            }
        }
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    }
    let rows_budget_h = quota_rows_budget_height(&app.quota, inner.height);
    let max_rows = breakdown_visible_rows(rows.len(), rows_budget_h);
    let scroll = app.quota_scroll.min(rows.len().saturating_sub(max_rows));
    let label_w = if total_w >= 64 {
        (total_w / 2).clamp(16, 36)
    } else {
        (total_w / 3).clamp(12, 16)
    };
    let mut lines: Vec<Line> = rows
        .iter()
        .skip(scroll)
        .take(max_rows)
        .map(|row| quota_row_line(row, total_w, label_w))
        .collect();
    if lines.len() < usize::from(rows_budget_h) {
        if let Some(overflow_line) = overflow_scroll_hint(rows.len(), max_rows, scroll) {
            lines.push(overflow_line);
        }
    }
    if lines.len() < usize::from(inner.height) {
        // Surface partial failures (for example an expired Antigravity sign-in).
        if let Some(err) = app.quota.errors.first() {
            lines.push(format_quota_error_line(
                err,
                login_provider,
                login_hovered,
                total_w,
            ));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn quota_age_label(updated_at: Option<chrono::DateTime<chrono::Utc>>) -> Option<String> {
    let ts = updated_at?;
    let secs = (chrono::Utc::now() - ts).num_seconds().max(0);
    Some(if secs < 5 {
        "just now".to_string()
    } else if secs < 60 {
        format!("{secs}s ago")
    } else {
        let mins = secs / 60;
        format!("{mins}m ago")
    })
}

fn standalone_quota_login_rel_row(
    app: &App,
    inner_height: u16,
) -> Option<(usize, crate::quota::QuotaAuthProvider)> {
    if inner_height < 2 {
        return None;
    }
    let provider = app.quota.login_needed_provider()?;
    let row_count = crate::quota::rows(&app.quota, chrono::Utc::now()).len();
    let rel_row = row_count.max(1).min(usize::from(inner_height - 1));
    Some((rel_row, provider))
}

/// Render the standalone Subscription Quota Bento tile with live freshness and clickable login.
pub fn render_quota_tile(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    let focused = app.focused_pane == Some(crate::config::BentoPane::Quota);
    let mut title_spans = vec![Span::styled(" Quota ", theme::header())];
    if area.width >= 28 {
        if let Some(age) = quota_age_label(app.quota_updated_at) {
            title_spans.push(Span::styled(format!("· {age} "), theme::text_dim()));
        }
    }
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style_focused(hovered, focused))
        .title(Line::from(title_spans))
        .style(theme::text());
    if area.width >= 26 {
        let right = Line::from(vec![Span::styled(
            " [↻] ",
            Style::default().fg(theme::dim()).bg(theme::bg()),
        )]);
        block = block.title_top(right.alignment(Alignment::Right));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width < 18 {
        return;
    }
    render_quota_rows(frame, inner, app);
}

/// Resolve a left click inside the standalone Quota tile (refresh icon or sign-in row).
#[must_use]
pub(crate) fn quota_hit(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    if row == area.y && area.width >= 26 && col >= area.x + area.width.saturating_sub(7) {
        return Some(BentoClick::RefreshQuota);
    }
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if rect_contains(inner, col, row) && inner.height > 0 && inner.width >= 18 {
        let rel_row = usize::from(row - inner.y);
        if let Some((login_row, provider)) = standalone_quota_login_rel_row(app, inner.height) {
            if rel_row == login_row {
                return Some(BentoClick::OpenQuotaLogin(Some(provider)));
            }
        }
    }
    None
}

/// Resolve pointer hover inside the standalone Quota tile.
#[must_use]
pub(crate) fn quota_hover(area: Rect, app: &App, col: u16, row: u16) -> Option<HoverTarget> {
    if !rect_contains(area, col, row) {
        return None;
    }
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if rect_contains(inner, col, row) && inner.height > 0 && inner.width >= 18 {
        let rel_row = usize::from(row - inner.y);
        if let Some((login_row, _)) = standalone_quota_login_rel_row(app, inner.height) {
            if rel_row == login_row {
                return Some(HoverTarget::BreakdownLogin);
            }
        }
    }
    Some(HoverTarget::Tile(BentoTileId::Quota))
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
            breakdown_header_builder(app, area.width).hit_at(title_area, Alignment::Left, col, row)
        {
            return Some(BentoClick::SetBreakdownMode(mode));
        }
        return None;
    }
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if rect_contains(inner, col, row) && inner.height > 0 && inner.width >= 18 {
        let rel_row = usize::from(row - inner.y);
        if let Some((login_row, provider)) = quota_login_rel_row(app, inner.height) {
            if rel_row == login_row {
                return Some(BentoClick::OpenQuotaLogin(Some(provider)));
            }
        }
        let items = active_breakdown_items(app);
        let max_rows = breakdown_visible_rows(items.len(), inner.height);
        if rel_row >= max_rows {
            return None;
        }
        let scroll = app
            .breakdown_scroll
            .min(items.len().saturating_sub(max_rows));
        let idx = scroll.saturating_add(rel_row);
        if let Some(item) = items.get(idx) {
            return Some(match app.breakdown_mode {
                BreakdownMode::Clients => BentoClick::ToggleClientSolo(item.filter_query.clone()),
                BreakdownMode::ApiProviders => {
                    BentoClick::ToggleApiFilter(item.filter_query.clone())
                }
                BreakdownMode::Quota => return None,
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
            breakdown_header_builder(app, area.width).hit_at(title_area, Alignment::Left, col, row)
        {
            return Some(HoverTarget::BreakdownTab(mode));
        }
        return Some(HoverTarget::Tile(BentoTileId::Breakdown));
    }
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if rect_contains(inner, col, row) && inner.height > 0 && inner.width >= 18 {
        let rel_row = usize::from(row - inner.y);
        if let Some((login_row, _)) = quota_login_rel_row(app, inner.height) {
            if rel_row == login_row {
                return Some(HoverTarget::BreakdownLogin);
            }
        }
        let items = active_breakdown_items(app);
        let max_rows = breakdown_visible_rows(items.len(), inner.height);
        if rel_row < max_rows {
            let scroll = app
                .breakdown_scroll
                .min(items.len().saturating_sub(max_rows));
            let idx = scroll.saturating_add(rel_row);
            if idx < items.len() {
                return Some(HoverTarget::BreakdownRow(idx));
            }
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

fn inspector_avg_req_text(mix: &TokenMixMetrics, no_cost: bool) -> (String, String) {
    let reqs = mix.total_requests.max(1);
    let avg_tok = format_tokens_short(mix.total_tokens / reqs);
    if no_cost || mix.total_cost <= 0.0 {
        (format!("{avg_tok} tok"), String::new())
    } else {
        let avg_cost = mix.total_cost / (mix.total_requests.max(1) as f64);
        (format_cost(avg_cost), format!(" ({avg_tok} tok)"))
    }
}

fn inspector_fallback_insight(insp: &SelectedInspector, no_cost: bool) -> String {
    if let Some(ref extra) = insp.extra_summary {
        return extra.clone();
    }
    if !no_cost && insp.token_mix.unpriced_requests > 0 {
        return format!("{} unpriced reqs", insp.token_mix.unpriced_requests);
    }
    format!(
        "Cache {} hit",
        format_cache_hit(
            insp.token_mix.input,
            insp.token_mix.cache_read,
            insp.token_mix.cache_write,
        )
    )
}

fn render_inspector_compact_strip(
    frame: &mut Frame,
    inner: Rect,
    insp: &SelectedInspector,
    no_cost: bool,
) {
    let wide = inner.width >= 74;
    let sep = if wide { "  │  " } else { " · " };
    let metric = if no_cost {
        format!("{} tok", format_tokens_short(insp.token_mix.total_tokens))
    } else {
        format_cost(insp.token_mix.total_cost)
    };
    let max_lbl = usize::from(inner.width).saturating_sub(36).max(10);
    let row1 = Line::from(vec![
        Span::styled(truncate_str(&insp.label, max_lbl), theme::text_bold()),
        Span::styled(sep, theme::text_dim()),
        Span::styled("Share ", theme::text_dim()),
        Span::styled(
            format!("{:.1}%", insp.scope_share_pct),
            Style::default()
                .fg(theme::accent())
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" · {metric} · {} reqs", insp.token_mix.total_requests),
            theme::text(),
        ),
    ]);
    let (avg_primary, avg_suffix) = inspector_avg_req_text(&insp.token_mix, no_cost);
    let hint = if insp.can_drill {
        "Enter: drill · Esc: scope"
    } else {
        "Esc: scope-wide view"
    };
    let row2 = Line::from(vec![
        Span::styled("Avg/req ", theme::text_dim()),
        Span::styled(avg_primary, theme::text_bold()),
        Span::styled(avg_suffix, theme::text_dim()),
        Span::styled(format!("{sep}{hint}"), theme::text_dim()),
    ]);
    frame.render_widget(Paragraph::new(vec![row1, row2]), inner);
}

fn render_inspector_body(frame: &mut Frame, inner: Rect, insp: &SelectedInspector, no_cost: bool) {
    if inner.height == 2 && inner.width >= 60 {
        render_inspector_compact_strip(frame, inner, insp, no_cost);
        return;
    }
    let w = usize::from(inner.width);
    let max_lbl = (w / 2).clamp(10, 22);
    let lbl = truncate_str(&insp.label, max_lbl);
    let sub_w = w.saturating_sub(lbl.chars().count() + 3);
    let mut lines: Vec<Line> = Vec::with_capacity(5);

    // Row 1: Selected item + concise subtitle
    let mut row1 = vec![Span::styled(lbl, theme::text_bold())];
    if sub_w >= 4 && !insp.subtitle.is_empty() {
        row1.push(Span::styled(" · ", theme::text_dim()));
        row1.push(Span::styled(
            truncate_str(&insp.subtitle, sub_w),
            theme::text_dim(),
        ));
    }
    lines.push(Line::from(row1));

    // Row 2: Share of scope + cost/tokens + requests
    let metric = if no_cost {
        format!("{} tok", format_tokens_short(insp.token_mix.total_tokens))
    } else {
        format_cost(insp.token_mix.total_cost)
    };
    lines.push(Line::from(vec![
        Span::styled("Share ", theme::text_dim()),
        Span::styled(
            format!("{:.1}%", insp.scope_share_pct),
            Style::default()
                .fg(theme::accent())
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" · {metric} · {} reqs", insp.token_mix.total_requests),
            theme::text(),
        ),
    ]));

    // Row 3: Compare delta (when active) + Avg/req economics
    if inner.height >= 3 {
        let (avg_primary, avg_suffix) = inspector_avg_req_text(&insp.token_mix, no_cost);
        let row3 = if let Some((ref delta, dcol)) = insp.compare_delta {
            vec![
                Span::styled("vs prior ", theme::text_dim()),
                Span::styled(
                    delta.clone(),
                    Style::default()
                        .fg(dcol)
                        .bg(theme::bg())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" · Avg/req {avg_primary}"), theme::text_dim()),
            ]
        } else {
            vec![
                Span::styled("Avg/req ", theme::text_dim()),
                Span::styled(avg_primary, theme::text_bold()),
                Span::styled(avg_suffix, theme::text_dim()),
            ]
        };
        lines.push(Line::from(row3));
    }

    // Row 4: Contextual summary
    if inner.height >= 4 {
        let summary = truncate_str(
            &inspector_fallback_insight(insp, no_cost),
            w.saturating_sub(2),
        );
        lines.push(Line::from(vec![
            Span::styled("▸ ", Style::default().fg(theme::cyan()).bg(theme::bg())),
            Span::styled(summary, theme::text()),
        ]));
    }

    // Row 5: Action hint
    if inner.height >= 5 {
        let hint = if insp.can_drill {
            "Enter: drill deeper · Esc: scope view"
        } else {
            "Esc: return to scope-wide view"
        };
        lines.push(Line::from(Span::styled(
            truncate_str(hint, w),
            theme::text_dim(),
        )));
    }

    frame.render_widget(Paragraph::new(lines), inner);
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

fn pace_compact_sessions_line(app: &App) -> Option<Line<'static>> {
    if app.bento.session_count == 0 {
        return None;
    }
    Some(Line::from(vec![
        Span::styled("Sessions ", theme::text_dim()),
        Span::styled(format!("{}", app.bento.session_count), theme::text_bold()),
        Span::styled(
            format!(
                " · avg {} tok/sess",
                format_tokens_short(app.bento.avg_session_tokens)
            ),
            theme::text_dim(),
        ),
    ]))
}

/// Render the Pace, Forecast & Deterministic Insights tile (default standalone mode).
#[cfg_attr(not(test), allow(dead_code))]
pub fn render_pace_forecast(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    render_pace_forecast_with_options(frame, area, app, hovered, false);
}

fn render_inspector_tile(frame: &mut Frame, area: Rect, app: &App, insp: &SelectedInspector) {
    let hovered_hdr = match app.hovered {
        Some(HoverTarget::InspectorDrill) => Some(InspectorHeaderAction::Drill),
        Some(HoverTarget::InspectorClear) => Some(InspectorHeaderAction::Clear),
        _ => None,
    };
    let title = Line::from(vec![
        Span::styled(" Inspect · ", theme::header()),
        Span::styled(
            insp.kind,
            Style::default()
                .fg(theme::accent())
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ", theme::header()),
    ]);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style(hovered_hdr.is_some()))
        .title(title)
        .style(theme::text());
    if let Some(ctrls) = inspector_pace_controls_builder(insp.can_drill, area.width) {
        block = block.title_top(ctrls.into_line(hovered_hdr.as_ref(), Alignment::Right));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height >= 2 && inner.width >= 18 {
        render_inspector_body(frame, inner, insp, app.no_cost);
    }
}

/// Render the Pace / Forecast tile (or Selected-Row Inspector when a table row is selected),
/// suppressing duplicate rhythm stats when the inline 24×7 Profile tile is already visible.
pub fn render_pace_forecast_with_options(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    _hovered: bool,
    inline_profile_visible: bool,
) {
    if let Some(insp) = selected_inspector(app) {
        render_inspector_tile(frame, area, app, &insp);
        return;
    }

    let pace_hovered = matches!(
        app.hovered,
        Some(
            HoverTarget::PaceBudget
                | HoverTarget::PaceSessions
                | HoverTarget::PaceStreak
                | HoverTarget::PacePeak
        )
    );
    let pace_focused = app.focused_pane == Some(crate::config::BentoPane::Pace);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style_focused(pace_hovered, pace_focused))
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

    // Row 3: Either Avg/req economics (when inline 24×7 Profile shows Peak/Wkday/p50/p90)
    // or Peak hour + weekday share + median/p90 session cost -> clicks to Fullscreen 24×7 Profile.
    if inner.height >= 3 {
        if inline_profile_visible {
            if let Some(line) = pace_row5_line(app) {
                lines.push(line);
            } else {
                lines.push(Line::from(Span::styled(
                    "No requests in scope",
                    theme::text_dim(),
                )));
            }
        } else {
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

    // Row 5 (when tall in sidebar): compact Session count/avg when inline profile is open, else Avg/req
    if inner.height >= 5 {
        let row5 = if inline_profile_visible {
            pace_compact_sessions_line(app)
        } else {
            pace_row5_line(app)
        };
        if let Some(line) = row5 {
            lines.push(line);
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

/// Resolve a left click inside the Pace & Forecast tile (default options).
#[cfg(test)]
#[must_use]
pub(crate) fn pace_hit(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    pace_hit_with_options(area, app, col, row, false)
}

/// Resolve a left click inside the Pace / Forecast or Selected-Row Inspector tile.
#[must_use]
pub(crate) fn pace_hit_with_options(
    area: Rect,
    app: &App,
    col: u16,
    row: u16,
    inline_profile_visible: bool,
) -> Option<BentoClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    if let Some(insp) = selected_inspector(app) {
        if let Some(ctrls) = (row == area.y)
            .then(|| inspector_pace_controls_builder(insp.can_drill, area.width))
            .flatten()
        {
            return match ctrls.hit_at(block_top_title_area(area), Alignment::Right, col, row) {
                Some(InspectorHeaderAction::Drill) => Some(BentoClick::DrillSelected),
                Some(InspectorHeaderAction::Clear) => Some(BentoClick::ClearSelection),
                None => None,
            };
        }
        return None;
    }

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
        return (!inline_profile_visible && rel_row == 1)
            .then_some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile));
    }
    if rel_row == 1 {
        return Some(BentoClick::OpenFullscreen(FullscreenView::Heatmap));
    }
    if !inline_profile_visible && inner.height >= 3 && rel_row == 2 {
        return Some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile));
    }
    None
}

/// Resolve pointer hover inside the Pace & Forecast tile (default options).
#[cfg(test)]
#[must_use]
pub(crate) fn pace_hover(area: Rect, app: &App, col: u16, row: u16) -> Option<HoverTarget> {
    pace_hover_with_options(area, app, col, row, false)
}

/// Resolve pointer hover inside the Pace / Forecast or Selected-Row Inspector tile.
#[must_use]
pub(crate) fn pace_hover_with_options(
    area: Rect,
    app: &App,
    col: u16,
    row: u16,
    inline_profile_visible: bool,
) -> Option<HoverTarget> {
    match pace_hit_with_options(area, app, col, row, inline_profile_visible) {
        Some(BentoClick::DrillSelected) => Some(HoverTarget::InspectorDrill),
        Some(BentoClick::ClearSelection) => Some(HoverTarget::InspectorClear),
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

fn today_velocity_layout(inner_width: usize) -> (usize, bool) {
    if inner_width >= 24 + Y_AXIS_GUTTER_WIDTH {
        (Y_AXIS_GUTTER_WIDTH, false)
    } else if inner_width >= 24 {
        (0, false)
    } else {
        (y_axis_gutter_width(inner_width, 12), true)
    }
}

fn velocity_tabs_builder(app: &App, tile_width: u16) -> LineBuilder<VelocityHeaderAction> {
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
    if tile_width >= 30 {
        b.push_raw(" [2] ", inactive_tab);
    } else {
        b.push_raw(" ", inactive_tab);
    }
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

    let title =
        velocity_tabs_builder(app, area.width).into_line(hovered_hdr.as_ref(), Alignment::Left);
    let focused = app.focused_pane == Some(crate::config::BentoPane::Velocity);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style_focused(hovered, focused))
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

fn append_footer_provider_legend<'a>(
    spans: &mut Vec<Span<'static>>,
    inner_width: usize,
    providers: impl Iterator<Item = Option<&'a str>>,
) {
    let used_w: usize = spans.iter().map(Span::width).sum();
    let rem_w = inner_width.saturating_sub(used_w + 3);
    if rem_w < 14 {
        return;
    }
    let legend = dominant_provider_legend_spans(providers, 3, rem_w);
    if !legend.is_empty() {
        spans.push(Span::styled(" · ", theme::text_dim()));
        spans.extend(legend);
    }
}

fn today_velocity_values(app: &App, use_tokens: bool, paired_2h: bool) -> Vec<(f64, Color)> {
    if paired_2h {
        (0..12)
            .map(|b| {
                let h0 = b * 2;
                let h1 = h0 + 1;
                let val = if use_tokens {
                    (app.bento.today_hourly_tokens[h0] + app.bento.today_hourly_tokens[h1]) as f64
                } else {
                    app.bento.today_hourly_cost[h0] + app.bento.today_hourly_cost[h1]
                };
                let pick = if use_tokens {
                    if app.bento.today_hourly_tokens[h0] >= app.bento.today_hourly_tokens[h1] {
                        h0
                    } else {
                        h1
                    }
                } else if app.bento.today_hourly_cost[h0] >= app.bento.today_hourly_cost[h1] {
                    h0
                } else {
                    h1
                };
                let color = match app.bento.today_hourly_dominant[pick].as_deref() {
                    Some(prov) => theme::provider_color(prov),
                    None => theme::cyan(),
                };
                (val, color)
            })
            .collect()
    } else {
        (0..24)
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
            .collect()
    }
}

fn today_velocity_footer(
    app: &App,
    values: &[(f64, Color)],
    hovered_slot: Option<usize>,
    paired_2h: bool,
    inner_width: usize,
) -> Line<'static> {
    if let Some(slot) = hovered_slot.filter(|&s| s < values.len()) {
        let (lbl, tok, cost) = if paired_2h {
            let h0 = slot * 2;
            let h1 = h0 + 1;
            (
                format!("{h0:02}–{h1:02}h · "),
                app.bento.today_hourly_tokens[h0] + app.bento.today_hourly_tokens[h1],
                app.bento.today_hourly_cost[h0] + app.bento.today_hourly_cost[h1],
            )
        } else {
            (
                format!("{slot:02}:00 · "),
                app.bento.today_hourly_tokens[slot],
                app.bento.today_hourly_cost[slot],
            )
        };
        let metric = if app.no_cost || cost <= 0.0 {
            format!("{} tok", format_tokens_short(tok))
        } else {
            format!("{} ({} tok)", format_cost(cost), format_tokens_short(tok))
        };
        return Line::from(vec![
            Span::styled(lbl, theme::text_dim()),
            Span::styled(metric, theme::text_bold()),
            Span::styled(" · click to inspect", theme::text_dim()),
        ]);
    }
    let peak_idx = values
        .iter()
        .enumerate()
        .max_by(|(_, (a, _)), (_, (b, _))| a.total_cmp(b))
        .filter(|(_, &(v, _))| v > 0.0)
        .map(|(i, _)| i);
    let peak_str = peak_idx.map_or_else(
        || "No activity today".to_string(),
        |idx| {
            if paired_2h {
                let h0 = idx * 2;
                let h1 = h0 + 1;
                let tok = app.bento.today_hourly_tokens[h0] + app.bento.today_hourly_tokens[h1];
                let cost = app.bento.today_hourly_cost[h0] + app.bento.today_hourly_cost[h1];
                let metric = if app.no_cost || cost <= 0.0 {
                    format_tokens_short(tok)
                } else {
                    format_cost(cost)
                };
                format!("Peak {h0:02}–{h1:02}h ({metric})")
            } else {
                let metric = if app.no_cost || app.bento.today_hourly_cost[idx] <= 0.0 {
                    format_tokens_short(app.bento.today_hourly_tokens[idx])
                } else {
                    format_cost(app.bento.today_hourly_cost[idx])
                };
                format!("Peak {idx:02}:00 ({metric})")
            }
        },
    );
    let mut spans = vec![
        Span::styled("Today hourly · ", theme::text_dim()),
        Span::styled(peak_str, theme::text()),
    ];
    append_footer_provider_legend(
        &mut spans,
        inner_width,
        app.bento.today_hourly_dominant.iter().map(Option::as_deref),
    );
    Line::from(spans)
}

fn render_today_velocity(frame: &mut Frame, inner: Rect, app: &App) {
    let use_tokens = app.no_cost || !app.bento.today_hourly_cost.iter().any(|&c| c > 0.0);
    let (gutter_w, paired_2h) = today_velocity_layout(usize::from(inner.width));
    let plot_w = usize::from(inner.width).saturating_sub(gutter_w);
    let values = today_velocity_values(app, use_tokens, paired_2h);
    let hovered_slot = match app.hovered {
        Some(HoverTarget::VelocityBar(slot)) if app.velocity_mode == VelocityMode::Today => {
            Some(slot)
        }
        _ => None,
    };

    let chart_h = usize::from(inner.height.saturating_sub(2)).max(1);
    let mut lines = render_vertical_bars_with_y_axis(
        &values,
        usize::from(inner.width),
        chart_h,
        gutter_w,
        !use_tokens,
        None,
        hovered_slot,
    );
    let x_ticks: &[&str] = if plot_w >= 20 {
        &["00h", "06h", "12h", "18h", "23h"]
    } else {
        &["00h", "12h", "23h"]
    };
    lines.push(Line::from(Span::styled(
        format!("{}{}", " ".repeat(gutter_w), axis_labels(plot_w, x_ticks)),
        theme::text_dim(),
    )));
    if inner.height >= 4 {
        lines.push(today_velocity_footer(
            app,
            &values,
            hovered_slot,
            paired_2h,
            usize::from(inner.width),
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn daily_trend_footer(
    trend: &[DailyTrendPoint],
    hovered_slot: Option<usize>,
    use_tokens: bool,
    inner_width: usize,
) -> Line<'static> {
    if let Some(point) = hovered_slot.and_then(|idx| trend.get(idx)) {
        let metric = if use_tokens {
            format!("{} tok", format_tokens_short(point.tokens))
        } else {
            format!(
                "{} ({} tok)",
                format_cost(point.cost),
                format_tokens_short(point.tokens)
            )
        };
        return Line::from(vec![
            Span::styled(
                format!("{} · ", point.date.format("%b %d")),
                theme::text_dim(),
            ),
            Span::styled(metric, theme::text_bold()),
            Span::styled(" · click to filter", theme::text_dim()),
        ]);
    }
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
    let mut spans = vec![
        Span::styled("Last 14d · ", theme::text_dim()),
        Span::styled(summary, theme::text()),
    ];
    append_footer_provider_legend(
        &mut spans,
        inner_width,
        trend.iter().map(|d| d.dominant_provider.as_deref()),
    );
    Line::from(spans)
}

fn render_daily_trend(frame: &mut Frame, inner: Rect, app: &App) {
    let trend = &app.bento.daily_trend;
    let use_tokens = app.no_cost || !trend.iter().any(|d| d.cost > 0.0);
    let gutter_w = y_axis_gutter_width(usize::from(inner.width), 14);
    let plot_w = usize::from(inner.width).saturating_sub(gutter_w);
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
    let mut lines = render_vertical_bars_with_y_axis(
        &values,
        usize::from(inner.width),
        chart_h,
        gutter_w,
        !use_tokens,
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
    lines.push(Line::from(Span::styled(
        format!(
            "{}{}",
            " ".repeat(gutter_w),
            axis_labels(plot_w, &[&first_lbl, &mid_lbl, &last_lbl])
        ),
        theme::text_dim(),
    )));
    if inner.height >= 4 {
        lines.push(daily_trend_footer(
            trend,
            hovered_slot,
            use_tokens,
            usize::from(inner.width),
        ));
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
    if inner.height < 3 || inner.width < 20 {
        return None;
    }
    let (gutter_w, count) = match app.velocity_mode {
        VelocityMode::Today => {
            let has_data = app.bento.today_hourly_tokens.iter().any(|&t| t > 0)
                || app.bento.today_hourly_cost.iter().any(|&c| c > 0.0);
            if !has_data {
                return None;
            }
            let (gw, paired_2h) = today_velocity_layout(usize::from(inner.width));
            (gw, if paired_2h { 12 } else { 24 })
        }
        VelocityMode::Daily14d => {
            if app.bento.daily_trend.iter().all(|d| d.tokens == 0) {
                return None;
            }
            let gw = y_axis_gutter_width(usize::from(inner.width), 14);
            (gw, app.bento.daily_trend.len())
        }
    };
    let gutter_u16 = u16::try_from(gutter_w).unwrap_or(u16::MAX);
    let plot_x = inner.x.saturating_add(gutter_u16);
    let plot_w = inner.width.saturating_sub(gutter_u16);
    if plot_w == 0 || !rect_contains(Rect::new(plot_x, inner.y, plot_w, chart_h), col, row) {
        return None;
    }
    let rel_x = usize::from(col - plot_x);
    vertical_bar_slot_at(usize::from(plot_w), count, rel_x)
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
            velocity_tabs_builder(app, area.width).hit_at(title_area, Alignment::Left, col, row)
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
            VelocityMode::Today => {
                let inner_w = usize::from(area.width.saturating_sub(2));
                let (_, paired_2h) = today_velocity_layout(inner_w);
                Some(BentoClick::OpenSpikeChart {
                    mode: SpikeViewMode::HourlyToday,
                    pinned_bucket: Some(if paired_2h { slot * 2 } else { slot }),
                })
            }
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
            velocity_tabs_builder(app, area.width).hit_at(title_area, Alignment::Left, col, row)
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
    tile_width: u16,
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
    let badge_min_w = if inline_profile_visible { 36 } else { 42 };
    if tile_width >= badge_min_w {
        b.push_raw(" [3] ", inactive_tab);
    } else {
        b.push_raw(" ", inactive_tab);
    }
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

    let tabs = bottom_right_tabs_builder(effective_mode, inline_profile_visible, area.width);
    let tabs_w = tabs.width();
    let title = tabs.into_line(hovered_hdr.as_ref(), Alignment::Left);
    let focused = app.focused_pane == Some(crate::config::BentoPane::BottomRight);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style_focused(hovered, focused))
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

    let shown = top_sessions_visible_rows(sessions.len(), inner.height);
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

    if let Some(overflow_line) = overflow_scroll_hint(sessions.len(), shown, scroll) {
        lines.push(overflow_line);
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

fn mini_heatmap_footer_line(
    weeks: usize,
    active_days: usize,
    hovered_cell_day: Option<(NaiveDate, Option<&HeatmapDay>)>,
    no_cost: bool,
) -> Line<'static> {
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
        Line::from(Span::styled(detail, theme::text()))
    } else {
        Line::from(vec![
            Span::styled(format!("Last {weeks}w · "), theme::text_dim()),
            Span::styled(format!("{active_days} active days"), theme::text_bold()),
        ])
    }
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
        lines.push(mini_heatmap_footer_line(
            weeks,
            active_days,
            hovered_cell_day,
            app.no_cost,
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn mini_rhythm_footer_line(
    peak_hour: Option<u8>,
    weekday_share_pct: f64,
    hovered_cell: Option<(usize, usize, u64)>,
) -> Line<'static> {
    if let Some((day_idx, hour_idx, tok)) = hovered_cell {
        let day_lbl = WEEKDAY_LABELS.get(day_idx).copied().unwrap_or("Day");
        Line::from(vec![
            Span::styled(format!("{day_lbl} {hour_idx:02}:00 · "), theme::text_dim()),
            Span::styled(
                format!("{} tok", format_tokens_short(tok)),
                theme::text_bold(),
            ),
        ])
    } else {
        let peak = peak_hour.map_or_else(|| "—".to_string(), |h| format!("{h:02}:00"));
        Line::from(vec![
            Span::styled("00..23 · Peak ", theme::text_dim()),
            Span::styled(peak, theme::text_bold()),
            Span::styled(
                format!(" · Wkday {weekday_share_pct:.0}%"),
                theme::text_dim(),
            ),
        ])
    }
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
        let hovered_detail = hovered_cell.map(|(d, h)| (d, h, matrix[d][h]));
        lines.push(mini_rhythm_footer_line(
            peak_hour,
            weekday_share_pct,
            hovered_detail,
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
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
        let tabs = bottom_right_tabs_builder(effective_mode, inline_profile_visible, area.width);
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

    match effective_mode {
        BottomRightMode::Sessions => {
            let shown = top_sessions_visible_rows(app.bento.top_sessions.len(), inner.height);
            let scroll = app
                .top_sessions_scroll
                .min(app.bento.top_sessions.len().saturating_sub(shown));
            let vis_idx = usize::from(row - inner.y);
            if vis_idx < shown && scroll.saturating_add(vis_idx) < app.bento.top_sessions.len() {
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
        let tabs = bottom_right_tabs_builder(effective_mode, inline_profile_visible, area.width);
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
        match effective_mode {
            BottomRightMode::Sessions => {
                let shown = top_sessions_visible_rows(app.bento.top_sessions.len(), inner.height);
                let scroll = app
                    .top_sessions_scroll
                    .min(app.bento.top_sessions.len().saturating_sub(shown));
                let vis_idx = usize::from(row - inner.y);
                let idx = scroll.saturating_add(vis_idx);
                if vis_idx < shown && idx < app.bento.top_sessions.len() {
                    return Some(HoverTarget::BottomRightSession(idx));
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
    /// `(filter_query, display_label, share_pct)`
    share_items: Vec<(String, String, f64)>,
}

fn inline_profile_snapshot(app: &App, complementary_clients: bool) -> InlineProfileSnapshot<'_> {
    let client_share_items = || -> Vec<(String, String, f64)> {
        app.bento
            .clients
            .iter()
            .take(6)
            .map(|c| (c.filter_query.clone(), c.label.clone(), c.share_pct))
            .collect()
    };
    if let Some(profile) = app.activity_profile.as_ref() {
        let share_items = if complementary_clients {
            client_share_items()
        } else {
            profile
                .providers
                .iter()
                .take(6)
                .map(|p| (p.name.clone(), p.name.clone(), p.share_pct))
                .collect()
        };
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
            share_items,
        };
    }

    let weekend_share_pct = if app.bento.peak_hour.is_some() {
        (100.0 - app.bento.weekday_share_pct).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let share_items = if complementary_clients {
        client_share_items()
    } else {
        app.bento
            .api_providers
            .iter()
            .take(6)
            .map(|p| (p.filter_query.clone(), p.label.clone(), p.share_pct))
            .collect()
    };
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
        share_items,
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
#[cfg_attr(not(test), allow(dead_code))]
pub fn render_inline_profile(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    render_inline_profile_with_options(frame, area, app, hovered, false, false);
}

/// Render the toggleable inline 24×7 Activity Profile & Session Shape Bento tile while
/// avoiding duplicate Streak or Breakdown data already visible on the dashboard.
pub fn render_inline_profile_with_options(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    hovered: bool,
    pace_visible: bool,
    complementary_clients: bool,
) {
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

    let focused = app.focused_pane == Some(crate::config::BentoPane::Profile);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(tile_border_style_focused(hovered, focused))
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

    let snap = inline_profile_snapshot(app, complementary_clients);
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
                include_top_share_line: sections.show_top_api_line,
                complementary_clients,
                include_rhythm_line: sections.matrix.height < 9,
                hide_streak: pace_visible,
                hovered: stats_hovered,
            },
        );
    }
    if let Some(div2) = sections.div2 {
        render_vertical_divider(frame, div2);
    }
    if let Some(api_area) = sections.api {
        render_inline_profile_shares(
            frame,
            api_area,
            &snap,
            app,
            complementary_clients,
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
    include_top_share_line: bool,
    complementary_clients: bool,
    include_rhythm_line: bool,
    hide_streak: bool,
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

    if !opts.hide_streak && lines.len() < max_rows && snap.active_streak_days > 0 {
        lines.push(Line::from(vec![
            Span::styled("Streak    ", theme::text_dim()),
            Span::styled(
                format!("{}d active", snap.active_streak_days),
                theme::text_bold(),
            ),
        ]));
    }

    if opts.include_top_share_line && lines.len() < max_rows && !snap.share_items.is_empty() {
        let prefix = if opts.complementary_clients {
            "Clients "
        } else {
            "APIs "
        };
        let summary: String = snap
            .share_items
            .iter()
            .take(3)
            .map(|(_, label, pct)| format!("{label} {pct:.0}%"))
            .collect::<Vec<_>>()
            .join(" · ");
        let max_w = usize::from(area.width).saturating_sub(prefix.chars().count() + 1);
        lines.push(Line::from(vec![
            Span::styled(prefix, theme::text_dim()),
            Span::styled(truncate_str(&summary, max_w), theme::text()),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), area);
}

fn render_inline_profile_shares(
    frame: &mut Frame,
    area: Rect,
    snap: &InlineProfileSnapshot<'_>,
    app: &App,
    complementary_clients: bool,
    hovered_row: Option<usize>,
) {
    let max_rows = usize::from(area.height);
    let mut lines: Vec<Line> = Vec::with_capacity(max_rows);
    let title = if complementary_clients {
        "Client Share"
    } else {
        "API Share"
    };
    lines.push(Line::from(Span::styled(title, theme::header())));

    if snap.share_items.is_empty() {
        let empty_msg = if complementary_clients {
            "No client data"
        } else {
            "No API data"
        };
        lines.push(Line::from(Span::styled(empty_msg, theme::text_dim())));
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }

    let total_w = usize::from(area.width);
    let label_w = (total_w / 3).clamp(9, 13);
    let pct_w = 5_usize;
    let bar_w = total_w.saturating_sub(label_w + pct_w + 2);

    for (idx, (query, label_raw, share_pct)) in snap
        .share_items
        .iter()
        .take(max_rows.saturating_sub(1))
        .enumerate()
    {
        let (is_filtered, is_dimmed) = if complementary_clients {
            (
                !app.disabled_providers.is_empty() && app.provider_enabled(query),
                !app.provider_enabled(query),
            )
        } else {
            let filtered = app
                .api_filter
                .as_deref()
                .is_some_and(|f| f.eq_ignore_ascii_case(query));
            (filtered, app.api_filter.is_some() && !filtered)
        };
        let row_bg = if hovered_row == Some(idx) {
            theme::surface_hover()
        } else {
            theme::bg()
        };
        let label = truncate_str(label_raw, label_w);
        let filled = ((share_pct / 100.0) * (bar_w as f64)).round() as usize;
        let filled = filled.min(bar_w);
        let empty = bar_w.saturating_sub(filled);
        let bar_color = if is_dimmed {
            theme::dim()
        } else if complementary_clients {
            breakdown_bar_color(idx)
        } else {
            theme::provider_color(label_raw)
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

/// Resolve a left click anywhere inside the inline Activity Profile tile (default API Share mode).
#[cfg(test)]
#[must_use]
pub(crate) fn profile_hit_at(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    profile_hit_at_with_options(area, app, col, row, false)
}

/// Resolve a left click inside the inline Activity Profile tile with complementary Breakdown mode.
#[must_use]
pub(crate) fn profile_hit_at_with_options(
    area: Rect,
    app: &App,
    col: u16,
    row: u16,
    complementary_clients: bool,
) -> Option<BentoClick> {
    if let Some(ctrl_click) = profile_hit(area, col, row) {
        return Some(ctrl_click);
    }
    let sections = inline_profile_sections(area)?;
    if let Some(api_area) = sections
        .api
        .filter(|&a| rect_contains(a, col, row) && row > a.y)
    {
        let idx = usize::from(row - api_area.y - 1);
        let snap = inline_profile_snapshot(app, complementary_clients);
        if let Some((query, _, _)) = snap.share_items.get(idx) {
            return Some(if complementary_clients {
                BentoClick::ToggleClientSolo(query.clone())
            } else {
                BentoClick::ToggleApiFilter(query.clone())
            });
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

/// Resolve pointer hover inside the inline Activity Profile tile (default API Share mode).
#[cfg(test)]
#[must_use]
pub(crate) fn profile_hover_at(area: Rect, app: &App, col: u16, row: u16) -> Option<HoverTarget> {
    profile_hover_at_with_options(area, app, col, row, false)
}

/// Resolve pointer hover inside the inline Activity Profile tile with complementary Breakdown mode.
#[must_use]
pub(crate) fn profile_hover_at_with_options(
    area: Rect,
    app: &App,
    col: u16,
    row: u16,
    complementary_clients: bool,
) -> Option<HoverTarget> {
    if !rect_contains(area, col, row) {
        return None;
    }
    if let Some(ctrl) = (row == area.y && area.width >= 36)
        .then(|| {
            profile_controls_builder().hit_at(
                block_top_title_area(area),
                Alignment::Right,
                col,
                row,
            )
        })
        .flatten()
    {
        return Some(HoverTarget::ProfileControl(ctrl));
    }
    if let Some(sections) = inline_profile_sections(area) {
        if let Some(api_area) = sections
            .api
            .filter(|&a| rect_contains(a, col, row) && row > a.y)
        {
            let idx = usize::from(row - api_area.y - 1);
            let snap = inline_profile_snapshot(app, complementary_clients);
            if idx < snap.share_items.len() {
                return Some(HoverTarget::ProfileApiRow(idx));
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
            breakdown_hit(area, &app, 8, 0),
            Some(BentoClick::SetBreakdownMode(BreakdownMode::Clients))
        );
        assert_eq!(
            breakdown_hit(area, &app, 17, 0),
            Some(BentoClick::SetBreakdownMode(BreakdownMode::ApiProviders))
        );
        assert!(matches!(
            breakdown_hit(area, &app, 5, 1),
            Some(BentoClick::ToggleClientSolo(_))
        ));

        let vel = Rect::new(0, 0, 58, 10);
        assert_eq!(
            velocity_hit(vel, &app, 8, 0),
            Some(BentoClick::SetVelocityMode(VelocityMode::Today))
        );
        assert_eq!(
            velocity_hit(vel, &app, 18, 0),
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
            velocity_hit(vel, &app, 20, 3),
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
        assert!(
            !br_footer.contains("[View all →]"),
            "duplicate footer expand pill must be removed: {br_footer:?}"
        );

        app.bottom_right_mode = BottomRightMode::Heatmap;
        terminal
            .draw(|f| render_bottom_right(f, br, &app, false))
            .unwrap();
        let buf = terminal.backend().buffer();
        let heat_top: String = (0..58).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(heat_top.contains("[Full ↗]"));
        let heat_footer: String = (0..58).map(|x| buf[(x, 8)].symbol()).collect();
        assert!(
            !heat_footer.contains("[Full ↗]"),
            "duplicate footer expand pill must be removed: {heat_footer:?}"
        );
        let heat_x = col_of(&heat_top, "[Full ↗]") + 2;
        assert_eq!(
            bottom_right_hit(br, &app, heat_x, 0),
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
        assert!(
            footer_row.contains("more"),
            "overflowing sessions should show a '+N more' hint: {footer_row:?}"
        );
        assert!(!footer_row.contains("[View all →]"));
        assert_eq!(
            bottom_right_hover_with_options(br_tall, &app, hdr_x, 0, false),
            Some(HoverTarget::BottomRightExpandHeader)
        );
        assert_eq!(
            bottom_right_hover_with_options(br_tall, &app, 8, 10, false),
            Some(HoverTarget::Tile(BentoTileId::BottomRight))
        );
        assert_eq!(
            bottom_right_hit_with_options(br_tall, &app, 8, 10, false),
            None
        );
        assert_eq!(
            bottom_right_hit_with_options(br_tall, &app, hdr_x, 0, false),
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

    fn row_text(buf: &ratatui::buffer::Buffer, y: u16, width: u16) -> String {
        (0..width).map(|x| buf[(x, y)].symbol()).collect()
    }

    fn col_in(row: &str, needle: &str) -> u16 {
        let idx = row
            .find(needle)
            .unwrap_or_else(|| panic!("missing {needle:?} in {row:?}"));
        u16::try_from(row[..idx].chars().count()).unwrap()
    }

    #[test]
    fn wave4_selection_inspector_swaps_mix_and_pace_tiles_and_clears() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        theme::set_theme(crate::config::TuiTheme::Dark);
        let mut app = App::new_sample(&Config::default(), Scope::Month);
        let mix = Rect::new(0, 0, 44, 7);
        let pace = Rect::new(0, 0, 44, 7);
        let mut terminal = Terminal::new(TestBackend::new(44, 7)).unwrap();

        // Scope-wide tiles without a selection.
        terminal
            .draw(|f| render_cache_mix(f, mix, &app, false))
            .unwrap();
        assert!(row_text(terminal.backend().buffer(), 0, 44).contains("Cache & Token Mix"));
        assert_eq!(cache_mix_hit(mix, &app, 40, 0), None);
        assert!(!row_text(terminal.backend().buffer(), 3, 44).contains("/req"));

        // Selecting a row switches both tiles into inspector mode.
        app.selected_row = Some(0);
        terminal
            .draw(|f| render_cache_mix(f, mix, &app, false))
            .unwrap();
        let top = row_text(terminal.backend().buffer(), 0, 44);
        assert!(top.contains("Mix ·"), "{top:?}");
        assert!(top.contains("[×]"), "{top:?}");
        let clear_x = col_in(&top, "[×]") + 1;
        assert_eq!(
            cache_mix_hit(mix, &app, clear_x, 0),
            Some(BentoClick::ClearSelection)
        );
        assert_eq!(
            cache_mix_hover(mix, &app, clear_x, 0),
            Some(HoverTarget::InspectorClear)
        );

        terminal
            .draw(|f| render_pace_forecast_with_options(f, pace, &app, false, false))
            .unwrap();
        let ptop = row_text(terminal.backend().buffer(), 0, 44);
        assert!(ptop.contains("Inspect · "), "{ptop:?}");
        assert!(ptop.contains("[Drill ↗]"), "{ptop:?}");
        let drill_x = col_in(&ptop, "[Drill ↗]") + 2;
        let pclear_x = col_in(&ptop, "[×]") + 1;
        assert_eq!(
            pace_hit_with_options(pace, &app, drill_x, 0, false),
            Some(BentoClick::DrillSelected)
        );
        assert_eq!(
            pace_hit_with_options(pace, &app, pclear_x, 0, false),
            Some(BentoClick::ClearSelection)
        );
        // Body rows never trigger scope-wide Pace actions while inspecting.
        assert_eq!(pace_hit_with_options(pace, &app, 6, 1, false), None);

        // Inspector also works on Sessions and History tabs.
        use crossterm::event::{KeyCode, KeyEvent};
        let press = |app: &mut App, c: char| {
            app.handle_key_for_test(KeyEvent::from(KeyCode::Char(c)));
        };
        press(&mut app, 'e');
        assert!(app.show_sessions);
        app.selected_row = Some(0);
        assert_eq!(selected_inspector(&app).map(|i| i.kind), Some("Session"));
        press(&mut app, 'e');
        press(&mut app, 'h');
        assert!(app.show_history);
        app.selected_row = Some(0);
        assert!(matches!(
            selected_inspector(&app).map(|i| i.kind),
            Some("Day" | "Week")
        ));
        press(&mut app, 'h');

        // Clearing restores scope-wide tiles.
        app.selected_row = None;
        assert!(selected_inspector(&app).is_none());
    }

    #[test]
    fn wave4_breakdown_overflow_slot_badges_and_velocity_pairing() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        theme::set_theme(crate::config::TuiTheme::Dark);
        let mut app = App::new_sample(&Config::default(), Scope::Month);
        let template = app.bento.clients[0].clone();
        while app.bento.clients.len() < 6 {
            let mut item = template.clone();
            item.filter_query = format!("{}-{}", template.filter_query, app.bento.clients.len());
            item.label = format!("{}-{}", template.label, app.bento.clients.len());
            app.bento.clients.push(item);
        }
        assert_eq!(breakdown_visible_rows(6, 3), 2);
        assert_eq!(breakdown_visible_rows(2, 3), 3);
        assert_eq!(top_sessions_visible_rows(12, 8), 7);

        let area = Rect::new(0, 0, 44, 5);
        let mut terminal = Terminal::new(TestBackend::new(44, 5)).unwrap();
        terminal
            .draw(|f| render_breakdown(f, area, &app, false))
            .unwrap();
        let buf = terminal.backend().buffer();
        assert!(row_text(buf, 0, 44).contains("[1]"));
        assert!(row_text(buf, 3, 44).contains("more"));
        // Overflow row is not a clickable client row.
        assert_eq!(breakdown_hit(area, &app, 6, 3), None);
        assert!(matches!(
            breakdown_hit(area, &app, 6, 2),
            Some(BentoClick::ToggleClientSolo(_))
        ));

        // Velocity and Bottom-Right carry [2] / [3] slot badges.
        let vel = Rect::new(0, 0, 58, 10);
        let mut vt = Terminal::new(TestBackend::new(58, 10)).unwrap();
        vt.draw(|f| render_velocity(f, vel, &app, false)).unwrap();
        assert!(row_text(vt.backend().buffer(), 0, 58).contains("[2]"));
        vt.draw(|f| render_bottom_right(f, vel, &app, false))
            .unwrap();
        assert!(row_text(vt.backend().buffer(), 0, 58).contains("[3]"));

        // Narrow Today velocity pairs hours into 12 two-hour bars with no clipping.
        assert_eq!(today_velocity_layout(22).1, true);
        assert_eq!(today_velocity_layout(24), (0, false));
        assert_eq!(today_velocity_layout(31), (Y_AXIS_GUTTER_WIDTH, false));
        let narrow = Rect::new(0, 0, 24, 10);
        let mut nt = Terminal::new(TestBackend::new(24, 10)).unwrap();
        nt.draw(|f| render_velocity(f, narrow, &app, false))
            .unwrap();
        assert!(matches!(
            velocity_hit(narrow, &app, 12, 2),
            Some(BentoClick::OpenSpikeChart {
                mode: SpikeViewMode::HourlyToday,
                pinned_bucket: Some(p),
            }) if p % 2 == 0
        ));

        // Wide Velocity renders a Y-axis gutter that ignores clicks.
        let wide = Rect::new(0, 0, 60, 10);
        let mut wt = Terminal::new(TestBackend::new(60, 10)).unwrap();
        wt.draw(|f| render_velocity(f, wide, &app, false)).unwrap();
        assert!(row_text(wt.backend().buffer(), 1, 60).contains('│'));
        assert_eq!(velocity_hit(wide, &app, 3, 2), None);
    }

    #[test]
    fn subscription_quota_tab_renders_rows_cycles_with_hotkey_and_ignores_row_clicks() {
        use crossterm::event::{KeyCode, KeyEvent};

        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        theme::set_theme(crate::config::TuiTheme::Dark);
        let mut app = App::new_sample(&Config::default(), Scope::Month);
        assert!(!app.quota.snapshots.is_empty());

        // The Quota tab appears once quota is known and is clickable.
        let area = Rect::new(0, 0, 50, 10);
        let mut terminal = Terminal::new(TestBackend::new(50, 10)).unwrap();
        terminal
            .draw(|f| render_breakdown(f, area, &app, false))
            .unwrap();
        let top = row_text(terminal.backend().buffer(), 0, 50);
        assert!(!top.contains("Quota"), "{top:?}");

        // The `1` hotkey now cleanly toggles Clients <-> APIs only.
        let press1 = |app: &mut App| {
            app.handle_key_for_test(KeyEvent::from(KeyCode::Char('1')));
        };
        press1(&mut app);
        assert_eq!(app.breakdown_mode, BreakdownMode::ApiProviders);
        press1(&mut app);
        assert_eq!(app.breakdown_mode, BreakdownMode::Clients);

        // Render the standalone Quota pane directly.
        terminal
            .draw(|f| render_quota_tile(f, area, &app, false))
            .unwrap();
        let buf = terminal.backend().buffer();
        let hdr = row_text(buf, 0, 50);
        assert!(hdr.contains("Quota") && hdr.contains("[↻]"), "{hdr:?}");
        let body: String = (1..9)
            .map(|y| row_text(buf, y, 50))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(body.contains("Codex"), "{body}");
        assert!(body.contains("AGY · Gemini"), "{body}");
        assert!(body.contains("AGY · Claude/GPT"), "{body}");
        assert!(body.contains("48%"), "{body}");
        assert!(body.contains("5h") && body.contains("week"), "{body}");
        // Shortest timescale (5h) precedes weekly for every group.
        let gem_5h = body
            .lines()
            .position(|l| l.contains("AGY · Gemini") && l.contains("5h"))
            .expect("gemini 5h");
        let gem_wk = body
            .lines()
            .position(|l| l.contains("AGY · Gemini") && l.contains("week"))
            .expect("gemini week");
        assert!(gem_5h < gem_wk, "{body}");

        // Wide panes show the full provider name (`Antigravity · Gemini Models`).
        let wide_area = Rect::new(0, 0, 82, 10);
        let mut wide_term = Terminal::new(TestBackend::new(82, 10)).unwrap();
        wide_term
            .draw(|f| render_quota_tile(f, wide_area, &app, false))
            .unwrap();
        let wide_body: String = (1..9)
            .map(|y| row_text(wide_term.backend().buffer(), y, 82))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            wide_body.contains("Antigravity · Gemini Models"),
            "{wide_body}"
        );
        assert!(
            wide_body.contains("Antigravity · Claude and GPT"),
            "{wide_body}"
        );
        assert_eq!(quota_hit(area, &app, 46, 0), Some(BentoClick::RefreshQuota));
        // Quota rows are informational: clicking them never filters anything.
        assert_eq!(quota_hit(area, &app, 6, 1), None);
        assert!(matches!(
            quota_hover(area, &app, 6, 1),
            Some(HoverTarget::Tile(BentoTileId::Quota))
        ));

        // Empty state explains where quota comes from.
        let mut bare = App::new_sample(&Config::default(), Scope::Month);
        bare.quota = crate::quota::QuotaReport::default();
        terminal
            .draw(|f| render_quota_tile(f, area, &bare, false))
            .unwrap();
        assert!(row_text(terminal.backend().buffer(), 1, 50).contains("No subscription quota"));

        // A signed-out CLI exposes a clickable `:login` row in the standalone Quota pane.
        let mut signed_out = App::new_sample(&Config::default(), Scope::Month);
        signed_out.quota = crate::quota::QuotaReport {
            snapshots: Vec::new(),
            errors: vec![
                "Antigravity: sign-in required (run `tokemon quota login` or `:login`)".to_string(),
            ],
        };
        terminal
            .draw(|f| render_quota_tile(f, area, &signed_out, false))
            .unwrap();
        assert!(row_text(terminal.backend().buffer(), 2, 50).contains(":login"));
        assert_eq!(
            quota_hover(area, &signed_out, 6, 2),
            Some(HoverTarget::BreakdownLogin)
        );
        assert_eq!(
            quota_hit(area, &signed_out, 6, 2),
            Some(BentoClick::OpenQuotaLogin(Some(
                crate::quota::QuotaAuthProvider::Antigravity
            )))
        );

        assert_eq!("quota".parse::<BreakdownMode>(), Ok(BreakdownMode::Quota));
        assert_eq!(BreakdownMode::Quota.to_string(), "quota");
    }
}
