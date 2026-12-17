use std::collections::HashMap;

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::config::{BudgetConfig, TimezoneMode};
use crate::cost::PricingEngine;
use crate::render::{format_cost, format_tokens_short};
use crate::timestamp;
use crate::types::Record;

/// Minimum fraction of a budget period that must elapse before linear
/// end-of-period spend projection leaves the `EarlyWindow` state.
pub const EARLY_WINDOW_MIN_ELAPSED: f64 = 0.08;

/// Rolling window (in minutes) used for live burn-rate calculations.
pub const BURN_RATE_WINDOW_MINUTES: i64 = 60;

/// Maximum gap (in seconds) between consecutive active requests within the
/// same active session burst. Gaps larger than this (meetings, breaks,
/// overnight idle) are trimmed from active burn-rate denominators.
pub const ACTIVE_GAP_THRESHOLD_SECS: i64 = 10 * 60;

/// Minimum duration credited to a single burst of requests (1 minute).
pub const MIN_BURST_SECS: u64 = 60;

/// Minimum active-time denominator (5 minutes) to damp early-session spikes.
pub const MIN_ACTIVE_FLOOR_SECS: u64 = 5 * 60;

/// Active-time-adjusted spending and token velocity.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[must_use]
pub struct BurnRate {
    pub tokens_per_min: f64,
    pub cost_per_hour: f64,
    pub window_tokens: u64,
    pub window_cost: f64,
    pub active_secs: u64,
}

impl BurnRate {
    /// Returns true when there is nonzero activity in the measured set.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.window_tokens > 0 || self.window_cost > 0.0
    }
}

fn build_burn_rate(tokens: u64, cost: f64, active_secs: u64) -> BurnRate {
    if active_secs == 0 || (tokens == 0 && cost <= 0.0) {
        return BurnRate::default();
    }
    #[allow(clippy::cast_precision_loss)]
    let active_f = active_secs as f64;
    #[allow(clippy::cast_precision_loss)]
    let tokens_per_min = tokens as f64 / (active_f / 60.0);
    let cost_per_hour = cost / (active_f / 3600.0);

    BurnRate {
        tokens_per_min,
        cost_per_hour,
        window_tokens: tokens,
        window_cost: cost,
        active_secs,
    }
}

/// Compute active seconds across sorted timestamps by summing continuous bursts
/// split whenever adjacent timestamps are separated by more than
/// [`ACTIVE_GAP_THRESHOLD_SECS`], applying a floor of [`MIN_ACTIVE_FLOOR_SECS`]
/// and an optional upper cap.
#[must_use]
pub fn compute_active_secs(sorted_timestamps: &[DateTime<Utc>], max_secs: Option<u64>) -> u64 {
    if sorted_timestamps.is_empty() {
        return 0;
    }

    let mut total_secs: u64 = 0;
    let mut burst_start = sorted_timestamps[0];
    let mut burst_end = sorted_timestamps[0];

    for &ts in &sorted_timestamps[1..] {
        let gap = ts.signed_duration_since(burst_end).num_seconds();
        if gap <= ACTIVE_GAP_THRESHOLD_SECS {
            burst_end = ts;
        } else {
            let span = u64::try_from(
                burst_end
                    .signed_duration_since(burst_start)
                    .num_seconds()
                    .max(0),
            )
            .unwrap_or(0);
            total_secs = total_secs.saturating_add(span.max(MIN_BURST_SECS));
            burst_start = ts;
            burst_end = ts;
        }
    }

    let last_span = u64::try_from(
        burst_end
            .signed_duration_since(burst_start)
            .num_seconds()
            .max(0),
    )
    .unwrap_or(0);
    total_secs = total_secs.saturating_add(last_span.max(MIN_BURST_SECS));

    match max_secs {
        Some(max_s) => total_secs.max(MIN_ACTIVE_FLOOR_SECS.min(max_s)).min(max_s),
        None => total_secs.max(MIN_ACTIVE_FLOOR_SECS),
    }
}

/// Compute the live burn rate over the default rolling 60-minute window ending now.
pub fn compute_burn_rate(entries: &[Record]) -> BurnRate {
    compute_burn_rate_at(
        entries,
        Utc::now(),
        Duration::minutes(BURN_RATE_WINDOW_MINUTES),
    )
}

/// Compute the live burn rate over the default rolling 60-minute window ending now
/// from an iterator of record references without cloning records.
#[allow(dead_code)]
pub fn compute_burn_rate_refs<'a, I>(entries: I) -> BurnRate
where
    I: IntoIterator<Item = &'a Record>,
{
    compute_burn_rate_refs_at(
        entries,
        Utc::now(),
        Duration::minutes(BURN_RATE_WINDOW_MINUTES),
    )
}

/// Compute the active-time burn rate over `window` ending at `now`.
pub fn compute_burn_rate_at(entries: &[Record], now: DateTime<Utc>, window: Duration) -> BurnRate {
    compute_burn_rate_refs_at(entries.iter(), now, window)
}

/// Compute the active-time burn rate over `window` ending at `now` from record references.
pub fn compute_burn_rate_refs_at<'a, I>(
    entries: I,
    now: DateTime<Utc>,
    window: Duration,
) -> BurnRate
where
    I: IntoIterator<Item = &'a Record>,
{
    let secs = window.num_seconds();
    if secs <= 0 {
        return BurnRate::default();
    }
    let start = now - window;
    let mut window_tokens = 0u64;
    let mut window_cost = 0.0f64;
    let mut timestamps = Vec::new();

    for r in entries {
        if r.timestamp >= start && r.timestamp <= now {
            window_tokens = window_tokens.saturating_add(r.total_tokens());
            window_cost += r.cost_usd.unwrap_or(0.0);
            timestamps.push(r.timestamp);
        }
    }

    if timestamps.is_empty() || (window_tokens == 0 && window_cost <= 0.0) {
        return BurnRate::default();
    }

    timestamps.sort_unstable();
    #[allow(clippy::cast_sign_loss)]
    let active_secs = compute_active_secs(&timestamps, Some(secs as u64));
    build_burn_rate(window_tokens, window_cost, active_secs)
}

/// Compute today's gap-trimmed active pace in `tz`.
pub fn compute_today_active_pace(entries: &[Record], tz: TimezoneMode) -> BurnRate {
    compute_active_pace_for_date(entries, timestamp::today_in(tz), tz)
}

/// Compute today's gap-trimmed active pace in `tz` from record references without cloning.
#[allow(dead_code)]
pub fn compute_today_active_pace_refs<'a, I>(entries: I, tz: TimezoneMode) -> BurnRate
where
    I: IntoIterator<Item = &'a Record>,
{
    compute_active_pace_for_date_refs(entries, timestamp::today_in(tz), tz)
}

/// Compute the gap-trimmed active pace across all requests on `date` in `tz`.
pub fn compute_active_pace_for_date(
    entries: &[Record],
    date: NaiveDate,
    tz: TimezoneMode,
) -> BurnRate {
    compute_active_pace_for_date_refs(entries.iter(), date, tz)
}

/// Compute the gap-trimmed active pace across all requests on `date` in `tz` from record references.
pub fn compute_active_pace_for_date_refs<'a, I>(
    entries: I,
    date: NaiveDate,
    tz: TimezoneMode,
) -> BurnRate
where
    I: IntoIterator<Item = &'a Record>,
{
    let mut day_tokens = 0u64;
    let mut day_cost = 0.0f64;
    let mut timestamps = Vec::new();

    for r in entries {
        if timestamp::date_for(r.timestamp, tz) == date {
            day_tokens = day_tokens.saturating_add(r.total_tokens());
            day_cost += r.cost_usd.unwrap_or(0.0);
            timestamps.push(r.timestamp);
        }
    }

    if timestamps.is_empty() || (day_tokens == 0 && day_cost <= 0.0) {
        return BurnRate::default();
    }

    timestamps.sort_unstable();
    let active_secs = compute_active_secs(&timestamps, None);
    build_burn_rate(day_tokens, day_cost, active_secs)
}

/// Format a [`BurnRate`] concisely for headers and status lines
/// (e.g. `$1.42/hr · 14.5k/m`, or `"idle"` when inactive).
#[must_use]
pub fn format_burn_rate(rate: &BurnRate) -> String {
    if !rate.is_active() {
        return "idle".to_string();
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rounded_tpm = rate.tokens_per_min.max(0.0).round() as u64;
    format!(
        "{}/hr · {}/m",
        crate::currency::format_fixed_active(rate.cost_per_hour),
        format_tokens_short(rounded_tpm)
    )
}

/// Cache-write TTL tier inferred from observed active session records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheTtlTier {
    #[serde(rename = "5m")]
    FiveMin,
    #[serde(rename = "1h")]
    OneHour,
}

/// Live prompt-cache cliff countdown for the most urgent warm active session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[must_use]
pub struct CacheWarmth {
    pub session_id: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub ttl_tier: CacheTtlTier,
    pub ttl_secs: u64,
    pub remaining_secs: u64,
    pub warm_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuild_cost_usd: Option<f64>,
    pub warm_session_count: usize,
}

#[derive(Clone, Copy)]
struct WarmTierState<'a> {
    last_ts: DateTime<Utc>,
    provider: &'a str,
    model: Option<&'a str>,
    warm_tokens: u64,
}

fn build_tier_warmth(
    session_id: String,
    tier: WarmTierState<'_>,
    ttl_tier: CacheTtlTier,
    ttl_secs: u64,
    pricing: Option<&PricingEngine>,
    no_cost: bool,
    now: DateTime<Utc>,
) -> Option<CacheWarmth> {
    if tier.warm_tokens == 0 {
        return None;
    }
    let elapsed_secs = u64::try_from((now - tier.last_ts).num_seconds().max(0)).unwrap_or(0);
    if elapsed_secs >= ttl_secs {
        return None;
    }
    let remaining_secs = ttl_secs - elapsed_secs;
    let is_1h = ttl_tier == CacheTtlTier::OneHour;
    let rebuild_cost_usd = if no_cost {
        None
    } else {
        pricing
            .and_then(|p| {
                tier.model
                    .and_then(|m| p.estimate_cache_rebuild_cost(m, tier.warm_tokens, is_1h))
            })
            .filter(|&c| c >= 0.005)
    };
    Some(CacheWarmth {
        session_id,
        provider: tier.provider.to_string(),
        model: tier.model.map(str::to_owned),
        ttl_tier,
        ttl_secs,
        remaining_secs,
        warm_tokens: tier.warm_tokens,
        rebuild_cost_usd,
        warm_session_count: 1,
    })
}

fn next_warm_tier<'a>(
    record: &'a Record,
    cache_toks: u64,
    prev: Option<&WarmTierState<'a>>,
) -> WarmTierState<'a> {
    WarmTierState {
        last_ts: record.timestamp,
        provider: record.provider.as_ref(),
        model: record
            .model
            .as_deref()
            .or_else(|| prev.and_then(|p| p.model)),
        warm_tokens: cache_toks,
    }
}

fn finalize_warm_session<'a>(
    session_id: String,
    records: &mut [&'a Record],
    pricing: Option<&PricingEngine>,
    no_cost: bool,
    now: DateTime<Utc>,
) -> Option<CacheWarmth> {
    records.sort_unstable_by_key(|r| r.timestamp);
    let mut five_min_state: Option<WarmTierState<'a>> = None;
    let mut one_hour_state: Option<WarmTierState<'a>> = None;

    for r in records.iter().copied() {
        let cache_toks = r
            .cache_read_tokens
            .saturating_add(r.cache_creation_tokens)
            .saturating_add(r.cache_creation_1h_tokens);
        if cache_toks == 0 {
            continue;
        }
        if r.cache_creation_1h_tokens > 0 {
            one_hour_state = Some(next_warm_tier(r, cache_toks, one_hour_state.as_ref()));
        }
        if r.cache_creation_tokens > 0 {
            five_min_state = Some(next_warm_tier(r, cache_toks, five_min_state.as_ref()));
        }
        if r.cache_creation_tokens == 0 && r.cache_creation_1h_tokens == 0 {
            let five_min_active = five_min_state
                .as_ref()
                .is_some_and(|s| (r.timestamp - s.last_ts) < Duration::seconds(300));
            let one_hour_active = one_hour_state
                .as_ref()
                .is_some_and(|s| (r.timestamp - s.last_ts) < Duration::seconds(3600));
            if five_min_active || !one_hour_active {
                five_min_state = Some(next_warm_tier(r, cache_toks, five_min_state.as_ref()));
            } else {
                one_hour_state = Some(next_warm_tier(r, cache_toks, one_hour_state.as_ref()));
            }
        }
    }

    five_min_state
        .and_then(|t5| {
            build_tier_warmth(
                session_id.clone(),
                t5,
                CacheTtlTier::FiveMin,
                300,
                pricing,
                no_cost,
                now,
            )
        })
        .or_else(|| {
            one_hour_state.and_then(|t1| {
                build_tier_warmth(
                    session_id,
                    t1,
                    CacheTtlTier::OneHour,
                    3600,
                    pricing,
                    no_cost,
                    now,
                )
            })
        })
}

/// Compute the live prompt-cache countdown for the most urgent warm session at `now`.
#[must_use]
pub fn compute_cache_warmth_refs_at<'a, I>(
    entries: I,
    pricing: Option<&PricingEngine>,
    no_cost: bool,
    now: DateTime<Utc>,
) -> Option<CacheWarmth>
where
    I: IntoIterator<Item = &'a Record>,
{
    let window_start = now - Duration::hours(1);
    let mut sessions: HashMap<String, Vec<&'a Record>> = HashMap::new();

    for r in entries {
        if r.timestamp < window_start || r.timestamp > now {
            continue;
        }
        if r.cache_read_tokens == 0
            && r.cache_creation_tokens == 0
            && r.cache_creation_1h_tokens == 0
        {
            continue;
        }
        let session_key = r
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || format!("{}:{}", r.provider, r.model.as_deref().unwrap_or("unknown")),
                str::to_owned,
            );
        sessions.entry(session_key).or_default().push(r);
    }

    let mut candidates: Vec<CacheWarmth> = sessions
        .into_iter()
        .filter_map(|(sid, mut recs)| finalize_warm_session(sid, &mut recs, pricing, no_cost, now))
        .collect();

    if candidates.is_empty() {
        return None;
    }
    let warm_count = candidates.len();
    candidates.sort_by(|a, b| {
        a.remaining_secs
            .cmp(&b.remaining_secs)
            .then_with(|| {
                b.rebuild_cost_usd
                    .unwrap_or(0.0)
                    .total_cmp(&a.rebuild_cost_usd.unwrap_or(0.0))
            })
            .then_with(|| b.warm_tokens.cmp(&a.warm_tokens))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    let mut best = candidates.swap_remove(0);
    best.warm_session_count = warm_count;
    Some(best)
}

/// Format [`CacheWarmth`] concisely (e.g. `Cache 01:42 · ~$0.34` or `Cache 01:42`).
#[must_use]
pub fn format_cache_warmth(w: &CacheWarmth) -> String {
    let mins = w.remaining_secs / 60;
    let secs = w.remaining_secs % 60;
    match w.rebuild_cost_usd {
        Some(cost) if cost >= 0.005 => {
            format!("Cache {mins:02}:{secs:02} · ~{}", format_cost(cost))
        }
        _ => format!("Cache {mins:02}:{secs:02}"),
    }
}

/// Pacing classification relative to linear end-of-period spend vs budget limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaceStatus {
    EarlyWindow,
    OnPace,
    Ahead,
    Behind,
}

impl PaceStatus {
    /// Short badge label for CLI/UI display.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::EarlyWindow => "early",
            Self::OnPace => "on pace",
            Self::Ahead => "ahead",
            Self::Behind => "behind",
        }
    }
}

/// Spending versus limit and linear pacing projection for a single budget period.
#[derive(Debug, Clone, Copy, PartialEq)]
#[must_use]
pub struct BudgetPeriod {
    pub spent: f64,
    pub limit: f64,
    pub projected_spend: Option<f64>,
    pub pace_status: PaceStatus,
}

/// Spending status across all configured budget periods.
#[derive(Debug, Clone, Copy)]
#[must_use]
pub struct BudgetStatus {
    pub daily: Option<BudgetPeriod>,
    pub weekly: Option<BudgetPeriod>,
    pub monthly: Option<BudgetPeriod>,
    pub workdays_only: bool,
}

/// Evaluate spending against budget limits in UTC.
#[allow(dead_code)]
pub fn evaluate(entries: &[Record], budget: &BudgetConfig) -> BudgetStatus {
    evaluate_in(entries, budget, TimezoneMode::Utc)
}

/// Evaluate spending against budget limits in `tz`.
pub fn evaluate_in(entries: &[Record], budget: &BudgetConfig, tz: TimezoneMode) -> BudgetStatus {
    evaluate_in_at(entries, budget, tz, Utc::now())
}

/// Evaluate spending and linear pace projections against budget limits in `tz` at `now`.
pub fn evaluate_in_at(
    entries: &[Record],
    budget: &BudgetConfig,
    tz: TimezoneMode,
    now: DateTime<Utc>,
) -> BudgetStatus {
    let today = timestamp::date_for(now, tz);

    let daily = budget.daily.map(|limit| {
        let end_date = today.succ_opt().unwrap_or(today);
        build_budget_period(entries, limit, today, end_date, tz, now, false)
    });

    let weekly = budget.weekly.map(|limit| {
        let start_date = today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
        let end_date = start_date + Duration::days(7);
        build_budget_period(
            entries,
            limit,
            start_date,
            end_date,
            tz,
            now,
            budget.workdays_only,
        )
    });

    let monthly = budget.monthly.map(|limit| {
        let start_date = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
        let end_date = if today.month() == 12 {
            NaiveDate::from_ymd_opt(today.year() + 1, 1, 1)
        } else {
            NaiveDate::from_ymd_opt(today.year(), today.month() + 1, 1)
        }
        .unwrap_or_else(|| start_date + Duration::days(30));
        build_budget_period(
            entries,
            limit,
            start_date,
            end_date,
            tz,
            now,
            budget.workdays_only,
        )
    });

    BudgetStatus {
        daily,
        weekly,
        monthly,
        workdays_only: budget.workdays_only,
    }
}

pub(crate) fn elapsed_fraction(
    start_date: NaiveDate,
    end_date: NaiveDate,
    tz: TimezoneMode,
    now: DateTime<Utc>,
    workdays_only: bool,
) -> f64 {
    if !workdays_only {
        let period_start = timestamp::day_start_utc(start_date, tz);
        let period_end = timestamp::day_start_utc(end_date, tz);
        let total_secs = (period_end - period_start).num_seconds().max(1);
        let elapsed_secs = (now - period_start).num_seconds().clamp(0, total_secs);
        return elapsed_secs as f64 / total_secs as f64;
    }

    let mut total_secs = 0_i64;
    let mut elapsed_secs = 0_i64;
    let mut day = start_date;
    while day < end_date {
        let next_day = day.succ_opt().unwrap_or(end_date);
        if !matches!(day.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun) {
            let d_start = timestamp::day_start_utc(day, tz);
            let d_end = timestamp::day_start_utc(next_day, tz);
            let day_secs = (d_end - d_start).num_seconds().max(0);
            total_secs = total_secs.saturating_add(day_secs);
            elapsed_secs =
                elapsed_secs.saturating_add((now - d_start).num_seconds().clamp(0, day_secs));
        }
        if next_day <= day {
            break;
        }
        day = next_day;
    }
    if total_secs <= 0 {
        return 0.0;
    }
    elapsed_secs as f64 / total_secs as f64
}

fn build_budget_period(
    entries: &[Record],
    limit: f64,
    start_date: NaiveDate,
    end_date: NaiveDate,
    tz: TimezoneMode,
    now: DateTime<Utc>,
    workdays_only: bool,
) -> BudgetPeriod {
    let spent = sum_cost_in_range(entries, start_date, end_date, tz);
    let elapsed_frac = elapsed_fraction(start_date, end_date, tz, now, workdays_only);

    let (projected_spend, pace_status) = if elapsed_frac < EARLY_WINDOW_MIN_ELAPSED {
        (None, PaceStatus::EarlyWindow)
    } else {
        let projected = spent / elapsed_frac;
        let status = if limit <= 0.0 {
            if spent > 0.0 {
                PaceStatus::Ahead
            } else {
                PaceStatus::OnPace
            }
        } else if projected > 1.10 * limit {
            PaceStatus::Ahead
        } else if projected < 0.90 * limit {
            PaceStatus::Behind
        } else {
            PaceStatus::OnPace
        };
        (Some(projected), status)
    };

    BudgetPeriod {
        spent,
        limit,
        projected_spend,
        pace_status,
    }
}

fn sum_cost_in_range(
    entries: &[Record],
    start_date: NaiveDate,
    end_date: NaiveDate,
    tz: TimezoneMode,
) -> f64 {
    entries
        .iter()
        .filter(|e| {
            let d = timestamp::date_for(e.timestamp, tz);
            d >= start_date && d < end_date
        })
        .filter_map(|e| e.cost_usd)
        .sum()
}

#[cfg(test)]
fn sum_cost_since(entries: &[Record], since: NaiveDate, tz: TimezoneMode) -> f64 {
    entries
        .iter()
        .filter(|e| timestamp::date_for(e.timestamp, tz) >= since)
        .filter_map(|e| e.cost_usd)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Record;
    use chrono::{Duration, Utc};

    fn create_dummy_record(cost: f64, offset_days: i64) -> Record {
        Record {
            timestamp: Utc::now() + Duration::days(offset_days),
            provider: "test".into(),
            model: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(cost),
            message_id: None,
            request_id: None,
            session_id: None,
        }
    }

    #[test]
    fn test_evaluate_no_budgets() {
        let entries = vec![create_dummy_record(1.5, 0)];
        let budget = BudgetConfig::default();
        let status = evaluate(&entries, &budget);

        assert!(status.daily.is_none());
        assert!(status.weekly.is_none());
        assert!(status.monthly.is_none());
    }

    #[test]
    fn test_evaluate_daily_budget() {
        let entries = vec![
            create_dummy_record(2.0, 0),
            create_dummy_record(3.5, 0),
            create_dummy_record(1.0, -2), // 2 days ago
        ];
        let budget = BudgetConfig {
            daily: Some(5.0),
            ..Default::default()
        };
        let status = evaluate(&entries, &budget);

        let daily = status.daily.expect("Daily budget should be evaluated");
        assert_eq!(daily.limit, 5.0);
        // Both today records should sum to 5.5
        assert_eq!(daily.spent, 5.5);
    }

    #[test]
    fn test_evaluate_all_budgets() {
        // Records placed today to guarantee they fall into current week/month
        let entries = vec![create_dummy_record(10.0, 0), create_dummy_record(5.0, 0)];
        let budget = BudgetConfig {
            daily: Some(20.0),
            weekly: Some(100.0),
            monthly: Some(500.0),
            workdays_only: false,
        };
        let status = evaluate(&entries, &budget);

        assert_eq!(status.daily.unwrap().spent, 15.0);
        assert_eq!(status.weekly.unwrap().spent, 15.0);
        assert_eq!(status.monthly.unwrap().spent, 15.0);

        assert_eq!(status.daily.unwrap().limit, 20.0);
        assert_eq!(status.weekly.unwrap().limit, 100.0);
        assert_eq!(status.monthly.unwrap().limit, 500.0);
    }

    #[test]
    fn test_sum_cost_since() {
        let entries = vec![create_dummy_record(1.0, 0), create_dummy_record(2.0, 0)];
        let since_today = timestamp::start_of_today();
        assert_eq!(
            sum_cost_since(&entries, since_today, TimezoneMode::Utc),
            3.0
        );
    }

    #[test]
    fn test_compute_burn_rate_filters_window_and_formats() {
        let now = Utc::now();
        // Single request 15m ago hits the 5-minute active floor -> $2.50 / (5/60 hr) = $30/hr, 3000/5m = 600/m
        let mut inside = create_dummy_record(2.5, 0);
        inside.timestamp = now - Duration::minutes(15);
        inside.input_tokens = 2400;
        inside.output_tokens = 600;

        let mut outside = create_dummy_record(9.0, 0);
        outside.timestamp = now - Duration::minutes(90);
        outside.input_tokens = 10_000;

        let rate = compute_burn_rate_at(&[inside, outside], now, Duration::minutes(60));
        assert!(rate.is_active());
        assert_eq!(rate.window_tokens, 3000);
        assert_eq!(rate.active_secs, MIN_ACTIVE_FLOOR_SECS);
        assert!((rate.window_cost - 2.5).abs() < 1e-9);
        assert!((rate.cost_per_hour - 30.0).abs() < 1e-9);
        assert!((rate.tokens_per_min - 600.0).abs() < 1e-9);
        assert_eq!(format_burn_rate(&rate), "$30.00/hr · 600/m");

        // Overnight / empty window renders as idle rather than $0.00/hr
        let inactive = compute_burn_rate_at(&[], now, Duration::minutes(60));
        assert!(!inactive.is_active());
        assert_eq!(inactive.active_secs, 0);
        assert_eq!(format_burn_rate(&inactive), "idle");
    }

    #[test]
    fn continuous_10m_ramp_up_uses_exact_10m_divisor() {
        let now = Utc::now();
        let records: Vec<Record> = (0..=5)
            .map(|i| {
                let mut r = create_dummy_record(0.5, i * 2);
                r.timestamp = now - Duration::minutes(10 - i * 2);
                r.input_tokens = 1_000;
                r.output_tokens = 0;
                r
            })
            .collect();

        // Span across t-10m .. t is 600s (all gaps 2m <= 10m), total cost $3.00 -> $18.00/hr, 600/m
        let rate = compute_burn_rate_at(&records, now, Duration::minutes(60));
        assert_eq!(rate.active_secs, 600);
        assert!((rate.cost_per_hour - 18.0).abs() < 1e-9);
        assert!((rate.tokens_per_min - 600.0).abs() < 1e-9);
    }

    #[test]
    fn bursts_separated_by_meeting_gap_trim_idle_time() {
        let now = Utc::now();
        // Burst 1: t-60m to t-45m (15m = 900s), Burst 2: t-15m to t (15m = 900s), 30m gap > 10m
        let offsets_mins = [60, 55, 50, 45, 15, 10, 5, 0];
        let records: Vec<Record> = offsets_mins
            .iter()
            .map(|&m| {
                let mut r = create_dummy_record(1.0, m);
                r.timestamp = now - Duration::minutes(m);
                r.input_tokens = 750;
                r
            })
            .collect();

        let rate = compute_burn_rate_at(&records, now, Duration::minutes(60));
        assert_eq!(rate.active_secs, 1800);
        assert!((rate.cost_per_hour - 16.0).abs() < 1e-9);
        assert!((rate.tokens_per_min - 200.0).abs() < 1e-9);
    }

    #[test]
    fn today_active_pace_excludes_overnight_and_prior_days() {
        let today = NaiveDate::from_ymd_opt(2026, 6, 15).expect("valid date");
        let yesterday = NaiveDate::from_ymd_opt(2026, 6, 14).expect("valid date");

        let mut y_rec = create_dummy_record(99.0, 0);
        y_rec.timestamp = yesterday.and_hms_opt(23, 30, 0).unwrap().and_utc();
        y_rec.input_tokens = 999_999;

        // Morning 10m session + evening 20m session separated by an 8-hour gap -> 30m active total
        let mut m1 = create_dummy_record(3.0, 0);
        m1.timestamp = today.and_hms_opt(9, 0, 0).unwrap().and_utc();
        m1.input_tokens = 15_000;

        let mut m2 = create_dummy_record(3.0, 0);
        m2.timestamp = today.and_hms_opt(9, 10, 0).unwrap().and_utc();
        m2.input_tokens = 15_000;

        let mut e1 = create_dummy_record(3.0, 0);
        e1.timestamp = today.and_hms_opt(17, 0, 0).unwrap().and_utc();
        e1.input_tokens = 10_000;

        let mut e_mid = create_dummy_record(3.0, 0);
        e_mid.timestamp = today.and_hms_opt(17, 10, 0).unwrap().and_utc();
        e_mid.input_tokens = 10_000;

        let mut e2 = create_dummy_record(3.0, 0);
        e2.timestamp = today.and_hms_opt(17, 20, 0).unwrap().and_utc();
        e2.input_tokens = 10_000;

        let pace =
            compute_active_pace_for_date(&[y_rec, m1, m2, e1, e_mid, e2], today, TimezoneMode::Utc);
        assert!(pace.is_active());
        assert_eq!(pace.active_secs, 1800);
        assert_eq!(pace.window_tokens, 60_000);
        assert!((pace.window_cost - 15.0).abs() < 1e-9);
        assert!((pace.cost_per_hour - 30.0).abs() < 1e-9);
        assert!((pace.tokens_per_min - 2000.0).abs() < 1e-9);
    }

    #[test]
    fn pace_projection_handles_early_window_on_pace_ahead_and_behind() {
        let date = NaiveDate::from_ymd_opt(2026, 6, 15).expect("valid date");
        let budget = BudgetConfig {
            daily: Some(100.0),
            weekly: Some(700.0),
            monthly: Some(3000.0),
            workdays_only: false,
        };

        // 01:00 UTC => 1/24 = 4.17% < 8% => EarlyWindow with projected_spend = None
        let early_now = date.and_hms_opt(1, 0, 0).unwrap().and_utc();
        let mut rec = create_dummy_record(10.0, 0);
        rec.timestamp = date.and_hms_opt(0, 30, 0).unwrap().and_utc();
        let early = evaluate_in_at(&[rec.clone()], &budget, TimezoneMode::Utc, early_now);
        let d_early = early.daily.unwrap();
        assert_eq!(d_early.pace_status, PaceStatus::EarlyWindow);
        assert_eq!(d_early.projected_spend, None);

        // 12:00 UTC => 50% elapsed
        let noon = date.and_hms_opt(12, 0, 0).unwrap().and_utc();
        // $50 spent at 50% => $100 projected == limit => OnPace (within +/-10%)
        let mut rec_on = rec.clone();
        rec_on.cost_usd = Some(50.0);
        let on_pace = evaluate_in_at(&[rec_on], &budget, TimezoneMode::Utc, noon);
        let d_on = on_pace.daily.unwrap();
        assert_eq!(d_on.pace_status, PaceStatus::OnPace);
        assert!((d_on.projected_spend.unwrap() - 100.0).abs() < 1e-6);

        // $60 spent at 50% => $120 projected > 110 => Ahead
        let mut rec_ahead = rec.clone();
        rec_ahead.cost_usd = Some(60.0);
        let ahead = evaluate_in_at(&[rec_ahead], &budget, TimezoneMode::Utc, noon);
        assert_eq!(ahead.daily.unwrap().pace_status, PaceStatus::Ahead);
        assert!((ahead.daily.unwrap().projected_spend.unwrap() - 120.0).abs() < 1e-6);

        // $40 spent at 50% => $80 projected < 90 => Behind
        let mut rec_behind = rec;
        rec_behind.cost_usd = Some(40.0);
        let behind = evaluate_in_at(&[rec_behind], &budget, TimezoneMode::Utc, noon);
        assert_eq!(behind.daily.unwrap().pace_status, PaceStatus::Behind);
        assert!((behind.daily.unwrap().projected_spend.unwrap() - 80.0).abs() < 1e-6);
    }

    #[test]
    fn day_start_steps_forward_across_dst_spring_forward_midnight_gap() {
        use chrono::Timelike;

        let date = NaiveDate::from_ymd_opt(2026, 10, 18).unwrap();
        let expected_0100 = date.and_hms_opt(4, 0, 0).unwrap().and_utc(); // e.g. 01:00 UTC-3
        let resolved_1h = timestamp::resolve_midnight_with_resolver(date, |naive| {
            if naive.hour() == 0 {
                None // spring-forward gap at 00:00
            } else {
                Some(expected_0100)
            }
        });
        assert_eq!(resolved_1h, expected_0100);

        let expected_0200 = date.and_hms_opt(5, 0, 0).unwrap().and_utc();
        let resolved_2h = timestamp::resolve_midnight_with_resolver(date, |naive| {
            if naive.hour() < 2 {
                None
            } else {
                Some(expected_0200)
            }
        });
        assert_eq!(resolved_2h, expected_0200);
    }

    #[test]
    fn compute_cache_warmth_picks_most_urgent_session_and_honors_1h_tier() {
        let now = Utc::now();

        // Session A: 5m tier, 4m elapsed -> 60s remaining (most urgent)
        let mut s_a = create_dummy_record(0.5, 0);
        s_a.timestamp = now - Duration::seconds(240);
        s_a.session_id = Some("sess-a".to_string());
        s_a.model = Some("claude-opus-4-6".to_string());
        s_a.cache_read_tokens = 80_000;

        // Session B: 1h tier, 20m elapsed -> 40m remaining
        let mut s_b = create_dummy_record(1.2, 0);
        s_b.timestamp = now - Duration::minutes(20);
        s_b.session_id = Some("sess-b".to_string());
        s_b.model = Some("claude-opus-4-6".to_string());
        s_b.cache_creation_1h_tokens = 120_000;

        // Session C: 5m tier, 6m elapsed -> expired
        let mut s_c = create_dummy_record(0.3, 0);
        s_c.timestamp = now - Duration::minutes(6);
        s_c.session_id = Some("sess-c".to_string());
        s_c.cache_read_tokens = 50_000;

        let warmth = compute_cache_warmth_refs_at([&s_a, &s_b, &s_c], None, false, now)
            .expect("warm session expected");
        assert_eq!(warmth.session_id, "sess-a");
        assert_eq!(warmth.ttl_tier, CacheTtlTier::FiveMin);
        assert_eq!(warmth.remaining_secs, 60);
        assert_eq!(warmth.warm_session_count, 2);
        assert_eq!(format_cache_warmth(&warmth), "Cache 01:00");

        // Once sess-a expires at 5m, sess-b (1h tier) stays warm!
        let warmth_b = compute_cache_warmth_refs_at([&s_b, &s_c], None, false, now)
            .expect("1h session expected");
        assert_eq!(warmth_b.session_id, "sess-b");
        assert_eq!(warmth_b.ttl_tier, CacheTtlTier::OneHour);
        assert_eq!(warmth_b.ttl_secs, 3600);
        assert_eq!(warmth_b.remaining_secs, 2400);
    }

    #[test]
    fn workdays_only_pacing_scales_over_mon_fri_and_caps_on_weekend() {
        // 2026-06-17 is a Wednesday (Mon 15 .. Fri 19 = 5 workdays, 120h total)
        let wed_noon = NaiveDate::from_ymd_opt(2026, 6, 17)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc();
        let mut rec = create_dummy_record(50.0, 0);
        rec.timestamp = wed_noon;

        let workday_budget = BudgetConfig {
            daily: None,
            weekly: Some(100.0),
            monthly: None,
            workdays_only: true,
        };
        let status = evaluate_in_at(&[rec.clone()], &workday_budget, TimezoneMode::Utc, wed_noon);
        assert!(status.workdays_only);
        let weekly = status.weekly.unwrap();
        // Wed 12:00 is 60h / 120h = 50% -> $50 projects to $100 OnPace!
        let proj = weekly.projected_spend.expect("projected");
        assert!((proj - 100.0).abs() < 1e-6, "proj={proj}");
        assert_eq!(weekly.pace_status, PaceStatus::OnPace);

        // Weekend (Saturday 2026-06-20): all 5 workdays completed -> elapsed = 100%, no div-by-zero
        let sat_afternoon = NaiveDate::from_ymd_opt(2026, 6, 20)
            .unwrap()
            .and_hms_opt(15, 0, 0)
            .unwrap()
            .and_utc();
        let sat_status = evaluate_in_at(&[rec], &workday_budget, TimezoneMode::Utc, sat_afternoon);
        let sat_proj = sat_status.weekly.unwrap().projected_spend.unwrap();
        assert!((sat_proj - 50.0).abs() < 1e-6, "sat_proj={sat_proj}");

        // Pure weekend slice with 0 workdays returns 0.0 safely
        let sat_d = NaiveDate::from_ymd_opt(2026, 6, 20).unwrap();
        let sun_d = NaiveDate::from_ymd_opt(2026, 6, 22).unwrap();
        assert_eq!(
            elapsed_fraction(sat_d, sun_d, TimezoneMode::Utc, sat_afternoon, true),
            0.0
        );
    }

    #[test]
    fn cache_warmth_ignores_zero_cache_turns_prefers_5m_cliff_and_breaks_ties() {
        let now = Utc::now();
        // 1h write at -600s followed by a non-cache turn at -60s must keep the 3000s 1h timer.
        let mut r_1h = create_dummy_record(0.0, 0);
        r_1h.timestamp = now - Duration::seconds(600);
        r_1h.session_id = Some("sess-1h".to_string());
        r_1h.cache_creation_1h_tokens = 10_000;
        let mut r_zero = create_dummy_record(0.0, 0);
        r_zero.timestamp = now - Duration::seconds(60);
        r_zero.session_id = Some("sess-1h".to_string());

        let only_1h = compute_cache_warmth_refs_at([&r_zero, &r_1h], None, false, now)
            .expect("1h session stays warm");
        assert_eq!(only_1h.ttl_tier, CacheTtlTier::OneHour);
        assert_eq!(only_1h.remaining_secs, 3000);

        // Adding a 5m write at -120s in the same session surfaces the urgent 180s 5m cliff.
        let mut r_5m = create_dummy_record(0.0, 0);
        r_5m.timestamp = now - Duration::seconds(120);
        r_5m.session_id = Some("sess-1h".to_string());
        r_5m.cache_creation_tokens = 2_000;
        let urgent = compute_cache_warmth_refs_at([&r_1h, &r_5m, &r_zero], None, false, now)
            .expect("5m cliff should take precedence over older 1h tier");
        assert_eq!(urgent.ttl_tier, CacheTtlTier::FiveMin);
        assert_eq!(urgent.remaining_secs, 180);

        // Exact tie-breaker picks lexicographically smallest session_id deterministically.
        let mut tie_b = create_dummy_record(0.0, 0);
        tie_b.timestamp = now - Duration::seconds(100);
        tie_b.session_id = Some("sess-b".to_string());
        tie_b.cache_read_tokens = 1_000;
        let mut tie_a = create_dummy_record(0.0, 0);
        tie_a.timestamp = now - Duration::seconds(100);
        tie_a.session_id = Some("sess-a".to_string());
        tie_a.cache_read_tokens = 1_000;
        let tied = compute_cache_warmth_refs_at([&tie_b, &tie_a], None, false, now)
            .expect("deterministic winner");
        assert_eq!(tied.session_id, "sess-a");
    }

    #[test]
    fn burn_rate_and_cache_warmth_respect_active_display_currency() {
        let rate = BurnRate {
            tokens_per_min: 600.0,
            cost_per_hour: 30.0,
            window_tokens: 3000,
            window_cost: 2.5,
            active_secs: 300,
        };
        let warmth = CacheWarmth {
            session_id: "s1".to_string(),
            provider: "claude-code".to_string(),
            model: Some("claude-sonnet-4-6".to_string()),
            ttl_tier: CacheTtlTier::FiveMin,
            ttl_secs: 300,
            remaining_secs: 90,
            warm_tokens: 10_000,
            rebuild_cost_usd: Some(0.50),
            warm_session_count: 1,
        };

        let _eur = crate::currency::TestCurrencyGuard::set(crate::currency::CurrencySpec {
            code: "EUR".into(),
            symbol: "€".into(),
            decimals: 2,
            rate_per_usd: 0.9,
        });
        assert_eq!(format_burn_rate(&rate), "€27.00/hr · 600/m");
        assert_eq!(format_cache_warmth(&warmth), "Cache 01:30 · ~€0.45");

        let _jpy = crate::currency::TestCurrencyGuard::set(crate::currency::CurrencySpec {
            code: "JPY".into(),
            symbol: "¥".into(),
            decimals: 0,
            rate_per_usd: 150.0,
        });
        assert_eq!(format_burn_rate(&rate), "¥4500/hr · 600/m");
        assert_eq!(format_cache_warmth(&warmth), "Cache 01:30 · ~¥75");
    }
}
