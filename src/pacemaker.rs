use chrono::{DateTime, Duration, NaiveDate, Utc};

use crate::config::{BudgetConfig, TimezoneMode};
use crate::render::format_tokens_short;
use crate::timestamp;
use crate::types::Record;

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
        "${:.2}/hr · {}/m",
        rate.cost_per_hour,
        format_tokens_short(rounded_tpm)
    )
}

/// Spending versus limit for a single budget period.
#[derive(Debug, Clone, Copy)]
#[must_use]
pub struct BudgetPeriod {
    pub spent: f64,
    pub limit: f64,
}

/// Spending status across all configured budget periods.
#[derive(Debug, Clone, Copy)]
#[must_use]
pub struct BudgetStatus {
    pub daily: Option<BudgetPeriod>,
    pub weekly: Option<BudgetPeriod>,
    pub monthly: Option<BudgetPeriod>,
}

/// Evaluate spending against budget limits in UTC.
#[allow(dead_code)]
pub fn evaluate(entries: &[Record], budget: &BudgetConfig) -> BudgetStatus {
    evaluate_in(entries, budget, TimezoneMode::Utc)
}

/// Evaluate spending against budget limits in `tz`.
pub fn evaluate_in(entries: &[Record], budget: &BudgetConfig, tz: TimezoneMode) -> BudgetStatus {
    let daily = budget.daily.map(|limit| {
        let spent = sum_cost_since(entries, timestamp::today_in(tz), tz);
        BudgetPeriod { spent, limit }
    });

    let weekly = budget.weekly.map(|limit| {
        let spent = sum_cost_since(entries, timestamp::start_of_week_in(tz), tz);
        BudgetPeriod { spent, limit }
    });

    let monthly = budget.monthly.map(|limit| {
        let spent = sum_cost_since(entries, timestamp::start_of_month_in(tz), tz);
        BudgetPeriod { spent, limit }
    });

    BudgetStatus {
        daily,
        weekly,
        monthly,
    }
}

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
}
