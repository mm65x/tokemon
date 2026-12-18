use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Datelike, NaiveDate, Utc};

use crate::config::TimezoneMode;
use crate::display;
use crate::timestamp;
use crate::types::{GroupBy, ModelUsage, PeriodSummary, Record, SessionSummary};

fn daily_bucket(date: NaiveDate) -> NaiveDate {
    date
}

fn daily_label(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

fn weekly_bucket(date: NaiveDate) -> NaiveDate {
    let iso = date.iso_week();
    // Use Monday of the ISO week as the representative date
    NaiveDate::from_isoywd_opt(iso.year(), iso.week(), chrono::Weekday::Mon).unwrap_or(date)
}

fn weekly_label(monday: NaiveDate) -> String {
    let iso = monday.iso_week();
    let sunday = monday + chrono::Duration::days(6);
    format!(
        "{}-W{:02} ({} - {})",
        iso.year(),
        iso.week(),
        monday.format("%b %d"),
        sunday.format("%b %d")
    )
}

fn monthly_bucket(date: NaiveDate) -> NaiveDate {
    NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date)
}

fn monthly_label(first: NaiveDate) -> String {
    first.format("%B %Y").to_string()
}

/// Group entries by date in `Utc`, then by model within each date.
#[allow(dead_code)]
#[must_use]
pub fn aggregate_daily(entries: &[Record]) -> Vec<PeriodSummary> {
    aggregate_daily_in(entries, TimezoneMode::Utc)
}

/// Group entries by date in `tz`, then by model within each date.
#[must_use]
pub fn aggregate_daily_in(entries: &[Record], tz: TimezoneMode) -> Vec<PeriodSummary> {
    aggregate_periods_iter(entries.iter(), tz, daily_bucket, daily_label)
}

/// Group borrowed record references by date in `tz`, then by model within each date.
#[must_use]
pub fn aggregate_daily_refs_in(entries: &[&Record], tz: TimezoneMode) -> Vec<PeriodSummary> {
    aggregate_periods_iter(entries.iter().copied(), tz, daily_bucket, daily_label)
}

/// Group entries by ISO week in `Utc`.
#[allow(dead_code)]
#[must_use]
pub fn aggregate_weekly(entries: &[Record]) -> Vec<PeriodSummary> {
    aggregate_weekly_in(entries, TimezoneMode::Utc)
}

/// Group entries by ISO week in `tz`.
#[must_use]
pub fn aggregate_weekly_in(entries: &[Record], tz: TimezoneMode) -> Vec<PeriodSummary> {
    aggregate_periods_iter(entries.iter(), tz, weekly_bucket, weekly_label)
}

/// Group borrowed record references by ISO week in `tz`.
#[must_use]
pub fn aggregate_weekly_refs_in(entries: &[&Record], tz: TimezoneMode) -> Vec<PeriodSummary> {
    aggregate_periods_iter(entries.iter().copied(), tz, weekly_bucket, weekly_label)
}

/// Group entries by month in `Utc`.
#[allow(dead_code)]
#[must_use]
pub fn aggregate_monthly(entries: &[Record]) -> Vec<PeriodSummary> {
    aggregate_monthly_in(entries, TimezoneMode::Utc)
}

/// Group entries by month in `tz`.
#[must_use]
pub fn aggregate_monthly_in(entries: &[Record], tz: TimezoneMode) -> Vec<PeriodSummary> {
    aggregate_periods_iter(entries.iter(), tz, monthly_bucket, monthly_label)
}

/// Group borrowed record references by month in `tz`.
#[allow(dead_code)]
#[must_use]
pub fn aggregate_monthly_refs_in(entries: &[&Record], tz: TimezoneMode) -> Vec<PeriodSummary> {
    aggregate_periods_iter(entries.iter().copied(), tz, monthly_bucket, monthly_label)
}

/// Apply date range filter in `Utc`.
#[allow(dead_code)]
#[must_use]
pub fn filter_by_date(
    entries: Vec<Record>,
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
) -> Vec<Record> {
    filter_by_date_in(entries, since, until, TimezoneMode::Utc)
}

/// Apply date range filter in `tz`.
#[must_use]
pub fn filter_by_date_in(
    entries: Vec<Record>,
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
    tz: TimezoneMode,
) -> Vec<Record> {
    entries
        .into_iter()
        .filter(|e| {
            let date = timestamp::date_for(e.timestamp, tz);
            since.is_none_or(|s| date >= s) && until.is_none_or(|u| date <= u)
        })
        .collect()
}

/// Group entries by session_id, compute totals per session in `Utc`.
#[allow(dead_code)]
#[must_use]
pub fn aggregate_by_session(entries: &[Record]) -> Vec<SessionSummary> {
    aggregate_by_session_in(entries, TimezoneMode::Utc)
}

/// Group entries by session_id, compute totals per session in `tz`.
#[must_use]
pub fn aggregate_by_session_in(entries: &[Record], tz: TimezoneMode) -> Vec<SessionSummary> {
    aggregate_by_session_iter(entries.iter(), tz)
}

/// Group borrowed record references by session_id, compute totals per session in `tz`.
#[must_use]
pub fn aggregate_by_session_refs_in(entries: &[&Record], tz: TimezoneMode) -> Vec<SessionSummary> {
    aggregate_by_session_iter(entries.iter().copied(), tz)
}

struct SessionAccum<'a> {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    thinking_tokens: u64,
    cost: f64,
    request_count: u64,
    unpriced_requests: u64,
    model_tokens: HashMap<&'a str, u64>,
    earliest: DateTime<Utc>,
    client: &'a str,
}

fn aggregate_by_session_iter<'a, I>(entries: I, tz: TimezoneMode) -> Vec<SessionSummary>
where
    I: IntoIterator<Item = &'a Record>,
{
    let mut grouped: HashMap<&'a str, SessionAccum<'a>> = HashMap::new();

    for r in entries {
        let Some(ref sid) = r.session_id else {
            continue;
        };
        let acc = grouped.entry(sid.as_str()).or_insert_with(|| SessionAccum {
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            thinking_tokens: 0,
            cost: 0.0,
            request_count: 0,
            unpriced_requests: 0,
            model_tokens: HashMap::new(),
            earliest: r.timestamp,
            client: r.provider.as_ref(),
        });

        acc.input_tokens += r.input_tokens;
        acc.output_tokens += r.output_tokens;
        acc.cache_read_tokens += r.cache_read_tokens;
        acc.cache_creation_tokens += r
            .cache_creation_tokens
            .saturating_add(r.cache_creation_1h_tokens);
        acc.thinking_tokens += r.thinking_tokens;
        acc.request_count += 1;
        match r.cost_usd {
            Some(c) => acc.cost += c,
            None => acc.unpriced_requests += 1,
        }

        let model = r.model.as_deref().unwrap_or("unknown");
        *acc.model_tokens.entry(model).or_default() += r.total_tokens();

        if r.timestamp < acc.earliest {
            acc.earliest = r.timestamp;
            acc.client = r.provider.as_ref();
        }
    }

    let mut sessions: Vec<SessionSummary> = grouped
        .into_iter()
        .map(|(sid, acc)| {
            let total = acc.input_tokens
                + acc.output_tokens
                + acc.cache_read_tokens
                + acc.cache_creation_tokens
                + acc.thinking_tokens;

            let dominant_model = acc
                .model_tokens
                .into_iter()
                .max_by(|(m_a, t_a), (m_b, t_b)| t_a.cmp(t_b).then_with(|| m_b.cmp(m_a)))
                .map_or("unknown", |(m, _)| m);

            SessionSummary {
                session_id: sid.to_string(),
                date: timestamp::date_for(acc.earliest, tz),
                client: display::display_client(acc.client).into_owned(),
                raw_client: acc.client.to_string(),
                dominant_model: display::display_model(dominant_model),
                raw_dominant_model: dominant_model.to_string(),
                input_tokens: acc.input_tokens,
                output_tokens: acc.output_tokens,
                cache_read_tokens: acc.cache_read_tokens,
                cache_creation_tokens: acc.cache_creation_tokens,
                thinking_tokens: acc.thinking_tokens,
                total_tokens: total,
                cost: acc.cost,
                request_count: acc.request_count,
                unpriced_requests: acc.unpriced_requests,
            }
        })
        .collect();

    // Sort by cost descending, with deterministic tiebreakers for equal/zero cost
    sessions.sort_unstable_by(|a, b| {
        b.cost
            .total_cmp(&a.cost)
            .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    sessions
}

/// Aggregate `PeriodSummary` model usages into a flat `Vec<ModelUsage>`
/// grouped by the selected `GroupBy` mode. Used by both `recompute_detail`
/// and `compute_all_time_base`.
pub fn aggregate_summaries_to_models(
    summaries: &[PeriodSummary],
    group_by: GroupBy,
) -> Vec<ModelUsage> {
    let mut model_map: HashMap<(String, String), ModelUsage> = HashMap::new();

    for summary in summaries {
        for mu in &summary.models {
            let key = match group_by {
                GroupBy::Model => (mu.model.clone(), String::new()),
                GroupBy::ModelClient => (mu.model.clone(), mu.provider.clone()),
                GroupBy::Client => (String::new(), mu.provider.clone()),
            };
            let entry = model_map.entry(key).or_insert_with(|| match group_by {
                GroupBy::Model => ModelUsage {
                    model: mu.model.clone(),
                    raw_model: mu.model.clone(),
                    provider: String::new(),
                    ..Default::default()
                },
                GroupBy::ModelClient => ModelUsage {
                    model: mu.model.clone(),
                    raw_model: mu.raw_model.clone(),
                    provider: mu.provider.clone(),
                    ..Default::default()
                },
                GroupBy::Client => ModelUsage {
                    model: String::new(),
                    raw_model: String::new(),
                    provider: mu.provider.clone(),
                    ..Default::default()
                },
            });
            entry.accumulate(mu);
        }
    }

    model_map.into_values().collect()
}

/// Merge two sets of `ModelUsage` by summing values for matching keys.
pub fn merge_model_usages(base: &[ModelUsage], window: &[ModelUsage]) -> Vec<ModelUsage> {
    let mut map: HashMap<(String, String), ModelUsage> = HashMap::new();

    for mu in base.iter().chain(window.iter()) {
        let key = (mu.model.clone(), mu.provider.clone());
        let entry = map.entry(key).or_insert_with(|| ModelUsage {
            model: mu.model.clone(),
            raw_model: mu.raw_model.clone(),
            provider: mu.provider.clone(),
            ..Default::default()
        });
        entry.accumulate(mu);
    }

    map.into_values().collect()
}

struct PeriodAccum<'a> {
    label: String,
    model_map: HashMap<(&'a str, usize), ModelUsage>,
}

fn aggregate_periods_iter<'a, I, B, L>(
    entries: I,
    tz: TimezoneMode,
    bucket_fn: B,
    label_fn: L,
) -> Vec<PeriodSummary>
where
    I: IntoIterator<Item = &'a Record>,
    B: Fn(NaiveDate) -> NaiveDate,
    L: Fn(NaiveDate) -> String,
{
    let mut raw_to_norm_id: HashMap<&'a str, usize> = HashMap::new();
    let mut norm_to_id: HashMap<String, usize> = HashMap::new();
    let mut norms: Vec<String> = Vec::new();
    let mut grouped: BTreeMap<NaiveDate, PeriodAccum<'a>> = BTreeMap::new();

    for entry in entries {
        let date = timestamp::date_for(entry.timestamp, tz);
        let bucket = bucket_fn(date);
        let period = grouped.entry(bucket).or_insert_with(|| PeriodAccum {
            label: label_fn(bucket),
            model_map: HashMap::new(),
        });

        let raw_model = entry.model.as_deref().unwrap_or("unknown");
        let norm_id = *raw_to_norm_id.entry(raw_model).or_insert_with(|| {
            let norm = display::normalize_model(raw_model);
            if let Some(&id) = norm_to_id.get(&norm) {
                id
            } else {
                let id = norms.len();
                norm_to_id.insert(norm.clone(), id);
                norms.push(norm);
                id
            }
        });

        // Key by (provider, normalized_model) so the same model used via
        // different routing prefixes (e.g., "vertexai.claude-opus-4-6"
        // from OpenCode vs "claude-opus-4-6" from Claude Code) still
        // aggregates as separate rows per client, but doesn't create
        // duplicate model entries within the same client.
        let provider: &'a str = entry.provider.as_ref();
        let mu = period
            .model_map
            .entry((provider, norm_id))
            .or_insert_with(|| ModelUsage {
                model: norms[norm_id].clone(),
                raw_model: raw_model.to_string(),
                provider: provider.to_string(),
                ..Default::default()
            });

        mu.input_tokens += entry.input_tokens;
        mu.output_tokens += entry.output_tokens;
        mu.cache_read_tokens += entry.cache_read_tokens;
        mu.cache_creation_tokens += entry
            .cache_creation_tokens
            .saturating_add(entry.cache_creation_1h_tokens);
        mu.thinking_tokens += entry.thinking_tokens;
        match entry.cost_usd {
            Some(c) => mu.cost_usd += c,
            None => mu.unpriced_requests += 1,
        }
        mu.request_count += 1;
    }

    grouped
        .into_iter()
        .map(|(date, period)| {
            let models: Vec<ModelUsage> = period.model_map.into_values().collect();

            let total_input: u64 = models.iter().map(|m| m.input_tokens).sum();
            let total_output: u64 = models.iter().map(|m| m.output_tokens).sum();
            let total_thinking: u64 = models.iter().map(|m| m.thinking_tokens).sum();
            let total_cost: f64 = models.iter().map(|m| m.cost_usd).sum();
            let total_requests: u64 = models.iter().map(|m| m.request_count).sum();
            let unpriced_requests: u64 = models.iter().map(|m| m.unpriced_requests).sum();

            PeriodSummary {
                date,
                label: period.label,
                models,
                total_input,
                total_output,
                total_thinking,
                total_cost,
                total_requests,
                unpriced_requests,
                total_cache_creation_override: None,
                total_cache_read_override: None,
            }
        })
        .collect()
}

/// Recompute a `PeriodSummary`'s aggregate totals from its `models` slice.
pub fn recompute_summary_totals(summary: &mut PeriodSummary) {
    summary.total_cache_creation_override = None;
    summary.total_cache_read_override = None;
    summary.total_input = summary.models.iter().map(|m| m.input_tokens).sum();
    summary.total_output = summary.models.iter().map(|m| m.output_tokens).sum();
    summary.total_thinking = summary.models.iter().map(|m| m.thinking_tokens).sum();
    summary.total_cost = summary.models.iter().map(|m| m.cost_usd).sum();
    summary.total_requests = summary.models.iter().map(|m| m.request_count).sum();
    summary.unpriced_requests = summary.models.iter().map(|m| m.unpriced_requests).sum();
}

/// Zero all `unpriced_requests` counters across summaries and their model rows.
/// Used when cost calculation is intentionally disabled (`--no-cost`).
pub fn clear_unpriced_counts(summaries: &mut [PeriodSummary]) {
    for summary in summaries {
        summary.unpriced_requests = 0;
        for mu in &mut summary.models {
            mu.unpriced_requests = 0;
        }
    }
}

/// Compute `(unpriced_requests, unpriced_models, priced_coverage_pct)` across summaries.
#[must_use]
pub fn summarize_unpriced(summaries: &[PeriodSummary]) -> (u64, Vec<String>, Option<f64>) {
    let mut total_requests = 0u64;
    let mut unpriced_requests = 0u64;
    let mut unpriced_models = std::collections::BTreeSet::new();

    for summary in summaries {
        total_requests = total_requests.saturating_add(summary.total_requests);
        unpriced_requests = unpriced_requests.saturating_add(summary.unpriced_requests);
        for mu in &summary.models {
            if mu.unpriced_requests > 0 {
                unpriced_models.insert(mu.model.clone());
            }
        }
    }

    let coverage = if total_requests == 0 {
        None
    } else {
        let priced = total_requests.saturating_sub(unpriced_requests) as f64;
        let pct = (priced / total_requests as f64) * 100.0;
        Some((pct * 10.0).round() / 10.0)
    };

    (
        unpriced_requests,
        unpriced_models.into_iter().collect(),
        coverage,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GroupBy, ModelUsage, Record};
    use chrono::{NaiveDate, TimeZone, Utc};
    use std::borrow::Cow;

    fn make_record(
        timestamp_sec: i64,
        model: &str,
        provider: &str,
        input: u64,
        output: u64,
    ) -> Record {
        Record {
            timestamp: Utc.timestamp_opt(timestamp_sec, 0).unwrap(),
            provider: Cow::Owned(provider.to_string()),
            model: Some(model.to_string()),
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(0.1),
            message_id: None,
            request_id: None,
            session_id: None,
        }
    }

    #[test]
    fn test_aggregate_daily() {
        // Records on two different days
        // Day 1: 2023-01-01T00:00:00Z (1672531200)
        // Day 2: 2023-01-02T00:00:00Z (1672617600)
        let r1 = make_record(1672531200, "model-a", "prov-a", 10, 20); // Day 1
        let r2 = make_record(1672534800, "model-a", "prov-a", 15, 25); // Day 1
        let r3 = make_record(1672617600, "model-b", "prov-b", 100, 200); // Day 2

        let summaries = aggregate_daily(&[r1, r2, r3]);
        assert_eq!(summaries.len(), 2);

        // Check Day 1
        let day1 = summaries
            .iter()
            .find(|s| s.date == NaiveDate::from_ymd_opt(2023, 1, 1).unwrap())
            .unwrap();
        assert_eq!(day1.total_input, 25);
        assert_eq!(day1.total_output, 45);
        assert_eq!(day1.total_requests, 2);
        assert_eq!(day1.models.len(), 1);
        assert_eq!(day1.models[0].model, "model-a");

        // Check Day 2
        let day2 = summaries
            .iter()
            .find(|s| s.date == NaiveDate::from_ymd_opt(2023, 1, 2).unwrap())
            .unwrap();
        assert_eq!(day2.total_input, 100);
        assert_eq!(day2.total_requests, 1);
        assert_eq!(day2.models.len(), 1);
    }

    #[test]
    fn test_merge_model_usages() {
        let mu1 = ModelUsage {
            model: "m1".to_string(),
            raw_model: "raw-m1".to_string(),
            provider: "p1".to_string(),
            input_tokens: 10,
            ..Default::default()
        };
        let mu2 = ModelUsage {
            model: "m2".to_string(),
            raw_model: "raw-m2".to_string(),
            provider: "p1".to_string(),
            input_tokens: 20,
            ..Default::default()
        };
        let mu3 = ModelUsage {
            // matches mu1 key
            model: "m1".to_string(),
            raw_model: "raw-m1".to_string(),
            provider: "p1".to_string(),
            input_tokens: 30,
            ..Default::default()
        };

        let base = vec![mu1.clone(), mu2.clone()];
        let window = vec![mu3.clone()];

        let merged = merge_model_usages(&base, &window);
        assert_eq!(merged.len(), 2);

        let m1_merged = merged.iter().find(|m| m.model == "m1").unwrap();
        assert_eq!(m1_merged.input_tokens, 40); // 10 + 30

        let m2_merged = merged.iter().find(|m| m.model == "m2").unwrap();
        assert_eq!(m2_merged.input_tokens, 20);
    }

    #[test]
    fn test_aggregate_summaries_to_models() {
        let mu1 = ModelUsage {
            model: "m1".to_string(),
            raw_model: "raw-m1".to_string(),
            provider: "p1".to_string(),
            input_tokens: 10,
            ..Default::default()
        };
        let mu2 = ModelUsage {
            model: "m1".to_string(),
            raw_model: "raw-m1".to_string(),
            provider: "p2".to_string(), // different provider, same model
            input_tokens: 20,
            ..Default::default()
        };
        let mu3 = ModelUsage {
            model: "m2".to_string(),
            raw_model: "raw-m2".to_string(),
            provider: "p1".to_string(),
            input_tokens: 30,
            ..Default::default()
        };

        let summary = PeriodSummary {
            date: NaiveDate::from_ymd_opt(2023, 1, 1).unwrap(),
            label: "test".to_string(),
            models: vec![mu1, mu2, mu3],
            total_input: 60,
            total_output: 0,
            total_thinking: 0,
            total_cost: 0.0,
            total_requests: 3,
            unpriced_requests: 0,
            total_cache_creation_override: None,
            total_cache_read_override: None,
        };
        let summaries = vec![summary];

        // GroupBy::Model
        let by_model = aggregate_summaries_to_models(&summaries, GroupBy::Model);
        assert_eq!(by_model.len(), 2); // m1 and m2
        let m1_agg = by_model.iter().find(|m| m.model == "m1").unwrap();
        assert_eq!(m1_agg.input_tokens, 30); // p1 (10) + p2 (20)

        // GroupBy::ModelClient
        let by_model_client = aggregate_summaries_to_models(&summaries, GroupBy::ModelClient);
        assert_eq!(by_model_client.len(), 3); // m1+p1, m1+p2, m2+p1

        // GroupBy::Client
        let by_client = aggregate_summaries_to_models(&summaries, GroupBy::Client);
        assert_eq!(by_client.len(), 2); // p1 and p2
        let p1_agg = by_client.iter().find(|m| m.provider == "p1").unwrap();
        assert_eq!(p1_agg.input_tokens, 40); // m1 (10) + m2 (30)
    }

    #[test]
    fn refs_aggregations_match_slice_aggregations() {
        let mut r1 = make_record(
            1_672_531_200,
            "claude-opus-4-6-20260101",
            "claude-code",
            10,
            5,
        );
        r1.session_id = Some("s1".to_string());
        let mut r2 = make_record(1_672_534_800, "claude-opus-4-6", "claude-code", 20, 10);
        r2.session_id = Some("s1".to_string());
        let mut r3 = make_record(1_673_136_000, "gpt-5", "codex", 30, 15);
        r3.session_id = Some("s2".to_string());

        let records = vec![r1, r2, r3];
        let refs: Vec<&Record> = records.iter().collect();

        let daily = aggregate_daily_in(&records, TimezoneMode::Utc);
        let daily_refs = aggregate_daily_refs_in(&refs, TimezoneMode::Utc);
        assert_eq!(daily.len(), daily_refs.len());
        assert_eq!(daily[0].label, daily_refs[0].label);
        assert_eq!(daily[0].total_input, daily_refs[0].total_input);
        assert_eq!(daily[0].models.len(), 1);
        assert_eq!(daily[0].models[0].raw_model, "claude-opus-4-6-20260101");

        let weekly = aggregate_weekly_in(&records, TimezoneMode::Utc);
        let weekly_refs = aggregate_weekly_refs_in(&refs, TimezoneMode::Utc);
        assert_eq!(weekly.len(), weekly_refs.len());
        assert_eq!(weekly[0].label, weekly_refs[0].label);

        let monthly = aggregate_monthly_in(&records, TimezoneMode::Utc);
        let monthly_refs = aggregate_monthly_refs_in(&refs, TimezoneMode::Utc);
        assert_eq!(monthly.len(), monthly_refs.len());
        assert_eq!(monthly[0].label, monthly_refs[0].label);

        let sessions = aggregate_by_session_in(&records, TimezoneMode::Utc);
        let sessions_refs = aggregate_by_session_refs_in(&refs, TimezoneMode::Utc);
        assert_eq!(sessions.len(), sessions_refs.len());
        assert_eq!(sessions[0].session_id, sessions_refs[0].session_id);
        assert_eq!(sessions[0].total_tokens, sessions_refs[0].total_tokens);
    }

    #[test]
    fn tracks_unpriced_requests_and_1h_cache_tokens() {
        let mut r_priced = make_record(1_672_531_200, "claude-opus-4-6", "claude-code", 10, 5);
        r_priced.cache_creation_tokens = 100;
        r_priced.cache_creation_1h_tokens = 250;
        r_priced.cost_usd = Some(0.5);

        let mut r_unpriced = make_record(1_672_534_800, "custom-unknown", "claude-code", 20, 10);
        r_unpriced.cost_usd = None;

        let summaries = aggregate_daily(&[r_priced, r_unpriced]);
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].unpriced_requests, 1);
        assert_eq!(summaries[0].total_cache_creation(), 350);
        assert_eq!(summaries[0].total_cost, 0.5);

        let (unpriced_reqs, unpriced_models, cov) = summarize_unpriced(&summaries);
        assert_eq!(unpriced_reqs, 1);
        assert_eq!(unpriced_models, vec!["custom-unknown"]);
        assert_eq!(cov, Some(50.0));
    }

    #[test]
    fn aggregate_by_session_tracks_requests_and_unpriced_requests() {
        let mut r1 = make_record(1_672_531_200, "claude-opus-4-6", "claude-code", 100, 50);
        r1.session_id = Some("sess-1".to_string());
        r1.cost_usd = Some(0.25);

        let mut r2 = make_record(1_672_531_300, "custom-unknown", "claude-code", 200, 20);
        r2.session_id = Some("sess-1".to_string());
        r2.cost_usd = None;

        let mut r3 = make_record(1_672_531_400, "gpt-5", "codex", 300, 30);
        r3.session_id = Some("sess-2".to_string());
        r3.cost_usd = Some(0.10);

        let sessions = aggregate_by_session(&[r1, r2, r3]);
        assert_eq!(sessions.len(), 2);
        let s1 = sessions.iter().find(|s| s.session_id == "sess-1").unwrap();
        assert_eq!(s1.request_count, 2);
        assert_eq!(s1.unpriced_requests, 1);
        let s2 = sessions.iter().find(|s| s.session_id == "sess-2").unwrap();
        assert_eq!(s2.request_count, 1);
        assert_eq!(s2.unpriced_requests, 0);
    }
}
