use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use super::{intensity_level, provider_name};
use crate::config::TimezoneMode;
use crate::cost::PricingEngine;
use crate::display;
use crate::pacemaker;
use crate::render::{format_cache_hit, format_cost, format_tokens_short};
use crate::rollup;
use crate::timestamp;
use crate::tui::app::{App, FullscreenView, Scope};
use crate::tui::theme;
use crate::tui::widgets::activity_profile::percentile_f64;
use crate::types::{Record, SessionSummary};

/// Identifier for interactive Bento dashboard tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BentoTileId {
    CacheMix,
    Breakdown,
    PaceForecast,
    Velocity,
    BottomRight,
    Profile,
}

pub use crate::config::{BottomRightMode, BreakdownMode, InlineProfileMode, VelocityMode};

/// Click action resolved inside a Bento tile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BentoClick {
    SetBreakdownMode(BreakdownMode),
    ToggleClientSolo(String),
    FilterByText(String),
    SetVelocityMode(VelocityMode),
    SetBottomRightMode(BottomRightMode),
    OpenFullscreen(FullscreenView),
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
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DailyTrendPoint {
    pub date: NaiveDate,
    pub cost: f64,
    pub tokens: u64,
    pub requests: u64,
}

/// Precomputed multi-tile analytics backing the adaptive Bento dashboard.
#[derive(Debug, Clone, Default)]
pub struct BentoData {
    pub token_mix: TokenMixMetrics,
    pub clients: Vec<BreakdownItem>,
    pub api_providers: Vec<BreakdownItem>,
    pub today_hourly_tokens: [u64; 24],
    pub today_hourly_cost: [f64; 24],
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
                label: display::display_client(&client_id).into_owned(),
                ..Default::default()
            });
        client_entry.cost += cost;
        client_entry.tokens = client_entry.tokens.saturating_add(tok);
        client_entry.requests = client_entry.requests.saturating_add(1);
    }

    let mut api_map: BTreeMap<String, BreakdownAccum> = BTreeMap::new();
    let mut session_req_map: HashMap<&str, u64> = HashMap::new();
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
    let api_providers = finalize_breakdown(api_map, no_cost);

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
    let median_session_cost = percentile_f64(&session_costs, 0.50);
    let p90_session_cost = percentile_f64(&session_costs, 0.90);
    let mut req_counts: Vec<f64> = session_req_map.values().map(|&c| c as f64).collect();
    req_counts.sort_by(f64::total_cmp);
    let median_session_requests = percentile_f64(&req_counts, 0.50);
    let p90_session_requests = percentile_f64(&req_counts, 0.90);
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
    let mut rhythm_matrix = [[0_u64; 24]; 7];
    let mut daily_map: HashMap<NaiveDate, (f64, u64, u64)> = HashMap::new();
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
        }

        let day = daily_map.entry(date).or_insert((0.0, 0, 0));
        day.0 += cost;
        day.1 = day.1.saturating_add(tok);
        day.2 = day.2.saturating_add(1);
    }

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
            DailyTrendPoint {
                date,
                cost,
                tokens,
                requests,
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
        projected_scope_cost,
        insight_hint,
    }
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

/// Render the Cache & Token Mix tile in the right sidebar.
pub fn render_cache_mix(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(tile_border_style(hovered))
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
    let mut row1 = build_token_mix_bar(mix, bar_w);
    let cache_color = cache_hit_color(mix);
    row1.push(Span::styled(
        suffix,
        Style::default()
            .fg(cache_color)
            .bg(theme::bg())
            .add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::from(row1));

    // Row 2: Compact color-coded legend (% shares)
    let tot = mix.total_tokens as f64;
    let in_pct = (mix.input as f64 / tot) * 100.0;
    let cache_read_pct = (mix.cache_read as f64 / tot) * 100.0;
    let cache_write_pct = (mix.cache_write as f64 / tot) * 100.0;
    let out_pct = (mix.output as f64 / tot) * 100.0;
    let mut legend = vec![
        Span::styled("■", Style::default().fg(theme::accent()).bg(theme::bg())),
        Span::styled(format!("In {in_pct:.0}% "), theme::text_dim()),
        Span::styled("■", Style::default().fg(theme::green()).bg(theme::bg())),
        Span::styled(format!("CR {cache_read_pct:.0}% "), theme::text_dim()),
        Span::styled("■", Style::default().fg(theme::yellow()).bg(theme::bg())),
        Span::styled(format!("CW {cache_write_pct:.0}% "), theme::text_dim()),
        Span::styled("■", Style::default().fg(theme::cyan()).bg(theme::bg())),
        Span::styled(format!("Out {out_pct:.0}%"), theme::text_dim()),
    ];
    if mix.thinking > 0 && inner.width >= 38 {
        let th_pct = (mix.thinking as f64 / tot) * 100.0;
        legend.push(Span::styled(" ", theme::text_dim()));
        legend.push(Span::styled(
            "■",
            Style::default().fg(theme::red()).bg(theme::bg()),
        ));
        legend.push(Span::styled(format!("Th {th_pct:.0}%"), theme::text_dim()));
    }
    lines.push(Line::from(legend));

    // Row 3: Dollar economics (savings + $/1M tok) or token efficiency in --no-cost
    if inner.height >= 3 {
        lines.push(cache_mix_economics_line(mix, app.no_cost));
    }

    // Row 4: Output/Input ratio + Thinking share + Unpriced note
    if inner.height >= 4 {
        lines.push(cache_mix_ratio_line(mix, app.no_cost));
    }

    frame.render_widget(Paragraph::new(lines), inner);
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

fn build_token_mix_bar(mix: &TokenMixMetrics, width: usize) -> Vec<Span<'static>> {
    if width == 0 || mix.total_tokens == 0 {
        return Vec::new();
    }
    let segments = [
        (mix.input, theme::accent()),
        (mix.cache_read, theme::green()),
        (mix.cache_write, theme::yellow()),
        (mix.output, theme::cyan()),
        (mix.thinking, theme::red()),
    ];
    let tot = mix.total_tokens as f64;
    let mut counts = [0_usize; 5];
    let mut assigned = 0_usize;
    for (i, (val, _)) in segments.iter().enumerate() {
        if *val > 0 {
            let w = (((*val as f64) / tot) * (width as f64)).round() as usize;
            let clamped = w.max(1).min(width.saturating_sub(assigned));
            counts[i] = clamped;
            assigned = assigned.saturating_add(clamped);
        }
    }
    // Fill rounding remainder onto the largest segment
    if assigned < width {
        if let Some((best_i, _)) = segments.iter().enumerate().max_by_key(|&(_, (v, _))| v) {
            counts[best_i] = counts[best_i].saturating_add(width - assigned);
        }
    }

    segments
        .iter()
        .enumerate()
        .filter(|&(i, _)| counts[i] > 0)
        .map(|(i, &(_, color))| {
            Span::styled(
                "█".repeat(counts[i]),
                Style::default().fg(color).bg(theme::bg()),
            )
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
        theme::red()
    }
}

// ── Tile 2: Clients / API Providers Breakdown ─────────────────────────────

const CLIENTS_TAB: &str = "Clients";
const APIS_TAB: &str = "APIs";

/// Render the clickable Client / API-Provider Spend Mix tile.
pub fn render_breakdown(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    let active_tab = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let inactive_tab = theme::text_dim();

    let title = Line::from(vec![
        Span::styled(" ", theme::text_dim()),
        Span::styled(
            CLIENTS_TAB,
            if app.breakdown_mode == BreakdownMode::Clients {
                active_tab
            } else {
                inactive_tab
            },
        ),
        Span::styled(" │ ", theme::text_dim()),
        Span::styled(
            APIS_TAB,
            if app.breakdown_mode == BreakdownMode::ApiProviders {
                active_tab
            } else {
                inactive_tab
            },
        ),
        Span::styled(" ", theme::text_dim()),
    ]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(tile_border_style(hovered))
        .title(title)
        .style(theme::text());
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
    let total_w = usize::from(inner.width);
    let label_w = (total_w / 3).clamp(10, 14);
    let val_w = 8_usize;
    let pct_w = 5_usize;
    let bar_w = total_w.saturating_sub(label_w + val_w + pct_w + 3);
    let filter_lower = app.applied_filter.to_lowercase();

    let lines: Vec<Line> = items
        .iter()
        .take(max_rows)
        .enumerate()
        .map(|(idx, item)| {
            render_breakdown_row(app, idx, item, &filter_lower, label_w, bar_w, val_w)
        })
        .collect();

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_breakdown_row(
    app: &App,
    idx: usize,
    item: &BreakdownItem,
    filter_lower: &str,
    label_w: usize,
    bar_w: usize,
    val_w: usize,
) -> Line<'static> {
    let is_active_filter = match app.breakdown_mode {
        BreakdownMode::Clients => {
            !app.disabled_providers.is_empty() && app.provider_enabled(&item.filter_query)
        }
        BreakdownMode::ApiProviders => {
            !filter_lower.is_empty()
                && (filter_lower == item.filter_query.to_lowercase()
                    || filter_lower == item.label.to_lowercase())
        }
    };
    let is_dimmed =
        app.breakdown_mode == BreakdownMode::Clients && !app.provider_enabled(&item.filter_query);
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
    } else {
        breakdown_bar_color(idx)
    };
    let name_style = if is_active_filter {
        Style::default()
            .fg(theme::yellow())
            .bg(theme::bg())
            .add_modifier(Modifier::BOLD)
    } else if is_dimmed {
        theme::text_dim()
    } else {
        theme::text()
    };
    let val_style = if is_dimmed {
        theme::text_dim()
    } else {
        theme::text_bold()
    };
    Line::from(vec![
        Span::styled(format!("{name:<label_w$}"), name_style),
        Span::styled(" ", theme::text_dim()),
        Span::styled(
            "█".repeat(filled),
            Style::default().fg(bar_color).bg(theme::bg()),
        ),
        Span::styled(
            "░".repeat(empty),
            Style::default().fg(theme::border_color()).bg(theme::bg()),
        ),
        Span::styled(format!(" {:>3.0}%", item.share_pct), theme::text_dim()),
        Span::styled(format!(" {val_text:>val_w$}"), val_style),
    ])
}

fn active_breakdown_items(app: &App) -> &[BreakdownItem] {
    match app.breakdown_mode {
        BreakdownMode::Clients => &app.bento.clients,
        BreakdownMode::ApiProviders => &app.bento.api_providers,
    }
}

/// Resolve a left click inside the Breakdown tile (header tabs or clickable filter rows).
#[must_use]
pub(crate) fn breakdown_hit(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    // Top border: "─ Clients │ APIs ─"
    if row == area.y {
        let rel = col.saturating_sub(area.x);
        // x+1 = ' ', x+2..x+9 = "Clients", x+9..x+12 = " │ ", x+12..x+16 = "APIs"
        if (1..=9).contains(&rel) {
            return Some(BentoClick::SetBreakdownMode(BreakdownMode::Clients));
        }
        if (11..=17).contains(&rel) {
            return Some(BentoClick::SetBreakdownMode(BreakdownMode::ApiProviders));
        }
        return None;
    }
    // Body rows: click a client/API row to toggle filtering by it
    let inner_top = area.y.saturating_add(1);
    let inner_bottom = area.y.saturating_add(area.height.saturating_sub(1));
    if row >= inner_top
        && row < inner_bottom
        && col > area.x
        && col < area.x.saturating_add(area.width).saturating_sub(1)
    {
        let idx = usize::from(row - inner_top);
        let items = active_breakdown_items(app);
        if let Some(item) = items.get(idx) {
            return Some(match app.breakdown_mode {
                BreakdownMode::Clients => BentoClick::ToggleClientSolo(item.filter_query.clone()),
                BreakdownMode::ApiProviders => BentoClick::FilterByText(item.label.clone()),
            });
        }
    }
    None
}

fn breakdown_bar_color(idx: usize) -> Color {
    match idx % 5 {
        0 => theme::accent(),
        1 => theme::cyan(),
        2 => theme::green(),
        3 => theme::yellow(),
        _ => theme::red(),
    }
}

// ── Tile 3: Pace, Forecast & Insights ─────────────────────────────────────

fn format_bento_burn_rate(rate: &pacemaker::BurnRate, no_cost: bool) -> String {
    if !rate.is_active() {
        return "idle".to_string();
    }
    if no_cost || rate.cost_per_hour <= 0.0 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rounded_tpm = rate.tokens_per_min.max(0.0).round() as u64;
        return format!("{}/m", format_tokens_short(rounded_tpm));
    }
    pacemaker::format_burn_rate(rate)
}

fn pace_live_line(app: &App) -> Line<'static> {
    let mut row1 = Vec::new();
    if app.burn_rate.is_active() {
        row1.push(Span::styled(
            "● LIVE ",
            Style::default()
                .fg(theme::green())
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
        ));
        row1.push(Span::styled(
            format_bento_burn_rate(&app.burn_rate, app.no_cost),
            theme::text_bold(),
        ));
    } else if app.today_active_pace.is_active() {
        row1.push(Span::styled("Pace ", theme::text_dim()));
        row1.push(Span::styled(
            format_bento_burn_rate(&app.today_active_pace, app.no_cost),
            theme::text(),
        ));
    } else {
        row1.push(Span::styled("Idle · no active burn", theme::text_dim()));
    }
    if app.active_session_count > 0 {
        row1.push(Span::styled(
            format!(" · {} active", app.active_session_count),
            Style::default().fg(theme::green()).bg(theme::bg()),
        ));
    }
    Line::from(row1)
}

fn pace_projected_spans(app: &App) -> Vec<Span<'static>> {
    if let Some(proj) = app.bento.projected_scope_cost {
        let scope_word = match app.scope {
            Scope::Today => "today",
            Scope::Week => "week",
            Scope::Month => "month",
            Scope::AllTime => "period",
        };
        vec![
            Span::styled(format!("Projected {scope_word} "), theme::text_dim()),
            Span::styled(
                format!("~{}", format_cost(proj)),
                Style::default()
                    .fg(theme::accent())
                    .bg(theme::bg())
                    .add_modifier(Modifier::BOLD),
            ),
        ]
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

fn cache_warmth_color(remaining_secs: u64) -> Color {
    if remaining_secs <= 30 {
        theme::red()
    } else if remaining_secs <= 90 {
        theme::yellow()
    } else {
        theme::green()
    }
}

fn pace_warmth_spans(app: &App, compact: bool) -> Option<Vec<Span<'static>>> {
    let warmth = app.cache_warmth.as_ref()?;
    let mins = warmth.remaining_secs / 60;
    let secs = warmth.remaining_secs % 60;
    let color = cache_warmth_color(warmth.remaining_secs);
    let label = if compact {
        format!("⏱ {mins:02}:{secs:02}")
    } else {
        match warmth.rebuild_cost_usd {
            Some(c) if c >= 0.005 => format!("Cache {mins:02}:{secs:02} (~{})", format_cost(c)),
            _ => format!("Cache {mins:02}:{secs:02}"),
        }
    };
    Some(vec![Span::styled(
        label,
        Style::default()
            .fg(color)
            .bg(theme::bg())
            .add_modifier(Modifier::BOLD),
    )])
}

fn pace_budget_spans(app: &App) -> Option<Vec<Span<'static>>> {
    let budget = super::budget_bar::active_budget(app)?;
    let pct = budget.utilization_pct();
    let color = super::budget_bar::gauge_color(pct);
    Some(vec![
        Span::styled("Budget ", theme::text_dim()),
        Span::styled(
            format!("{pct:.0}%"),
            Style::default()
                .fg(color)
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                " ({}/{})",
                format_cost(budget.spent),
                format_cost(budget.limit)
            ),
            theme::text_dim(),
        ),
    ])
}

fn pace_budget_gauge_line(app: &App, width: usize) -> Option<Line<'static>> {
    let budget = super::budget_bar::active_budget(app)?;
    let pct = budget.utilization_pct();
    let color = super::budget_bar::gauge_color(pct);
    let prefix = "Budget ";
    let suffix = format!(" {pct:.0}%");
    let bar_w = width.saturating_sub(prefix.chars().count() + suffix.chars().count());
    if bar_w < 6 {
        return pace_budget_spans(app).map(Line::from);
    }
    let filled = ((pct.clamp(0.0, 100.0) / 100.0) * (bar_w as f64)).round() as usize;
    let filled = filled.min(bar_w);
    let empty = bar_w.saturating_sub(filled);
    Some(Line::from(vec![
        Span::styled(prefix, theme::text_dim()),
        Span::styled(
            "█".repeat(filled),
            Style::default().fg(color).bg(theme::bg()),
        ),
        Span::styled(
            "░".repeat(empty),
            Style::default().fg(theme::border_color()).bg(theme::bg()),
        ),
        Span::styled(
            suffix,
            Style::default()
                .fg(color)
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
        ),
    ]))
}

fn render_pace_compact_strip(frame: &mut Frame, inner: Rect, app: &App) {
    let wide = inner.width >= 74;
    let sep = if wide { "  │  " } else { " · " };
    let mut row1 = if wide {
        pace_live_line(app).spans
    } else if app.burn_rate.is_active() {
        vec![
            Span::styled(
                "● LIVE ",
                Style::default()
                    .fg(theme::green())
                    .bg(theme::bg())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if app.no_cost || app.burn_rate.cost_per_hour <= 0.0 {
                    format_bento_burn_rate(&app.burn_rate, true)
                } else {
                    format!("{}/hr", format_cost(app.burn_rate.cost_per_hour))
                },
                theme::text_bold(),
            ),
        ]
    } else {
        pace_live_line(app).spans
    };

    row1.push(Span::styled(sep, theme::text_dim()));
    if wide {
        row1.extend(pace_projected_spans(app));
    } else if let Some(proj) = app.bento.projected_scope_cost {
        row1.push(Span::styled("Proj ", theme::text_dim()));
        row1.push(Span::styled(
            format!("~{}", format_cost(proj)),
            Style::default()
                .fg(theme::accent())
                .bg(theme::bg())
                .add_modifier(Modifier::BOLD),
        ));
    } else {
        row1.extend(pace_projected_spans(app));
    }

    if let Some(warm_spans) = pace_warmth_spans(app, !wide) {
        let used_w: usize = row1.iter().map(|s| s.content.chars().count()).sum();
        let need_w: usize = warm_spans.iter().map(|s| s.content.chars().count()).sum();
        if used_w + sep.chars().count() + need_w <= usize::from(inner.width) {
            row1.push(Span::styled(sep, theme::text_dim()));
            row1.extend(warm_spans);
        }
    }

    if app.bento.active_streak_days > 0 {
        let used_w: usize = row1.iter().map(|s| s.content.chars().count()).sum();
        let streak_txt = if wide {
            format!("Streak {}d", app.bento.active_streak_days)
        } else {
            format!("{}d streak", app.bento.active_streak_days)
        };
        if used_w + sep.chars().count() + streak_txt.chars().count() <= usize::from(inner.width) {
            row1.push(Span::styled(sep, theme::text_dim()));
            row1.push(Span::styled(streak_txt, theme::text_bold()));
        }
    }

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
    let row2 = Line::from(vec![
        Span::styled("Peak ", theme::text_dim()),
        Span::styled(peak, theme::text_bold()),
        Span::styled(
            format!(" · Wkday {:.0}%{sep}", app.bento.weekday_share_pct),
            theme::text_dim(),
        ),
        Span::styled("▸ ", Style::default().fg(theme::cyan()).bg(theme::bg())),
        Span::styled(hint, theme::text()),
    ]);

    frame.render_widget(Paragraph::new(vec![Line::from(row1), row2]), inner);
}

fn pace_row5_line(app: &App, width: usize) -> Option<Line<'static>> {
    if let Some(warm_spans) = pace_warmth_spans(app, width < 38) {
        let mut spans = warm_spans;
        if let Some(budget) = super::budget_bar::active_budget(app) {
            let pct = budget.utilization_pct();
            let extra = format!(" · Budget {pct:.0}%");
            let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
            if used + extra.chars().count() <= width {
                spans.push(Span::styled(extra, theme::text_dim()));
            }
        }
        return Some(Line::from(spans));
    }
    if let Some(gauge) = pace_budget_gauge_line(app, width) {
        return Some(gauge);
    }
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
    (!spans.is_empty()).then(|| Line::from(spans))
}

/// Render the Pace, Forecast & Deterministic Insights tile.
pub fn render_pace_forecast(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(tile_border_style(hovered))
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
    let mut row1 = pace_live_line(app).spans;
    if inner.height < 5 {
        if let Some(warm_spans) = pace_warmth_spans(app, inner.width < 56) {
            let used: usize = row1.iter().map(|s| s.content.chars().count()).sum();
            let need: usize = warm_spans.iter().map(|s| s.content.chars().count()).sum();
            if used + 3 + need <= usize::from(inner.width) {
                row1.push(Span::styled(" · ", theme::text_dim()));
                row1.extend(warm_spans);
            }
        }
    }
    if inner.width >= 56 && app.bento.active_streak_days > 0 {
        let used: usize = row1.iter().map(|s| s.content.chars().count()).sum();
        let streak = format!("{}d", app.bento.active_streak_days);
        if used + 10 + streak.len() <= usize::from(inner.width) {
            row1.push(Span::styled(" · Streak ", theme::text_dim()));
            row1.push(Span::styled(streak, theme::text_bold()));
        }
    }
    lines.push(Line::from(row1));

    // Row 2: Projected end-of-period spend (or scope totals in AllTime/--no-cost)
    let mut row2 = pace_projected_spans(app);
    if inner.width >= 56 {
        if let Some(best) = pace_best_day_text(app) {
            row2.push(Span::styled(" · Best day ", theme::text_dim()));
            row2.push(Span::styled(best, theme::text()));
        }
    }
    lines.push(Line::from(row2));

    // Row 3: Peak hour + weekday share + median/p90 session cost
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

    // Row 5 (when tall in sidebar): Live cache countdown, budget gauge, or Streak + best day
    if inner.height >= 5 {
        if let Some(line) = pace_row5_line(app, usize::from(inner.width)) {
            lines.push(line);
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

// ── Bottom-Left Tile: Velocity (Today Hourly / 14d Daily Trend) ───────────

/// Render the bottom-left Velocity chart tile (`[Today] │ [14d]` + `[↗]`).
pub fn render_velocity(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    let active_tab = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let inactive_tab = theme::text_dim();

    let title = Line::from(vec![
        Span::styled(" ", theme::text_dim()),
        Span::styled(
            "Today",
            if app.velocity_mode == VelocityMode::Today {
                active_tab
            } else {
                inactive_tab
            },
        ),
        Span::styled(" │ ", theme::text_dim()),
        Span::styled(
            "14d Trend",
            if app.velocity_mode == VelocityMode::Daily14d {
                active_tab
            } else {
                inactive_tab
            },
        ),
        Span::styled(" ", theme::text_dim()),
    ]);
    let expand_title = Line::from(Span::styled(" [↗] ", theme::text_dim())).right_aligned();

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(tile_border_style(hovered))
        .title(title)
        .title_top(expand_title)
        .style(theme::text());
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
    let values: Vec<f64> = if app.no_cost {
        app.bento
            .today_hourly_tokens
            .iter()
            .map(|&t| t as f64)
            .collect()
    } else {
        let any_cost = app.bento.today_hourly_cost.iter().any(|&c| c > 0.0);
        if any_cost {
            app.bento.today_hourly_cost.to_vec()
        } else {
            app.bento
                .today_hourly_tokens
                .iter()
                .map(|&t| t as f64)
                .collect()
        }
    };

    let chart_h = usize::from(inner.height.saturating_sub(2)).max(1);
    let bar_lines = render_vertical_bars(&values, usize::from(inner.width), chart_h, theme::cyan());

    let peak_idx = values
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.total_cmp(b))
        .filter(|(_, &v)| v > 0.0)
        .map(|(i, _)| i);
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

    let mut lines = bar_lines;
    lines.push(Line::from(Span::styled(
        axis_labels(
            usize::from(inner.width),
            &["00h", "06h", "12h", "18h", "23h"],
        ),
        theme::text_dim(),
    )));
    if inner.height >= 4 {
        lines.push(Line::from(vec![
            Span::styled("Today hourly · ", theme::text_dim()),
            Span::styled(peak_str, theme::text()),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_daily_trend(frame: &mut Frame, inner: Rect, app: &App) {
    let trend = &app.bento.daily_trend;
    let use_tokens = app.no_cost || !trend.iter().any(|d| d.cost > 0.0);
    let values: Vec<f64> = trend
        .iter()
        .map(|d| if use_tokens { d.tokens as f64 } else { d.cost })
        .collect();
    let selected_idx = app
        .custom_range
        .as_ref()
        .filter(|r| !r.all_time && r.since == r.until)
        .and_then(|r| trend.iter().position(|d| d.date == r.since));

    let chart_h = usize::from(inner.height.saturating_sub(2)).max(1);
    let bar_lines = render_vertical_bars_with_selected(
        &values,
        usize::from(inner.width),
        chart_h,
        theme::accent(),
        selected_idx,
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

    let mut lines = bar_lines;
    lines.push(Line::from(Span::styled(
        axis_labels(usize::from(inner.width), &[&first_lbl, &mid_lbl, &last_lbl]),
        theme::text_dim(),
    )));
    if inner.height >= 4 {
        lines.push(Line::from(vec![
            Span::styled("Last 14d · ", theme::text_dim()),
            Span::styled(summary, theme::text()),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn vertical_bar_geometry(width: usize, col_count: usize) -> Option<(usize, usize, usize, usize)> {
    if col_count == 0 || width == 0 {
        return None;
    }
    let cell_w = (width / col_count).max(1);
    let bar_chars = if cell_w >= 3 { cell_w - 1 } else { 1 };
    let gap_chars = cell_w.saturating_sub(bar_chars);
    let used_w = col_count * cell_w;
    let pad_left = width.saturating_sub(used_w) / 2;
    Some((cell_w, bar_chars, gap_chars, pad_left))
}

fn vertical_bar_slot_at(width: usize, col_count: usize, rel_x: usize) -> Option<usize> {
    let (cell_w, _, _, pad_left) = vertical_bar_geometry(width, col_count)?;
    let offset = rel_x.checked_sub(pad_left)?;
    let slot = offset / cell_w;
    (slot < col_count).then_some(slot)
}

fn render_vertical_bars(
    values: &[f64],
    width: usize,
    height: usize,
    color: Color,
) -> Vec<Line<'static>> {
    render_vertical_bars_with_selected(values, width, height, color, None)
}

fn render_vertical_bars_with_selected(
    values: &[f64],
    width: usize,
    height: usize,
    color: Color,
    selected_idx: Option<usize>,
) -> Vec<Line<'static>> {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let Some((_, bar_chars, gap_chars, pad_left)) = vertical_bar_geometry(width, values.len())
    else {
        return vec![Line::from(""); height];
    };
    if height == 0 {
        return Vec::new();
    }
    let max_val = values.iter().copied().fold(0.0_f64, f64::max);
    let col_count = values.len();

    let mut rows = Vec::with_capacity(height);
    for row_idx in 0..height {
        let row_from_bottom = height - 1 - row_idx;
        let mut spans = Vec::with_capacity(col_count * 2 + 1);
        if pad_left > 0 {
            spans.push(Span::styled(" ".repeat(pad_left), theme::text()));
        }
        for (slot_idx, &val) in values.iter().enumerate() {
            let norm = if max_val > 0.0 {
                (val / max_val) * (height as f64)
            } else {
                0.0
            };
            let fill = (norm - row_from_bottom as f64).clamp(0.0, 1.0);
            let ch = if fill <= 0.0 {
                if row_from_bottom == 0 && max_val > 0.0 {
                    '·'
                } else {
                    ' '
                }
            } else {
                let idx = ((fill * 8.0).ceil() as usize).saturating_sub(1).min(7);
                BLOCKS[idx]
            };
            let bar_color = if selected_idx == Some(slot_idx) {
                theme::yellow()
            } else {
                color
            };
            let style = if ch == ' ' || (ch == '·' && selected_idx != Some(slot_idx)) {
                Style::default().fg(theme::border_color()).bg(theme::bg())
            } else {
                Style::default().fg(bar_color).bg(theme::bg())
            };
            spans.push(Span::styled(
                std::iter::repeat_n(ch, bar_chars).collect::<String>(),
                style,
            ));
            if gap_chars > 0 {
                spans.push(Span::styled(" ".repeat(gap_chars), theme::text()));
            }
        }
        rows.push(Line::from(spans));
    }
    rows
}

fn axis_labels(width: usize, labels: &[&str]) -> String {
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

/// Resolve a left click inside the Velocity tile (`Today`, `14d Trend`, `[↗]`, or a 14d bar).
#[must_use]
pub(crate) fn velocity_hit(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    if row == area.y {
        let rel = col.saturating_sub(area.x);
        let right_dist = area.x.saturating_add(area.width).saturating_sub(col);
        if right_dist <= 6 {
            return Some(BentoClick::OpenFullscreen(FullscreenView::SpikeChart));
        }
        if (1..=7).contains(&rel) {
            return Some(BentoClick::SetVelocityMode(VelocityMode::Today));
        }
        if (9..=20).contains(&rel) {
            return Some(BentoClick::SetVelocityMode(VelocityMode::Daily14d));
        }
        return None;
    }
    if app.velocity_mode == VelocityMode::Daily14d && !app.bento.daily_trend.is_empty() {
        let inner = Block::default().borders(Borders::ALL).inner(area);
        let chart_h = inner.height.saturating_sub(2).max(1);
        if inner.height >= 3
            && inner.width >= 20
            && rect_contains(Rect::new(inner.x, inner.y, inner.width, chart_h), col, row)
        {
            let rel_x = usize::from(col - inner.x);
            if let Some(slot) =
                vertical_bar_slot_at(usize::from(inner.width), app.bento.daily_trend.len(), rel_x)
            {
                return app
                    .bento
                    .daily_trend
                    .get(slot)
                    .map(|p| BentoClick::SelectDate(p.date));
            }
        }
    }
    None
}

// ── Bottom-Right Tile: Sessions / Mini Heatmap / 24×7 Rhythm ──────────────

/// Render the bottom-right interactive tile (`[Sessions] │ [Heatmap] │ [24×7]` + `[↗]`).
pub fn render_bottom_right(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    let active_tab = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let inactive_tab = theme::text_dim();

    let title = Line::from(vec![
        Span::styled(" ", theme::text_dim()),
        Span::styled(
            "Sessions",
            if app.bottom_right_mode == BottomRightMode::Sessions {
                active_tab
            } else {
                inactive_tab
            },
        ),
        Span::styled(" │ ", theme::text_dim()),
        Span::styled(
            "Heatmap",
            if app.bottom_right_mode == BottomRightMode::Heatmap {
                active_tab
            } else {
                inactive_tab
            },
        ),
        Span::styled(" │ ", theme::text_dim()),
        Span::styled(
            "24×7",
            if app.bottom_right_mode == BottomRightMode::Rhythm24x7 {
                active_tab
            } else {
                inactive_tab
            },
        ),
        Span::styled(" ", theme::text_dim()),
    ]);
    let expand_title = Line::from(Span::styled(" [↗] ", theme::text_dim())).right_aligned();

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(tile_border_style(hovered))
        .title(title)
        .title_top(expand_title)
        .style(theme::text());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 2 || inner.width < 20 {
        return;
    }

    match app.bottom_right_mode {
        BottomRightMode::Sessions => render_top_sessions(frame, inner, app),
        BottomRightMode::Heatmap => render_mini_heatmap(frame, inner, app),
        BottomRightMode::Rhythm24x7 => render_mini_rhythm(frame, inner, app),
    }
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
    let model_w = total_w
        .saturating_sub(4 + client_w + cache_w + val_w + bar_w + 4)
        .max(10);

    let lines: Vec<Line> = sessions
        .iter()
        .take(usize::from(inner.height))
        .enumerate()
        .map(|(idx, s)| {
            let model = truncate_str(&s.dominant_model, model_w);
            let client = truncate_str(&s.client, client_w);
            let cache =
                format_cache_hit(s.input_tokens, s.cache_read_tokens, s.cache_creation_tokens);
            let val = if app.no_cost {
                format_tokens_short(s.total_tokens)
            } else {
                format_cost(s.cost)
            };
            let metric = if app.no_cost {
                s.total_tokens as f64
            } else {
                s.cost
            };
            let mut spans = vec![
                Span::styled(format!("#{:<2} ", idx + 1), theme::text_dim()),
                Span::styled(format!("{model:<model_w$}"), theme::text()),
            ];
            if client_w > 0 {
                spans.push(Span::styled(
                    format!(" {client:<client_w$}"),
                    theme::text_dim(),
                ));
            }
            spans.push(Span::styled(
                format!(" {cache:>cache_w$}"),
                theme::text_dim(),
            ));
            spans.push(Span::styled(format!(" {val:>val_w$}"), theme::text_bold()));
            if bar_w > 0 {
                let filled = if max_metric > 0.0 {
                    ((metric / max_metric) * (bar_w as f64)).round() as usize
                } else {
                    0
                };
                let filled = filled.min(bar_w);
                spans.push(Span::styled(" ", theme::text_dim()));
                spans.push(Span::styled(
                    "▓".repeat(filled),
                    Style::default().fg(theme::accent()).bg(theme::bg()),
                ));
                spans.push(Span::styled(
                    "░".repeat(bar_w - filled),
                    Style::default().fg(theme::border_color()).bg(theme::bg()),
                ));
            }
            Line::from(spans)
        })
        .collect();

    frame.render_widget(Paragraph::new(lines), inner);
}

struct MiniHeatmapGrid {
    weeks: usize,
    rows: Vec<Vec<Option<(NaiveDate, u64)>>>,
}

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

fn render_mini_heatmap(frame: &mut Frame, inner: Rect, app: &App) {
    let points = &app.bento.mini_heatmap;
    let grid = mini_heatmap_grid(points, inner.width);
    let max_tok = grid
        .rows
        .iter()
        .flatten()
        .flatten()
        .map(|&(_, t)| t)
        .max()
        .unwrap_or(0);
    let active_days = grid
        .rows
        .iter()
        .flatten()
        .flatten()
        .filter(|&&(_, t)| t > 0)
        .count();
    let selected_date = app
        .custom_range
        .as_ref()
        .filter(|r| !r.all_time && r.since == r.until)
        .map(|r| r.since);

    let day_labels = ["Mon", "   ", "Wed", "   ", "Fri", "   ", "Sun"];
    let max_rows = usize::from(inner.height);
    let mut lines: Vec<Line> = Vec::with_capacity(max_rows);
    for (d, label) in day_labels.iter().enumerate().take(max_rows.min(7)) {
        let mut spans = Vec::with_capacity(grid.weeks + 1);
        spans.push(Span::styled(format!("{label} "), theme::text_dim()));
        for &cell in &grid.rows[d] {
            let (tok, is_selected) = match cell {
                Some((cell_date, tok)) => (tok, selected_date == Some(cell_date)),
                None => (0, false),
            };
            let lvl = intensity_level(tok, max_tok);
            let (glyph, default_color) = heatmap_cell_style(lvl);
            let color = if is_selected {
                theme::yellow()
            } else {
                default_color
            };
            spans.push(Span::styled(
                glyph,
                Style::default().fg(color).bg(theme::bg()),
            ));
        }
        lines.push(Line::from(spans));
    }
    if max_rows >= 8 {
        lines.push(Line::from(vec![
            Span::styled(format!("Last {}w · ", grid.weeks), theme::text_dim()),
            Span::styled(format!("{active_days} active days"), theme::text_bold()),
            Span::styled(" · click day or [↗]", theme::text_dim()),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_mini_rhythm(frame: &mut Frame, inner: Rect, app: &App) {
    let matrix = &app.bento.rhythm_matrix;
    let max_cell = matrix
        .iter()
        .flat_map(|r| r.iter())
        .copied()
        .max()
        .unwrap_or(0);
    let labels = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let cell_w = if usize::from(inner.width) >= 54 { 2 } else { 1 };
    let max_rows = usize::from(inner.height);

    let mut lines: Vec<Line> = Vec::with_capacity(max_rows);
    for (d, label) in labels.iter().enumerate().take(max_rows.min(7)) {
        let mut spans = Vec::with_capacity(25);
        spans.push(Span::styled(format!("{label} "), theme::text_dim()));
        for &cell in &matrix[d] {
            let lvl = intensity_level(cell, max_cell);
            let (glyph, color) = rhythm_cell_style(lvl, cell_w);
            spans.push(Span::styled(
                glyph,
                Style::default().fg(color).bg(theme::bg()),
            ));
        }
        lines.push(Line::from(spans));
    }
    if max_rows >= 8 {
        let peak = app
            .bento
            .peak_hour
            .map_or_else(|| "—".to_string(), |h| format!("{h:02}:00"));
        lines.push(Line::from(vec![
            Span::styled("00h..23h · Peak ", theme::text_dim()),
            Span::styled(peak, theme::text_bold()),
            Span::styled(
                format!(" · Wkday {:.0}%", app.bento.weekday_share_pct),
                theme::text_dim(),
            ),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn heatmap_cell_style(level: u8) -> (&'static str, Color) {
    match level {
        0 => ("· ", theme::border_color()),
        1 => ("░ ", theme::accent_dim()),
        2 => ("▒ ", theme::cyan()),
        3 => ("▓ ", theme::green()),
        _ => ("█ ", theme::highlight_green()),
    }
}

fn rhythm_cell_style(level: u8, width: usize) -> (&'static str, Color) {
    if width >= 2 {
        match level {
            0 => ("· ", theme::border_color()),
            1 => ("░ ", theme::accent_dim()),
            2 => ("▒ ", theme::accent()),
            3 => ("▓ ", theme::cyan()),
            _ => ("█ ", theme::green()),
        }
    } else {
        match level {
            0 => ("·", theme::border_color()),
            1 => ("░", theme::accent_dim()),
            2 => ("▒", theme::accent()),
            3 => ("▓", theme::cyan()),
            _ => ("█", theme::green()),
        }
    }
}

/// Resolve a left click inside the bottom-right tile (tabs, `[↗]` expand, or session rows).
#[must_use]
pub(crate) fn bottom_right_hit(area: Rect, app: &App, col: u16, row: u16) -> Option<BentoClick> {
    if !rect_contains(area, col, row) {
        return None;
    }
    if row == area.y {
        let rel = col.saturating_sub(area.x);
        let right_dist = area.x.saturating_add(area.width).saturating_sub(col);
        if right_dist <= 6 {
            return Some(match app.bottom_right_mode {
                BottomRightMode::Sessions => BentoClick::ShowSessionsView,
                BottomRightMode::Heatmap => BentoClick::OpenFullscreen(FullscreenView::Heatmap),
                BottomRightMode::Rhythm24x7 => {
                    BentoClick::OpenFullscreen(FullscreenView::ActivityProfile)
                }
            });
        }
        // "─ Sessions │ Heatmap │ 24×7 ─"
        if (1..=10).contains(&rel) {
            return Some(BentoClick::SetBottomRightMode(BottomRightMode::Sessions));
        }
        if (12..=20).contains(&rel) {
            return Some(BentoClick::SetBottomRightMode(BottomRightMode::Heatmap));
        }
        if (22..=27).contains(&rel) {
            return Some(BentoClick::SetBottomRightMode(BottomRightMode::Rhythm24x7));
        }
        return None;
    }

    let inner = Block::default().borders(Borders::ALL).inner(area);
    match app.bottom_right_mode {
        BottomRightMode::Sessions => {
            if rect_contains(inner, col, row) {
                let idx = usize::from(row - inner.y);
                if idx < app.bento.top_sessions.len() {
                    return Some(BentoClick::OpenSession(idx));
                }
            }
        }
        BottomRightMode::Heatmap => {
            if inner.height >= 2 && inner.width >= 20 && rect_contains(inner, col, row) {
                let d = usize::from(row - inner.y);
                let rel_x = usize::from(col - inner.x);
                if d < 7 && rel_x >= 4 {
                    let w = (rel_x - 4) / 2;
                    let grid = mini_heatmap_grid(&app.bento.mini_heatmap, inner.width);
                    if w < grid.weeks {
                        if let Some((cell_date, _)) = grid.rows[d][w] {
                            return Some(BentoClick::SelectDate(cell_date));
                        }
                    }
                }
            }
        }
        BottomRightMode::Rhythm24x7 => {}
    }
    None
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

/// Render the toggleable inline 24×7 Activity Profile & Session Shape Bento tile.
pub fn render_inline_profile(frame: &mut Frame, area: Rect, app: &App, hovered: bool) {
    let controls = Line::from(vec![
        Span::styled(" ", theme::text_dim()),
        Span::styled("[×]", theme::text_dim()),
        Span::styled(" ", theme::text_dim()),
        Span::styled("[↗]", theme::text_dim()),
        Span::styled(" ", theme::text_dim()),
    ])
    .right_aligned();

    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(tile_border_style(hovered))
        .title(Span::styled(" Activity Profile · 24×7 ", theme::header()))
        .style(theme::text());
    if area.width >= 36 {
        block = block.title_top(controls);
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 7 || inner.width < 28 {
        return;
    }

    let snap = inline_profile_snapshot(app);
    if inner.width >= 118 {
        let [matrix_area, div1, stats_area, div2, api_area] = Layout::horizontal([
            Constraint::Length(53),
            Constraint::Length(2),
            Constraint::Length(34),
            Constraint::Length(2),
            Constraint::Min(24),
        ])
        .areas(inner);
        render_inline_profile_matrix(frame, matrix_area, &snap, true);
        render_vertical_divider(frame, div1);
        render_inline_profile_stats(frame, stats_area, &snap, app.no_cost, false);
        render_vertical_divider(frame, div2);
        render_inline_profile_apis(frame, api_area, &snap);
    } else if inner.width >= 88 {
        let [matrix_area, div, stats_area] = Layout::horizontal([
            Constraint::Length(53),
            Constraint::Length(2),
            Constraint::Min(28),
        ])
        .areas(inner);
        render_inline_profile_matrix(frame, matrix_area, &snap, true);
        render_vertical_divider(frame, div);
        render_inline_profile_stats(frame, stats_area, &snap, app.no_cost, true);
    } else if inner.width >= 56 {
        let [matrix_area, div, stats_area] = Layout::horizontal([
            Constraint::Length(29),
            Constraint::Length(2),
            Constraint::Min(24),
        ])
        .areas(inner);
        render_inline_profile_matrix(frame, matrix_area, &snap, false);
        render_vertical_divider(frame, div);
        render_inline_profile_stats(frame, stats_area, &snap, app.no_cost, true);
    } else {
        render_inline_profile_matrix(frame, inner, &snap, false);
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
) {
    let max_cell = snap
        .matrix
        .iter()
        .flat_map(|r| r.iter())
        .copied()
        .max()
        .unwrap_or(0);
    let labels = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let cell_w = if wide_cells { 2 } else { 1 };
    let max_rows = usize::from(area.height);
    let mut lines: Vec<Line> = Vec::with_capacity(max_rows);

    if max_rows >= 8 {
        let axis = if wide_cells {
            "    00    03    06    09    12    15    18    21"
        } else {
            "    00    06    12    18  23"
        };
        lines.push(Line::from(Span::styled(axis, theme::text_dim())));
    }

    for (d, label) in labels.iter().enumerate() {
        let mut spans = Vec::with_capacity(25);
        spans.push(Span::styled(format!("{label} "), theme::text_dim()));
        for &cell in &snap.matrix[d] {
            let lvl = intensity_level(cell, max_cell);
            let (glyph, color) = rhythm_cell_style(lvl, cell_w);
            spans.push(Span::styled(
                glyph,
                Style::default().fg(color).bg(theme::bg()),
            ));
        }
        lines.push(Line::from(spans));
    }

    if max_rows >= 9 {
        let peak = snap
            .peak_hour
            .map_or_else(|| "—".to_string(), |h| format!("{h:02}:00"));
        let mut legend = vec![
            Span::styled("Peak ", theme::text_dim()),
            Span::styled(peak, theme::text_bold()),
            Span::styled(
                format!(" · Wkday {:.0}%", snap.weekday_share_pct),
                theme::text_dim(),
            ),
        ];
        if wide_cells {
            legend.push(Span::styled(
                format!("/{:.0}% · ", snap.weekend_share_pct),
                theme::text_dim(),
            ));
            legend.push(Span::styled(
                "·",
                Style::default().fg(theme::border_color()).bg(theme::bg()),
            ));
            legend.push(Span::styled(
                "░",
                Style::default().fg(theme::accent_dim()).bg(theme::bg()),
            ));
            legend.push(Span::styled(
                "▒",
                Style::default().fg(theme::accent()).bg(theme::bg()),
            ));
            legend.push(Span::styled(
                "▓",
                Style::default().fg(theme::cyan()).bg(theme::bg()),
            ));
            legend.push(Span::styled(
                "█",
                Style::default().fg(theme::green()).bg(theme::bg()),
            ));
        }
        lines.push(Line::from(legend));
    }

    frame.render_widget(Paragraph::new(lines), area);
}

fn render_inline_profile_stats(
    frame: &mut Frame,
    area: Rect,
    snap: &InlineProfileSnapshot<'_>,
    no_cost: bool,
    include_top_api_line: bool,
) {
    let max_rows = usize::from(area.height);
    let mut lines: Vec<Line> = Vec::with_capacity(max_rows);
    lines.push(Line::from(Span::styled("Session Shape", theme::header())));

    if snap.session_count == 0 {
        lines.push(Line::from(Span::styled(
            "No sessions recorded",
            theme::text_dim(),
        )));
    } else {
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

    if lines.len() < max_rows {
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

    if include_top_api_line && lines.len() < max_rows && !snap.top_apis.is_empty() {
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

fn render_inline_profile_apis(frame: &mut Frame, area: Rect, snap: &InlineProfileSnapshot<'_>) {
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
        let label = truncate_str(name, label_w);
        let filled = ((share_pct / 100.0) * (bar_w as f64)).round() as usize;
        let filled = filled.min(bar_w);
        let empty = bar_w.saturating_sub(filled);
        lines.push(Line::from(vec![
            Span::styled(format!("{label:<label_w$}"), theme::text()),
            Span::styled(" ", theme::text_dim()),
            Span::styled(
                "█".repeat(filled),
                Style::default()
                    .fg(breakdown_bar_color(idx))
                    .bg(theme::bg()),
            ),
            Span::styled(
                "░".repeat(empty),
                Style::default().fg(theme::border_color()).bg(theme::bg()),
            ),
            Span::styled(format!(" {share_pct:>3.0}%"), theme::text_dim()),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), area);
}

/// Resolve a left click on the inline Activity Profile tile's `[×]` / `[↗]` controls.
#[must_use]
pub(crate) fn profile_hit(area: Rect, col: u16, row: u16) -> Option<BentoClick> {
    if !rect_contains(area, col, row) || row != area.y || area.width < 36 {
        return None;
    }
    let right_dist = area.x.saturating_add(area.width).saturating_sub(col);
    // Right-aligned title " [×] [↗] " sits at right_dist 2..=10 (corner is right_dist == 1).
    if (2..=5).contains(&right_dist) {
        return Some(BentoClick::OpenFullscreen(FullscreenView::ActivityProfile));
    }
    if (6..=9).contains(&right_dist) {
        return Some(BentoClick::CloseInlineProfile);
    }
    None
}

fn rect_contains(area: Rect, col: u16, row: u16) -> bool {
    col >= area.x
        && col < area.x.saturating_add(area.width)
        && row >= area.y
        && row < area.y.saturating_add(area.height)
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
                top_row.contains("Activity Profile · 24×7"),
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
            Some(BentoClick::OpenFullscreen(FullscreenView::SpikeChart))
        );
        app.velocity_mode = VelocityMode::Daily14d;
        assert!(matches!(
            velocity_hit(vel, &app, 8, 3),
            Some(BentoClick::SelectDate(_))
        ));
        app.velocity_mode = VelocityMode::Today;

        let br = Rect::new(0, 0, 58, 10);
        assert_eq!(
            bottom_right_hit(br, &app, 5, 0),
            Some(BentoClick::SetBottomRightMode(BottomRightMode::Sessions))
        );
        assert_eq!(
            bottom_right_hit(br, &app, 15, 0),
            Some(BentoClick::SetBottomRightMode(BottomRightMode::Heatmap))
        );
        assert_eq!(
            bottom_right_hit(br, &app, 25, 0),
            Some(BentoClick::SetBottomRightMode(BottomRightMode::Rhythm24x7))
        );
        assert_eq!(
            bottom_right_hit(br, &app, 55, 0),
            Some(BentoClick::ShowSessionsView)
        );
        assert_eq!(
            bottom_right_hit(br, &app, 8, 1),
            Some(BentoClick::OpenSession(0))
        );
        app.bottom_right_mode = BottomRightMode::Heatmap;
        terminal
            .draw(|f| render_bottom_right(f, br, &app, false))
            .unwrap();
        assert!(matches!(
            bottom_right_hit(br, &app, 12, 3),
            Some(BentoClick::SelectDate(_))
        ));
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
}
