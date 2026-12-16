//! Shared read-only SQLite and JSON extraction helpers for database-backed sources.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::error::Result;
use crate::timestamp;

/// Extracted token counts and optional pre-calculated cost from a usage object.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(super) struct ExtractedUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_creation_1h_tokens: u64,
    pub thinking_tokens: u64,
    pub cost_usd: Option<f64>,
}

impl ExtractedUsage {
    #[must_use]
    pub fn has_signal(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cache_read_tokens > 0
            || self.cache_creation_tokens > 0
            || self.cache_creation_1h_tokens > 0
            || self.thinking_tokens > 0
            || self.cost_usd.is_some_and(|c| c > 0.0)
    }
}

/// Open an external SQLite database strictly read-only with a 5-second busy timeout.
pub(super) fn open_readonly(path: &Path) -> Result<rusqlite::Connection> {
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let _ = conn.busy_timeout(Duration::from_secs(5));
    Ok(conn)
}

#[must_use]
pub(super) fn table_exists(conn: &rusqlite::Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

pub(super) fn table_columns(conn: &rusqlite::Connection, table: &str) -> Result<HashSet<String>> {
    let escaped = table.replace('"', "\"\"");
    let sql = format!("PRAGMA table_info(\"{escaped}\")");
    let mut stmt = conn.prepare(&sql)?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(std::result::Result::ok)
        .collect();
    Ok(cols)
}

#[must_use]
pub(super) fn pick_col<'a>(
    cols: &HashSet<String>,
    candidates: &[&'a str],
    default_expr: &'a str,
) -> &'a str {
    candidates
        .iter()
        .copied()
        .find(|c| cols.contains(*c))
        .unwrap_or(default_expr)
}

#[must_use]
pub(super) fn value_ref_to_string(val: rusqlite::types::ValueRef<'_>) -> Option<String> {
    match val {
        rusqlite::types::ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .ok()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        rusqlite::types::ValueRef::Integer(i) => Some(i.to_string()),
        rusqlite::types::ValueRef::Real(f) if f.is_finite() => Some(f.to_string()),
        rusqlite::types::ValueRef::Null
        | rusqlite::types::ValueRef::Blob(_)
        | rusqlite::types::ValueRef::Real(_) => None,
    }
}

#[must_use]
pub(super) fn value_ref_to_utf8_text(val: rusqlite::types::ValueRef<'_>) -> Option<String> {
    match val {
        rusqlite::types::ValueRef::Text(bytes) | rusqlite::types::ValueRef::Blob(bytes) => {
            std::str::from_utf8(bytes)
                .ok()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        }
        rusqlite::types::ValueRef::Integer(i) => Some(i.to_string()),
        rusqlite::types::ValueRef::Real(f) if f.is_finite() => Some(f.to_string()),
        rusqlite::types::ValueRef::Null | rusqlite::types::ValueRef::Real(_) => None,
    }
}

#[must_use]
pub(super) fn value_ref_to_u64(val: rusqlite::types::ValueRef<'_>) -> u64 {
    match val {
        rusqlite::types::ValueRef::Integer(i) => u64::try_from(i.max(0)).unwrap_or(0),
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        rusqlite::types::ValueRef::Real(f) if f.is_finite() && f >= 0.0 => f.round() as u64,
        rusqlite::types::ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .ok()
            .map(str::trim)
            .and_then(|s| {
                s.parse::<u64>().ok().or_else(|| {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    s.parse::<f64>()
                        .ok()
                        .filter(|f| f.is_finite() && *f >= 0.0)
                        .map(|f| f.round() as u64)
                })
            })
            .unwrap_or(0),
        _ => 0,
    }
}

#[must_use]
pub(super) fn value_ref_to_f64(val: rusqlite::types::ValueRef<'_>) -> Option<f64> {
    match val {
        rusqlite::types::ValueRef::Real(f) if f.is_finite() && f >= 0.0 => Some(f),
        rusqlite::types::ValueRef::Integer(i) if i >= 0 =>
        {
            #[allow(clippy::cast_precision_loss)]
            Some(i as f64)
        }
        rusqlite::types::ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .ok()
            .map(str::trim)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|f| f.is_finite() && *f >= 0.0),
        _ => None,
    }
}

#[must_use]
pub(super) fn value_ref_to_timestamp(val: rusqlite::types::ValueRef<'_>) -> Option<DateTime<Utc>> {
    match val {
        rusqlite::types::ValueRef::Integer(n) => timestamp::parse_timestamp_numeric(n),
        rusqlite::types::ValueRef::Real(f) => timestamp::parse_timestamp_f64(f),
        rusqlite::types::ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?.trim();
            timestamp::parse_timestamp(s).or_else(|| {
                s.parse::<f64>()
                    .ok()
                    .and_then(timestamp::parse_timestamp_f64)
            })
        }
        rusqlite::types::ValueRef::Null | rusqlite::types::ValueRef::Blob(_) => None,
    }
}

#[must_use]
pub(super) fn json_timestamp(val: &Value) -> Option<DateTime<Utc>> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            timestamp::parse_timestamp(trimmed).or_else(|| {
                trimmed
                    .parse::<f64>()
                    .ok()
                    .and_then(timestamp::parse_timestamp_f64)
            })
        }
        Value::Number(n) => n
            .as_i64()
            .and_then(timestamp::parse_timestamp_numeric)
            .or_else(|| n.as_f64().and_then(timestamp::parse_timestamp_f64)),
        _ => None,
    }
}

#[must_use]
pub(super) fn json_str(obj: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        obj.get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    })
}

#[must_use]
pub(super) fn json_u64(obj: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| {
        let v = obj.get(*key)?;
        v.as_u64()
            .or_else(|| v.as_i64().map(|i| u64::try_from(i.max(0)).unwrap_or(0)))
            .or_else(|| {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                v.as_f64()
                    .filter(|f| f.is_finite() && *f >= 0.0)
                    .map(|f| f.round() as u64)
            })
    })
}

#[must_use]
pub(super) fn json_f64(obj: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| {
        obj.get(*key)?
            .as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0)
    })
}

fn extract_cache_read(usage: &Value) -> (u64, bool) {
    let explicit_cache_read = json_u64(
        usage,
        &[
            "cache_read_input_tokens",
            "cache_read_tokens",
            "cacheReadInputTokens",
            "cacheReadTokens",
            "cache_read",
            "cacheRead",
            "cached_tokens",
            "cachedTokens",
        ],
    );
    let nested_cached = ["input_tokens_details", "prompt_tokens_details"]
        .iter()
        .find_map(|key| {
            usage
                .get(*key)
                .filter(|v| v.is_object())
                .and_then(|d| json_u64(d, &["cached_tokens", "cachedTokens"]))
        });
    match (explicit_cache_read, nested_cached) {
        (Some(v), _) if v > 0 => (v, false),
        (_, Some(v)) if v > 0 => (v, explicit_cache_read.is_none()),
        (Some(0), _) => (0, false),
        _ => (
            usage
                .get("cache")
                .filter(|v| v.is_object())
                .and_then(|c| json_u64(c, &["read"]))
                .unwrap_or(0),
            false,
        ),
    }
}

/// Extract normalized token usage and cost from a JSON envelope or direct usage object.
#[must_use]
pub(super) fn extract_usage_fields(root: &Value) -> ExtractedUsage {
    for container_key in ["usage", "tokenCount", "tokenUsage", "tokens"] {
        if let Some(obj) = root.get(container_key).filter(|v| v.is_object()) {
            let parsed = extract_usage_from_obj(obj, root, true);
            if parsed.has_signal() {
                return parsed;
            }
        }
    }
    extract_usage_from_obj(root, root, false)
}

const INPUT_KEYS_SHORT: &[&str] = &[
    "input_tokens",
    "inputTokens",
    "prompt_tokens",
    "promptTokens",
    "input",
];
const INPUT_KEYS_STRICT: &[&str] = &[
    "input_tokens",
    "inputTokens",
    "prompt_tokens",
    "promptTokens",
];
const OUTPUT_KEYS_SHORT: &[&str] = &[
    "output_tokens",
    "outputTokens",
    "completion_tokens",
    "completionTokens",
    "output",
];
const OUTPUT_KEYS_STRICT: &[&str] = &[
    "output_tokens",
    "outputTokens",
    "completion_tokens",
    "completionTokens",
];
const THINKING_KEYS_SHORT: &[&str] = &[
    "thinking_tokens",
    "thinkingTokens",
    "reasoning_tokens",
    "reasoningTokens",
    "reasoning",
];
const THINKING_KEYS_STRICT: &[&str] = &[
    "thinking_tokens",
    "thinkingTokens",
    "reasoning_tokens",
    "reasoningTokens",
];
const COST_KEYS_SHORT: &[&str] = &[
    "cost_usd",
    "costUsd",
    "costUSD",
    "total_cost_usd",
    "totalCostUsd",
    "total_cost",
    "cost",
];
const COST_KEYS_STRICT: &[&str] = &[
    "cost_usd",
    "costUsd",
    "costUSD",
    "total_cost_usd",
    "totalCostUsd",
    "total_cost",
];

fn extract_usage_from_obj(usage: &Value, root: &Value, allow_short_keys: bool) -> ExtractedUsage {
    let (input_keys, output_keys, thinking_keys, cost_keys) = if allow_short_keys {
        (
            INPUT_KEYS_SHORT,
            OUTPUT_KEYS_SHORT,
            THINKING_KEYS_SHORT,
            COST_KEYS_SHORT,
        )
    } else {
        (
            INPUT_KEYS_STRICT,
            OUTPUT_KEYS_STRICT,
            THINKING_KEYS_STRICT,
            COST_KEYS_STRICT,
        )
    };

    let raw_input = json_u64(usage, input_keys).unwrap_or(0);
    let output = json_u64(usage, output_keys).unwrap_or(0);

    let (cache_read, subtracted_from_input) = extract_cache_read(usage);
    let input = if subtracted_from_input {
        raw_input.saturating_sub(cache_read)
    } else {
        raw_input
    };

    let cache_creation = json_u64(
        usage,
        &[
            "cache_creation_input_tokens",
            "cache_creation_tokens",
            "cacheCreationInputTokens",
            "cacheCreationTokens",
            "cache_write_tokens",
            "cacheWriteTokens",
            "cache_write",
            "cacheWrite",
        ],
    )
    .or_else(|| {
        usage
            .get("cache")
            .filter(|v| v.is_object())
            .and_then(|c| json_u64(c, &["write", "creation"]))
    })
    .unwrap_or(0);

    let cache_creation_1h = json_u64(usage, &["cache_creation_1h_tokens"])
        .or_else(|| {
            usage
                .get("cache_creation")
                .filter(|v| v.is_object())
                .and_then(|c| json_u64(c, &["ephemeral_1h_input_tokens"]))
        })
        .unwrap_or(0);

    let thinking = json_u64(usage, thinking_keys)
        .or_else(|| {
            ["output_tokens_details", "completion_tokens_details"]
                .iter()
                .find_map(|key| {
                    usage
                        .get(*key)
                        .filter(|v| v.is_object())
                        .and_then(|d| json_u64(d, &["reasoning_tokens", "reasoningTokens"]))
                })
        })
        .unwrap_or(0);

    let cost_usd = json_f64(usage, cost_keys).or_else(|| json_f64(root, cost_keys));

    ExtractedUsage {
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_creation_tokens: cache_creation,
        cache_creation_1h_tokens: cache_creation_1h,
        thinking_tokens: thinking,
        cost_usd,
    }
}
