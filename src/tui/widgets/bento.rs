use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Duration, NaiveDate, Timelike};
use ratatui::layout::Rect;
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
}

/// Active mode for the right-sidebar breakdown tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BreakdownMode {
    #[default]
    Clients,
    ApiProviders,
}

/// Active mode for the bottom-left velocity chart tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VelocityMode {
    #[default]
    Today,
    Daily14d,
}

/// Active sub-view for the bottom-right bento tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BottomRightMode {
    #[default]
    Sessions,
    Heatmap,
    Rhythm24x7,
}

/// Click action resolved inside a Bento tile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BentoClick {
    SetBreakdownMode(BreakdownMode),
    ToggleClientSolo(String),
    FilterByText(String),
    SetVelocityMode(VelocityMode),
    SetBottomRightMode(BottomRightMode),
    OpenFullscreen(FullscreenView),
    OpenSession(usize),
    ShowSessionsView,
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
    all_window_records: &[Record],
    disabled_providers: &std::collections::BTreeSet<String>,
    pricing: Option<&PricingEngine>,
    tz: TimezoneMode,
    scope: Scope,
    scope_since: NaiveDate,
    scope_until: Option<NaiveDate>,
    today: NaiveDate,
    no_cost: bool,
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
    for r in all_window_records {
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
    top_sessions.truncate(8);

    // Window-wide temporal telemetry: today hourly, 14-day daily trend, 24x7 rhythm, mini heatmap
    let mut today_hourly_tokens = [0_u64; 24];
    let mut today_hourly_cost = [0.0_f64; 24];
    let mut rhythm_matrix = [[0_u64; 24]; 7];
    let mut daily_map: HashMap<NaiveDate, (f64, u64, u64)> = HashMap::new();
    let mut weekday_tokens = 0_u64;
    let mut weekend_tokens = 0_u64;

    for r in all_window_records {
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

    let projected_scope_cost = if no_cost {
        None
    } else {
        project_scope_spend(scope, scope_total_cost, today, tz)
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
        mini_heatmap,
        projected_scope_cost,
        insight_hint,
    }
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
) -> Option<f64> {
    if current_cost <= 1e-9 {
        return None;
    }
    let elapsed_frac = match scope {
        Scope::Today => {
            let now = chrono::Utc::now();
            let (h, m) = timestamp::hour_minute_in(now, tz);
            let secs = f64::from(h) * 3600.0 + f64::from(m) * 60.0 + f64::from(now.second());
            secs / 86_400.0
        }
        Scope::Week => {
            let day_idx = f64::from(today.weekday().num_days_from_monday());
            let now = chrono::Utc::now();
            let (h, _) = timestamp::hour_minute_in(now, tz);
            (day_idx + f64::from(h) / 24.0) / 7.0
        }
        Scope::Month => {
            let days_in_month = days_in_month(today.year(), today.month());
            let now = chrono::Utc::now();
            let (h, _) = timestamp::hour_minute_in(now, tz);
            (f64::from(today.day().saturating_sub(1)) + f64::from(h) / 24.0)
                / f64::from(days_in_month)
        }
        Scope::AllTime => return None,
    };
    // Suppress noisy early-window projections before 8% elapsed.
    if elapsed_frac < 0.08 {
        return None;
    }
    Some(current_cost / elapsed_frac)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    let cur = NaiveDate::from_ymd_opt(year, month, 1);
    match (cur, next) {
        (Some(a), Some(b)) => (b - a).num_days().max(28) as u32,
        _ => 30,
    }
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
    if row >= inner_top && row < inner_bottom && col > area.x && col < area.x + area.width - 1 {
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
            pacemaker::format_burn_rate(&app.burn_rate),
            theme::text_bold(),
        ));
    } else if app.today_active_pace.is_active() {
        row1.push(Span::styled("Pace ", theme::text_dim()));
        row1.push(Span::styled(
            pacemaker::format_burn_rate(&app.today_active_pace),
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

    let mut lines: Vec<Line> = Vec::with_capacity(5);
    lines.push(pace_live_line(app));

    // Row 2: Projected end-of-period spend (or scope totals in AllTime/--no-cost)
    if let Some(proj) = app.bento.projected_scope_cost {
        let scope_word = match app.scope {
            Scope::Today => "today",
            Scope::Week => "week",
            Scope::Month => "month",
            Scope::AllTime => "period",
        };
        lines.push(Line::from(vec![
            Span::styled(format!("Projected {scope_word} "), theme::text_dim()),
            Span::styled(
                format!("~{}", format_cost(proj)),
                Style::default()
                    .fg(theme::accent())
                    .bg(theme::bg())
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
    } else {
        lines.push(Line::from(vec![
            Span::styled("Sessions ", theme::text_dim()),
            Span::styled(format!("{}", app.bento.session_count), theme::text_bold()),
            Span::styled(" · Reqs ", theme::text_dim()),
            Span::styled(format!("{}", app.detail_total_requests), theme::text()),
        ]));
    }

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

    let chart_h = usize::from(inner.height.saturating_sub(2)).max(1);
    let bar_lines =
        render_vertical_bars(&values, usize::from(inner.width), chart_h, theme::accent());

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
            Span::styled("Last 14 days · ", theme::text_dim()),
            Span::styled(summary, theme::text()),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_vertical_bars(
    values: &[f64],
    width: usize,
    height: usize,
    color: Color,
) -> Vec<Line<'static>> {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if values.is_empty() || width == 0 || height == 0 {
        return vec![Line::from(""); height];
    }
    let max_val = values.iter().copied().fold(0.0_f64, f64::max);
    let col_count = values.len();
    let cell_w = (width / col_count).max(1);
    let bar_chars = if cell_w >= 3 { cell_w - 1 } else { 1 };
    let gap_chars = cell_w.saturating_sub(bar_chars);
    let used_w = col_count * cell_w;
    let pad_left = width.saturating_sub(used_w) / 2;

    let mut rows = Vec::with_capacity(height);
    for row_idx in 0..height {
        let row_from_bottom = height - 1 - row_idx;
        let mut spans = Vec::with_capacity(col_count * 2 + 1);
        if pad_left > 0 {
            spans.push(Span::styled(" ".repeat(pad_left), theme::text()));
        }
        for &val in values {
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
            let style = if ch == '·' || ch == ' ' {
                Style::default().fg(theme::border_color()).bg(theme::bg())
            } else {
                Style::default().fg(color).bg(theme::bg())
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

/// Resolve a left click inside the Velocity tile (`Today`, `14d Trend`, or `[↗]`).
#[must_use]
pub(crate) fn velocity_hit(area: Rect, col: u16, row: u16) -> Option<BentoClick> {
    if !rect_contains(area, col, row) || row != area.y {
        return None;
    }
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

fn render_mini_heatmap(frame: &mut Frame, inner: Rect, app: &App) {
    let data = &app.bento.mini_heatmap;
    let max_tok = data.iter().map(|&(_, t)| t).max().unwrap_or(0);
    let active_days = data.iter().filter(|&&(_, t)| t > 0).count();

    // Map recent dates into a 7-row (Mon..Sun) grid of as many weeks as fit horizontally
    let label_w = 4_usize;
    let max_weeks = usize::from(inner.width).saturating_sub(label_w) / 2;
    let weeks = max_weeks.clamp(4, 16);
    let days_needed = weeks * 7;
    let start_idx = data.len().saturating_sub(days_needed);
    let slice = &data[start_idx..];

    let day_labels = ["Mon", "   ", "Wed", "   ", "Fri", "   ", "Sun"];
    let mut grid = vec![vec![0_u64; weeks]; 7];
    if let Some(&(first_date, _)) = slice.first() {
        let first_wd = first_date.weekday().num_days_from_monday() as usize;
        for (i, &(_, tok)) in slice.iter().enumerate() {
            let offset = i + first_wd;
            let w = offset / 7;
            let d = offset % 7;
            if w < weeks {
                grid[d][w] = grid[d][w].saturating_add(tok);
            }
        }
    }

    let max_rows = usize::from(inner.height);
    let mut lines: Vec<Line> = Vec::with_capacity(max_rows);
    for (d, label) in day_labels.iter().enumerate().take(max_rows.min(7)) {
        let mut spans = Vec::with_capacity(weeks + 1);
        spans.push(Span::styled(format!("{label} "), theme::text_dim()));
        for &tok in &grid[d] {
            let lvl = intensity_level(tok, max_tok);
            let (glyph, color) = heatmap_cell_style(lvl);
            spans.push(Span::styled(
                glyph,
                Style::default().fg(color).bg(theme::bg()),
            ));
        }
        lines.push(Line::from(spans));
    }
    if max_rows >= 8 {
        lines.push(Line::from(vec![
            Span::styled(format!("Last {weeks}w · "), theme::text_dim()),
            Span::styled(format!("{active_days} active days"), theme::text_bold()),
            Span::styled(" · click [↗] for full year", theme::text_dim()),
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
        if (12..=21).contains(&rel) {
            return Some(BentoClick::SetBottomRightMode(BottomRightMode::Heatmap));
        }
        if (23..=29).contains(&rel) {
            return Some(BentoClick::SetBottomRightMode(BottomRightMode::Rhythm24x7));
        }
        return None;
    }

    if app.bottom_right_mode == BottomRightMode::Sessions {
        let inner_top = area.y.saturating_add(1);
        let inner_bottom = area.y.saturating_add(area.height.saturating_sub(1));
        if row >= inner_top && row < inner_bottom && col > area.x && col < area.x + area.width - 1 {
            let idx = usize::from(row - inner_top);
            if idx < app.bento.top_sessions.len() {
                return Some(BentoClick::OpenSession(idx));
            }
        }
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
        let data = build_bento_data(
            &refs,
            &records,
            &BTreeSet::new(),
            None,
            TimezoneMode::Utc,
            Scope::Today,
            today,
            Some(today),
            today,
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
    }

    #[test]
    fn bento_tiles_render_and_hit_test_cleanly() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = Config::default();
        let app = App::new_sample(&cfg, Scope::Month);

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
            velocity_hit(vel, 3, 0),
            Some(BentoClick::SetVelocityMode(VelocityMode::Today))
        );
        assert_eq!(
            velocity_hit(vel, 12, 0),
            Some(BentoClick::SetVelocityMode(VelocityMode::Daily14d))
        );
        assert_eq!(
            velocity_hit(vel, 55, 0),
            Some(BentoClick::OpenFullscreen(FullscreenView::SpikeChart))
        );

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
    }
}
