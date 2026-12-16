//! Deterministic in-memory sample dataset for `tokemon top --sample`.

use std::borrow::Cow;

use chrono::{DateTime, Duration, Local, TimeZone, Utc};

use crate::config::TimezoneMode;
use crate::timestamp;
use crate::types::Record;

struct ProviderModelSpec {
    provider: &'static str,
    model: &'static str,
    /// Approximate USD per 1M effective input/output units for realistic costs.
    input_per_m: f64,
    output_per_m: f64,
    cache_read_per_m: f64,
    cache_write_per_m: f64,
    base_input: u64,
    base_output: u64,
    has_cache: bool,
    has_thinking: bool,
}

const SPECS: [ProviderModelSpec; 8] = [
    ProviderModelSpec {
        provider: "claude-code",
        model: "claude-sonnet-4-6",
        input_per_m: 3.0,
        output_per_m: 15.0,
        cache_read_per_m: 0.30,
        cache_write_per_m: 3.75,
        base_input: 18_000,
        base_output: 3_200,
        has_cache: true,
        has_thinking: false,
    },
    ProviderModelSpec {
        provider: "claude-code",
        model: "claude-opus-4-6",
        input_per_m: 15.0,
        output_per_m: 75.0,
        cache_read_per_m: 1.50,
        cache_write_per_m: 18.75,
        base_input: 14_000,
        base_output: 2_800,
        has_cache: true,
        has_thinking: true,
    },
    ProviderModelSpec {
        provider: "codex",
        model: "gpt-5.3-codex",
        input_per_m: 2.0,
        output_per_m: 8.0,
        cache_read_per_m: 0.50,
        cache_write_per_m: 0.0,
        base_input: 22_000,
        base_output: 4_100,
        has_cache: true,
        has_thinking: true,
    },
    ProviderModelSpec {
        provider: "codex",
        model: "o3",
        input_per_m: 2.0,
        output_per_m: 8.0,
        cache_read_per_m: 0.50,
        cache_write_per_m: 0.0,
        base_input: 11_000,
        base_output: 3_400,
        has_cache: true,
        has_thinking: true,
    },
    ProviderModelSpec {
        provider: "gemini",
        model: "gemini-2.5-pro",
        input_per_m: 1.25,
        output_per_m: 10.0,
        cache_read_per_m: 0.31,
        cache_write_per_m: 0.0,
        base_input: 26_000,
        base_output: 2_900,
        has_cache: true,
        has_thinking: true,
    },
    ProviderModelSpec {
        provider: "antigravity",
        model: "gemini-2.5-flash",
        input_per_m: 0.15,
        output_per_m: 0.60,
        cache_read_per_m: 0.04,
        cache_write_per_m: 0.0,
        base_input: 32_000,
        base_output: 4_500,
        has_cache: true,
        has_thinking: false,
    },
    ProviderModelSpec {
        provider: "opencode",
        model: "vertexai.claude-opus-4-6",
        input_per_m: 15.0,
        output_per_m: 75.0,
        cache_read_per_m: 1.50,
        cache_write_per_m: 18.75,
        base_input: 9_500,
        base_output: 1_900,
        has_cache: true,
        has_thinking: true,
    },
    ProviderModelSpec {
        provider: "opencode",
        model: "deepseek-r1",
        input_per_m: 0.55,
        output_per_m: 2.19,
        cache_read_per_m: 0.14,
        cache_write_per_m: 0.0,
        base_input: 16_000,
        base_output: 3_700,
        has_cache: false,
        has_thinking: true,
    },
];

const SESSION_LABELS: [&str; 8] = [
    "tui-themes",
    "query-cache",
    "column-layout",
    "hotkey-map",
    "rollup-tests",
    "export-json",
    "drill-down",
    "smoke-suite",
];

/// Generate 35 days of realistic, deterministic sample usage records ending at `anchor` (UTC).
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub fn generate_sample_records(anchor: DateTime<Utc>) -> Vec<Record> {
    generate_sample_records_in(anchor, TimezoneMode::Utc)
}

/// Generate 35 days of realistic, deterministic sample usage records ending at `anchor` in `tz`.
#[must_use]
pub fn generate_sample_records_in(anchor: DateTime<Utc>, tz: TimezoneMode) -> Vec<Record> {
    let mut records = Vec::new();
    let anchor_date = timestamp::date_for(anchor, tz);

    // Generate recent activity today (relative to `anchor` so burn rate and spike chart are active).
    // Give each provider/model slot its own session so every model has matching sessions on drill-down.
    let today_start = timestamp::start_of_day_in(anchor, tz);
    let today_offsets_mins: [i64; 8] = [52, 43, 34, 27, 19, 13, 7, 2];
    for (slot, mins_ago) in today_offsets_mins.iter().enumerate() {
        let floor_ts = (today_start + Duration::seconds(slot as i64)).min(anchor);
        let ts = (anchor - Duration::minutes(*mins_ago))
            .max(floor_ts)
            .min(anchor);
        let spec = &SPECS[slot % SPECS.len()];
        let seed = mix(0, slot as u64);
        records.push(build_record(
            ts,
            spec,
            seed,
            format!(
                "sample-today-{}",
                SESSION_LABELS[slot % SESSION_LABELS.len()]
            ),
            format!("sample-msg-0-{slot}"),
            format!("sample-req-0-{slot}"),
        ));
    }

    // Generate 34 prior days across all providers so week, month, and 35-day views are populated.
    for day_offset in 1_i64..35 {
        let date = anchor_date - Duration::days(day_offset);
        let entries_on_day = if day_offset % 7 == 0 || day_offset % 7 == 6 {
            3
        } else {
            6
        };
        for slot in 0..entries_on_day {
            let hour = 9 + ((slot as u32 * 2) % 12);
            let minute = ((day_offset as u32 * 13 + slot as u32 * 17) % 55) + 1;
            let Some(naive_dt) = date.and_hms_opt(hour, minute, 0) else {
                continue;
            };
            let ts = match tz {
                TimezoneMode::Utc => Utc.from_utc_datetime(&naive_dt),
                TimezoneMode::Local => Local
                    .from_local_datetime(&naive_dt)
                    .earliest()
                    .map_or_else(|| Utc.from_utc_datetime(&naive_dt), |dt| dt.to_utc()),
                TimezoneMode::Iana(iana) => iana
                    .from_local_datetime(&naive_dt)
                    .earliest()
                    .map_or_else(|| Utc.from_utc_datetime(&naive_dt), |dt| dt.to_utc()),
            }
            .min(anchor);
            let spec_idx = (day_offset as usize + slot * 3) % SPECS.len();
            let spec = &SPECS[spec_idx];
            let seed = mix(day_offset as u64, slot as u64);
            let session_tag = SESSION_LABELS[(day_offset as usize + slot) % SESSION_LABELS.len()];
            records.push(build_record(
                ts,
                spec,
                seed,
                format!("sample-d{day_offset:02}-{session_tag}"),
                format!("sample-msg-{day_offset}-{slot}"),
                format!("sample-req-{day_offset}-{slot}"),
            ));
        }
    }

    records.sort_by_key(|r| r.timestamp);
    records
}

fn build_record(
    timestamp: DateTime<Utc>,
    spec: &ProviderModelSpec,
    seed: u64,
    session_id: String,
    message_id: String,
    request_id: String,
) -> Record {
    let scale = 60 + (seed % 90); // 0.60x .. 1.49x
    let input_tokens = spec.base_input * scale / 100;
    let output_tokens = spec.base_output * scale / 100;
    let cache_read_tokens = if spec.has_cache {
        input_tokens * (2 + (seed % 4))
    } else {
        0
    };
    let cache_creation_tokens = if spec.has_cache && spec.cache_write_per_m > 0.0 {
        input_tokens / 3
    } else {
        0
    };
    let thinking_tokens = if spec.has_thinking {
        output_tokens * (1 + (seed % 3)) / 2
    } else {
        0
    };

    #[allow(clippy::cast_precision_loss)]
    let cost = (input_tokens as f64 * spec.input_per_m
        + (output_tokens + thinking_tokens) as f64 * spec.output_per_m
        + cache_read_tokens as f64 * spec.cache_read_per_m
        + cache_creation_tokens as f64 * spec.cache_write_per_m)
        / 1_000_000.0;

    Record {
        timestamp,
        provider: Cow::Borrowed(spec.provider),
        model: Some(spec.model.to_string()),
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
        cache_creation_1h_tokens: 0,
        thinking_tokens,
        cost_usd: Some((cost * 10_000.0).round() / 10_000.0),
        message_id: Some(message_id),
        request_id: Some(request_id),
        session_id: Some(session_id),
    }
}

const fn mix(day: u64, slot: u64) -> u64 {
    let x = day
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(slot.wrapping_mul(1_442_695_040_888_963_407))
        .wrapping_add(0x9e37_79b9_7f4a_7c15);
    x ^ (x >> 30)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use chrono::{TimeZone, Utc};

    use super::*;

    #[test]
    fn sample_records_are_deterministic_and_cover_35_days_and_multiple_providers() {
        let anchor = Utc.with_ymd_and_hms(2026, 12, 15, 16, 30, 0).unwrap();
        let first = generate_sample_records(anchor);
        let second = generate_sample_records(anchor);

        assert_eq!(first, second);
        assert!(!first.is_empty());

        let providers: HashSet<&str> = first.iter().map(|r| r.provider.as_ref()).collect();
        for expected in ["claude-code", "codex", "gemini", "antigravity", "opencode"] {
            assert!(
                providers.contains(expected),
                "missing provider {expected} in {providers:?}"
            );
        }

        let dates: HashSet<_> = first.iter().map(|r| r.timestamp.date_naive()).collect();
        assert_eq!(dates.len(), 35);
        assert!(first.iter().all(|r| r.timestamp <= anchor));
        assert!(first.iter().all(|r| r.total_tokens() > 0));
        assert!(first.iter().all(|r| r.cost_usd.is_some_and(|c| c > 0.0)));
    }

    #[test]
    fn sample_records_clamp_timestamps_at_utc_midnight() {
        for sec in [0_u32, 1_u32] {
            let anchor = Utc.with_ymd_and_hms(2026, 12, 15, 0, 0, sec).unwrap();
            let records = generate_sample_records_in(anchor, TimezoneMode::Utc);
            assert!(
                records.iter().all(|r| r.timestamp <= anchor),
                "found future timestamp at 00:00:{sec:02} UTC"
            );
            let today_count = records
                .iter()
                .filter(|r| {
                    timestamp::date_for(r.timestamp, TimezoneMode::Utc) == anchor.date_naive()
                })
                .count();
            assert_eq!(today_count, 8);
        }
    }
}
