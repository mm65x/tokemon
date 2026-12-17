use std::borrow::Cow;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

/// Information about a discovered usage provider
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub name: String,
    pub display_name: String,
    pub available: bool,
    pub data_dir: String,
    pub file_count: usize,
}

/// JSON report emitted by `tokemon discover --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverReport {
    pub providers: Vec<ProviderInfo>,
    pub total_providers: usize,
    pub detected_count: usize,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

struct Fnv1aHasher(u64);

impl Fnv1aHasher {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;

    fn new() -> Self {
        Self(Self::OFFSET_BASIS)
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }

    fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    fn write_i64(&mut self, v: i64) {
        self.write_bytes(&v.to_le_bytes());
    }

    fn write_str(&mut self, s: &str) {
        self.write_u64(s.len() as u64);
        self.write_bytes(s.as_bytes());
    }

    fn finish(self) -> u64 {
        self.0
    }
}

/// A single usage entry from any provider
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub timestamp: DateTime<Utc>,
    pub provider: Cow<'static, str>,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    /// Ephemeral 5-minute (or unsplit flat) cache creation tokens.
    pub cache_creation_tokens: u64,
    /// Ephemeral 1-hour cache creation tokens, tracked separately from 5-minute
    /// `cache_creation_tokens` so `total_tokens()` never double-counts.
    #[serde(default)]
    pub cache_creation_1h_tokens: u64,
    pub thinking_tokens: u64,
    pub cost_usd: Option<f64>,
    pub message_id: Option<String>,
    pub request_id: Option<String>,
    pub session_id: Option<String>,
}

impl Record {
    /// Total tokens across all non-overlapping token classes:
    /// `input + output + cache_read + cache_creation_tokens + cache_creation_1h_tokens + thinking`.
    #[must_use]
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            + self.output_tokens
            + self.cache_read_tokens
            + self.cache_creation_tokens
            + self.cache_creation_1h_tokens
            + self.thinking_tokens
    }

    #[must_use]
    fn dedup_timestamp_key(&self) -> i64 {
        self.timestamp
            .timestamp_nanos_opt()
            .unwrap_or_else(|| self.timestamp.timestamp_millis())
    }

    /// Generate a deterministic 64-bit FNV-1a dedup hash from available identity fields.
    /// Uses `message_id` + `request_id` when available, and falls back to a
    /// content-based hash including all token counters so streaming/partial
    /// or cache-split records without full IDs remain distinguishable.
    #[must_use]
    pub fn dedup_hash(&self) -> u64 {
        let mut hasher = Fnv1aHasher::new();
        match (&self.message_id, &self.request_id) {
            (Some(msg), Some(req)) => {
                hasher.write_bytes(&[1]);
                hasher.write_str(msg);
                hasher.write_str(req);
            }
            (Some(msg), None) => {
                hasher.write_bytes(&[2]);
                hasher.write_str(msg);
                hasher.write_str(self.model.as_deref().unwrap_or("unknown"));
                hasher.write_u64(self.input_tokens);
                hasher.write_u64(self.output_tokens);
                hasher.write_u64(self.cache_read_tokens);
                hasher.write_u64(self.cache_creation_tokens);
                hasher.write_u64(self.cache_creation_1h_tokens);
                hasher.write_u64(self.thinking_tokens);
            }
            _ => {
                // Content-based dedup for records without message_id
                hasher.write_bytes(&[3]);
                hasher.write_i64(self.dedup_timestamp_key());
                hasher.write_str(&self.provider);
                hasher.write_str(self.model.as_deref().unwrap_or("unknown"));
                hasher.write_u64(self.input_tokens);
                hasher.write_u64(self.output_tokens);
                hasher.write_u64(self.cache_read_tokens);
                hasher.write_u64(self.cache_creation_tokens);
                hasher.write_u64(self.cache_creation_1h_tokens);
                hasher.write_u64(self.thinking_tokens);
            }
        }
        hasher.finish()
    }

    /// Exact identity comparison matching [`Self::dedup_hash`], used to guard
    /// against 64-bit hash collisions during deduplication.
    #[must_use]
    pub fn same_dedup_identity(&self, other: &Self) -> bool {
        match (
            (&self.message_id, &self.request_id),
            (&other.message_id, &other.request_id),
        ) {
            ((Some(m1), Some(r1)), (Some(m2), Some(r2))) => m1 == m2 && r1 == r2,
            ((Some(m1), None), (Some(m2), None)) => {
                m1 == m2
                    && self.model.as_deref().unwrap_or("unknown")
                        == other.model.as_deref().unwrap_or("unknown")
                    && self.input_tokens == other.input_tokens
                    && self.output_tokens == other.output_tokens
                    && self.cache_read_tokens == other.cache_read_tokens
                    && self.cache_creation_tokens == other.cache_creation_tokens
                    && self.cache_creation_1h_tokens == other.cache_creation_1h_tokens
                    && self.thinking_tokens == other.thinking_tokens
            }
            ((None, _), (None, _)) => {
                self.dedup_timestamp_key() == other.dedup_timestamp_key()
                    && self.provider == other.provider
                    && self.model.as_deref().unwrap_or("unknown")
                        == other.model.as_deref().unwrap_or("unknown")
                    && self.input_tokens == other.input_tokens
                    && self.output_tokens == other.output_tokens
                    && self.cache_read_tokens == other.cache_read_tokens
                    && self.cache_creation_tokens == other.cache_creation_tokens
                    && self.cache_creation_1h_tokens == other.cache_creation_1h_tokens
                    && self.thinking_tokens == other.thinking_tokens
            }
            _ => false,
        }
    }

    /// Generate a string dedup key for cache storage.
    /// Only used during cache insertion, not for in-memory dedup.
    #[must_use]
    pub fn dedup_key(&self) -> String {
        match (&self.message_id, &self.request_id) {
            (Some(msg), Some(req)) => format!("{msg}\0{req}"),
            (Some(msg), None) => {
                let model = self.model.as_deref().unwrap_or("unknown");
                format!(
                    "{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
                    msg,
                    model,
                    self.input_tokens,
                    self.output_tokens,
                    self.cache_read_tokens,
                    self.cache_creation_tokens,
                    self.cache_creation_1h_tokens,
                    self.thinking_tokens,
                )
            }
            _ => {
                let model = self.model.as_deref().unwrap_or("unknown");
                format!(
                    "{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
                    self.dedup_timestamp_key(),
                    self.provider,
                    model,
                    self.input_tokens,
                    self.output_tokens,
                    self.cache_read_tokens,
                    self.cache_creation_tokens,
                    self.cache_creation_1h_tokens,
                    self.thinking_tokens,
                )
            }
        }
    }
}

/// Aggregated usage for a single model within a time period
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelUsage {
    /// Normalized model name (provider prefixes and date suffixes stripped).
    /// Used for display via `display_model()` and for aggregation keys.
    pub model: String,
    /// First raw model name seen for this aggregation group.
    /// Retains provider prefixes (e.g. `"vertexai.claude-opus-4-6"`) so
    /// `infer_api_provider()` can still detect the routing layer.
    #[serde(default)]
    pub raw_model: String,
    pub provider: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub thinking_tokens: u64,
    pub cost_usd: f64,
    pub request_count: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub unpriced_requests: u64,
}

impl ModelUsage {
    /// Sum of all token fields.
    #[must_use]
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            + self.output_tokens
            + self.cache_read_tokens
            + self.cache_creation_tokens
            + self.thinking_tokens
    }

    /// The raw model name to use for API provider inference.
    /// Falls back to the normalized `model` if `raw_model` is empty.
    #[must_use]
    pub fn effective_raw_model(&self) -> &str {
        if self.raw_model.is_empty() {
            &self.model
        } else {
            &self.raw_model
        }
    }

    /// Add all numeric fields from `other` into `self`.
    /// Used to aggregate multiple `ModelUsage` entries into one.
    pub fn accumulate(&mut self, other: &Self) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_creation_tokens += other.cache_creation_tokens;
        self.thinking_tokens += other.thinking_tokens;
        self.cost_usd += other.cost_usd;
        self.request_count += other.request_count;
        self.unpriced_requests += other.unpriced_requests;
    }
}

/// Summary for a time period (day, week, or month)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeriodSummary {
    pub date: NaiveDate,
    pub label: String,
    pub models: Vec<ModelUsage>,
    pub total_input: u64,
    pub total_output: u64,
    pub total_thinking: u64,
    pub total_cost: f64,
    pub total_requests: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub unpriced_requests: u64,
    /// Optional preserved cache-creation total when `models` is truncated for display (e.g. `--top`).
    #[serde(skip)]
    pub total_cache_creation_override: Option<u64>,
    /// Optional preserved cache-read total when `models` is truncated for display (e.g. `--top`).
    #[serde(skip)]
    pub total_cache_read_override: Option<u64>,
}

impl PeriodSummary {
    #[must_use]
    pub fn total_cache_creation(&self) -> u64 {
        self.total_cache_creation_override
            .unwrap_or_else(|| self.models.iter().map(|m| m.cache_creation_tokens).sum())
    }

    #[must_use]
    pub fn total_cache_read(&self) -> u64 {
        self.total_cache_read_override
            .unwrap_or_else(|| self.models.iter().map(|m| m.cache_read_tokens).sum())
    }

    #[must_use]
    pub fn total_cache(&self) -> u64 {
        self.total_cache_creation() + self.total_cache_read()
    }

    /// Snapshot current cache totals before truncating `self.models` for display.
    pub fn preserve_cache_totals(&mut self) {
        self.total_cache_creation_override = Some(self.total_cache_creation());
        self.total_cache_read_override = Some(self.total_cache_read());
    }
}

/// Full report structure (serializable to JSON)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub period: String,
    pub generated_at: DateTime<Utc>,
    pub providers_found: Vec<String>,
    pub summaries: Vec<PeriodSummary>,
    pub total_cost: f64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub unpriced_requests: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unpriced_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priced_coverage_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation_note: Option<String>,
}

/// Stable machine-readable status document for lightweight clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusReport {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub generated_at: DateTime<Utc>,
    pub state: String,
    pub scope: StatusScope,
    pub providers: Vec<String>,
    pub summaries: Vec<PeriodSummary>,
    pub total_cost: f64,
    pub total_tokens: u64,
    pub total_requests: u64,
    pub capabilities: StatusCapabilities,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub unpriced_requests: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unpriced_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priced_coverage_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_warmth: Option<crate::pacemaker::CacheWarmth>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusScope {
    pub frequency: String,
    pub since: Option<NaiveDate>,
    pub until: Option<NaiveDate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusCapabilities {
    /// Whether cost values were calculated using an available pricing table.
    pub cost: bool,
    pub date_filters: bool,
    pub provider_filters: bool,
    pub periodic_summaries: bool,
    pub session_view: bool,
}

/// Summary for a single coding session
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub date: NaiveDate,
    pub client: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub raw_client: String,
    pub dominant_model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub raw_dominant_model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub thinking_tokens: u64,
    pub total_tokens: u64,
    pub cost: f64,
    #[serde(default)]
    pub request_count: u64,
    #[serde(default)]
    pub unpriced_requests: u64,
}

impl SessionSummary {
    /// Raw dominant model name for API provider inference (falls back to `dominant_model`).
    #[must_use]
    pub fn effective_raw_dominant_model(&self) -> &str {
        if self.raw_dominant_model.is_empty() {
            &self.dominant_model
        } else {
            &self.raw_dominant_model
        }
    }
}

/// Report structure for session output
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionReport {
    pub generated_at: DateTime<Utc>,
    pub sessions: Vec<SessionSummary>,
    pub total_cost: f64,
    pub total_tokens: u64,
}

// ── Group-by mode ─────────────────────────────────────────────────────────

/// How to group rows in the detail table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    /// One row per model (aggregated across all clients).
    Model,
    /// One row per model+client combination.
    ModelClient,
    /// One row per client (aggregated across all models).
    Client,
}

impl GroupBy {
    /// Cycle to the next group-by mode.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Model => Self::ModelClient,
            Self::ModelClient => Self::Client,
            Self::Client => Self::Model,
        }
    }

    /// Short label for display.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::ModelClient => "model+client",
            Self::Client => "client",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn test_record_total_tokens() {
        let record = Record {
            timestamp: Utc::now(),
            provider: "test".into(),
            model: None,
            input_tokens: 10,
            output_tokens: 20,
            cache_read_tokens: 5,
            cache_creation_tokens: 15,
            cache_creation_1h_tokens: 25,
            thinking_tokens: 50,
            cost_usd: None,
            message_id: None,
            request_id: None,
            session_id: None,
        };
        assert_eq!(record.total_tokens(), 125);
    }

    #[test]
    fn fnv1a_hasher_matches_reference_vectors() {
        let h_empty = Fnv1aHasher::new();
        assert_eq!(h_empty.finish(), 0xcbf2_9ce4_8422_2325);

        let mut h_foobar = Fnv1aHasher::new();
        h_foobar.write_bytes(b"foobar");
        assert_eq!(h_foobar.finish(), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn test_record_dedup_hash() {
        let mut r1 = Record {
            timestamp: Utc.timestamp_opt(1000, 0).unwrap(),
            provider: "test".into(),
            model: Some("m1".into()),
            input_tokens: 10,
            output_tokens: 20,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: None,
            message_id: Some("msg1".into()),
            request_id: Some("req1".into()),
            session_id: None,
        };

        let mut r2 = r1.clone();
        assert_eq!(r1.dedup_hash(), r2.dedup_hash());
        // Deterministic value: streaming chunks with same msg+req hash identically
        r2.output_tokens = 200;
        assert_eq!(r1.dedup_hash(), r2.dedup_hash());
        r2.output_tokens = 20;

        // Different request ID should change hash when both are present
        r2.request_id = Some("req2".into());
        assert_ne!(r1.dedup_hash(), r2.dedup_hash());

        // Message ID only: cache/thinking token differences change fallback hash & key
        r1.request_id = None;
        r2.request_id = None;
        assert_eq!(r1.dedup_hash(), r2.dedup_hash());
        assert_eq!(r1.dedup_key(), r2.dedup_key());

        r2.cache_read_tokens = 5;
        assert_ne!(r1.dedup_hash(), r2.dedup_hash());
        assert_ne!(r1.dedup_key(), r2.dedup_key());
        r2.cache_read_tokens = 0;

        r2.cache_creation_1h_tokens = 7;
        assert_ne!(r1.dedup_hash(), r2.dedup_hash());
        assert_ne!(r1.dedup_key(), r2.dedup_key());
        r2.cache_creation_1h_tokens = 0;

        r2.thinking_tokens = 9;
        assert_ne!(r1.dedup_hash(), r2.dedup_hash());
        assert_ne!(r1.dedup_key(), r2.dedup_key());
        r2.thinking_tokens = 0;

        // No IDs
        r1.message_id = None;
        r2.message_id = None;
        assert_eq!(r1.dedup_hash(), r2.dedup_hash());

        // Changing content without IDs changes hash & key
        r2.input_tokens = 11;
        assert_ne!(r1.dedup_hash(), r2.dedup_hash());
        r2.input_tokens = 10;

        r2.cache_creation_tokens = 4;
        assert_ne!(r1.dedup_hash(), r2.dedup_hash());
        assert_ne!(r1.dedup_key(), r2.dedup_key());
        assert!(!r1.same_dedup_identity(&r2));
        r2.cache_creation_tokens = 0;

        // Sub-millisecond timestamps must stay consistent across dedup_hash, dedup_key, and identity
        r1.timestamp = Utc.timestamp_opt(1000, 123_456_789).unwrap();
        r2.timestamp = Utc.timestamp_opt(1000, 123_456_790).unwrap();
        assert_ne!(r1.dedup_hash(), r2.dedup_hash());
        assert_ne!(r1.dedup_key(), r2.dedup_key());
        assert!(!r1.same_dedup_identity(&r2));

        r2.timestamp = r1.timestamp;
        assert_eq!(r1.dedup_hash(), r2.dedup_hash());
        assert_eq!(r1.dedup_key(), r2.dedup_key());
        assert!(r1.same_dedup_identity(&r2));
    }

    #[test]
    fn test_model_usage_accumulate() {
        let mut u1 = ModelUsage {
            model: "m1".into(),
            raw_model: "vertexai.m1".into(),
            provider: "vertexai".into(),
            input_tokens: 10,
            output_tokens: 20,
            cache_read_tokens: 5,
            cache_creation_tokens: 2,
            thinking_tokens: 1,
            cost_usd: 1.0,
            request_count: 1,
            unpriced_requests: 1,
        };

        let u2 = ModelUsage {
            model: "m1".into(),
            raw_model: "".into(),
            provider: "vertexai".into(),
            input_tokens: 100,
            output_tokens: 200,
            cache_read_tokens: 50,
            cache_creation_tokens: 20,
            thinking_tokens: 10,
            cost_usd: 10.0,
            request_count: 5,
            unpriced_requests: 2,
        };

        u1.accumulate(&u2);

        assert_eq!(u1.input_tokens, 110);
        assert_eq!(u1.output_tokens, 220);
        assert_eq!(u1.cache_read_tokens, 55);
        assert_eq!(u1.cache_creation_tokens, 22);
        assert_eq!(u1.thinking_tokens, 11);
        assert_eq!(u1.total_tokens(), 418);
        assert_eq!(u1.cost_usd, 11.0);
        assert_eq!(u1.request_count, 6);
        assert_eq!(u1.unpriced_requests, 3);
    }

    #[test]
    fn test_model_usage_effective_raw_model() {
        let u1 = ModelUsage {
            model: "m1".into(),
            raw_model: "vertexai.m1".into(),
            ..Default::default()
        };
        assert_eq!(u1.effective_raw_model(), "vertexai.m1");

        let u2 = ModelUsage {
            model: "m1".into(),
            raw_model: "".into(),
            ..Default::default()
        };
        assert_eq!(u2.effective_raw_model(), "m1");
    }

    #[test]
    fn test_group_by_enum() {
        assert_eq!(GroupBy::Model.next(), GroupBy::ModelClient);
        assert_eq!(GroupBy::ModelClient.next(), GroupBy::Client);
        assert_eq!(GroupBy::Client.next(), GroupBy::Model);

        assert_eq!(GroupBy::Model.label(), "model");
        assert_eq!(GroupBy::ModelClient.label(), "model+client");
        assert_eq!(GroupBy::Client.label(), "client");
    }

    #[test]
    fn status_report_serializes_versioned_empty_state() {
        let generated_at = Utc::now();
        let status = StatusReport {
            schema_version: 1,
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            generated_at,
            state: "empty".to_string(),
            scope: StatusScope {
                frequency: "daily".to_string(),
                since: None,
                until: None,
            },
            providers: Vec::new(),
            summaries: Vec::new(),
            total_cost: 0.0,
            total_tokens: 0,
            total_requests: 0,
            capabilities: StatusCapabilities {
                cost: true,
                date_filters: true,
                provider_filters: true,
                periodic_summaries: true,
                session_view: true,
            },
            unpriced_requests: 0,
            unpriced_models: Vec::new(),
            priced_coverage_pct: None,
            cache_warmth: None,
        };

        let value = serde_json::to_value(&status).expect("status should serialize");
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(value["state"], "empty");
        assert_eq!(value["scope"]["frequency"], "daily");
        assert_eq!(value["providers"], serde_json::json!([]));
        assert_eq!(value["total_tokens"], 0);
        assert_eq!(value["total_requests"], 0);
        assert!(value.get("unpriced_requests").is_none());
        assert!(value.get("unpriced_models").is_none());
        assert!(value.get("priced_coverage_pct").is_none());
        assert!(value["capabilities"]["periodic_summaries"]
            .as_bool()
            .unwrap_or(false));
    }
}
