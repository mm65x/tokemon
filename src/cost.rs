use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{Result, TokemonError};
use crate::paths;
use crate::types::Record;

const PRICING_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const CACHE_TTL_SECS: u64 = 3600; // 1 hour
const COMPACT_PRICING_FILENAME: &str = "pricing_compact.json";
const COMPACT_FORMAT_VERSION: u32 = 1;
const PRICING_OVERRIDE_FILENAME: &str = "pricing_override.json";

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ModelPricing {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cost_per_token: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_cost_per_token: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "cache_read_input_token_cost"
    )]
    pub cache_read_cost: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "cache_creation_input_token_cost"
    )]
    pub cache_creation_cost: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct CompactPricingCache {
    version: u32,
    source_mtime_secs: u64,
    source_mtime_nanos: u32,
    source_len: u64,
    models: HashMap<String, ModelPricing>,
}

struct PrefixEntry {
    key: String,
    normalized_key: String,
    key_route: Option<&'static str>,
    pricing: ModelPricing,
}

pub struct PricingEngine {
    models: HashMap<String, ModelPricing>,
    prefix_index: OnceLock<Vec<PrefixEntry>>,
}

impl PricingEngine {
    pub fn load(offline: bool) -> Result<Self> {
        let mut engine = Self::load_base(offline)?;
        let override_path = Self::override_path();
        if let Err(e) = engine.apply_overrides_from_path(&override_path) {
            eprintln!("[tokemon] Warning: {e}; using base prices");
        }
        Ok(engine)
    }

    /// Whether this engine has at least one pricing record available.
    #[must_use]
    pub fn has_prices(&self) -> bool {
        !self.models.is_empty()
    }

    fn load_base(offline: bool) -> Result<Self> {
        let cache_path = Self::cache_path();
        let compact_path = Self::compact_cache_path();

        // Check if cache is fresh
        if Self::is_cache_fresh(&cache_path) {
            return Self::load_cached_or_parse(&cache_path, &compact_path);
        }

        if offline {
            if cache_path.exists() {
                if let Ok(engine) = Self::load_cached_or_parse(&cache_path, &compact_path) {
                    return Ok(engine);
                }
                eprintln!("[tokemon] Warning: cached pricing data corrupt; no base prices loaded");
            }
            eprintln!(
                "[tokemon] Warning: no cached pricing data and --offline specified; \
                 no base prices loaded"
            );
            return Ok(Self::empty());
        }

        // Fetch from remote
        match Self::fetch_remote() {
            Ok(data) => {
                match Self::parse_pricing(&data) {
                    Ok(engine) => {
                        // Save to cache only if valid
                        if let Some(parent) = cache_path.parent() {
                            let _ = fs::create_dir_all(parent);
                        }
                        if fs::write(&cache_path, &data).is_ok() {
                            Self::write_compact_cache(&cache_path, &compact_path, &engine.models);
                        }
                        Ok(engine)
                    }
                    Err(e) => {
                        // Fall back to stale cache if available
                        if cache_path.exists() {
                            if let Ok(engine) =
                                Self::load_cached_or_parse(&cache_path, &compact_path)
                            {
                                eprintln!(
                                    "[tokemon] Warning: failed to parse remote pricing: {e}; using cached prices"
                                );
                                return Ok(engine);
                            }
                        }
                        eprintln!(
                            "[tokemon] Warning: failed to parse remote pricing: {e}; \
                             no base prices loaded"
                        );
                        Ok(Self::empty())
                    }
                }
            }
            Err(e) => {
                // Fall back to stale cache if available
                if cache_path.exists() {
                    if let Ok(engine) = Self::load_cached_or_parse(&cache_path, &compact_path) {
                        eprintln!(
                            "[tokemon] Warning: failed to fetch pricing: {e}; using cached prices"
                        );
                        return Ok(engine);
                    }
                }
                eprintln!("[tokemon] Warning: failed to fetch pricing: {e}; no base prices loaded");
                Ok(Self::empty())
            }
        }
    }

    fn empty() -> Self {
        Self {
            models: HashMap::new(),
            prefix_index: OnceLock::new(),
        }
    }

    /// Apply costs to all entries in-place, caching pricing lookups per model.
    pub fn apply_costs(&self, entries: &mut [Record]) {
        use std::collections::HashMap;
        let mut pricing_cache: HashMap<&str, Option<&ModelPricing>> = HashMap::new();

        for entry in entries.iter_mut() {
            // Skip records that already have a positive cost — these were
            // priced correctly on a previous run and re-pricing would cause
            // cost fluctuations when records are loaded from cache.
            //
            // Records with `Some(0.0)` are treated as *unpriced*: some
            // source parsers store `cost: 0` when they don't know the
            // price for a model, so we give the pricing engine a chance
            // to fill in the real cost.
            if entry.cost_usd.is_some_and(|c| c > 0.0) {
                continue;
            }

            let model = match &entry.model {
                Some(m) if !m.is_empty() => m.as_str(),
                _ => {
                    entry.cost_usd = Some(0.0);
                    continue;
                }
            };

            let pricing = pricing_cache
                .entry(model)
                .or_insert_with(|| self.find_pricing(model));

            let cost = match pricing {
                Some(p) => {
                    let mut c = 0.0;
                    c += entry.input_tokens as f64 * p.input_cost_per_token.unwrap_or(0.0);
                    c += entry.output_tokens as f64 * p.output_cost_per_token.unwrap_or(0.0);
                    c += entry.cache_read_tokens as f64 * p.cache_read_cost.unwrap_or(0.0);
                    c += entry.cache_creation_tokens as f64 * p.cache_creation_cost.unwrap_or(0.0);
                    c += entry.thinking_tokens as f64 * p.output_cost_per_token.unwrap_or(0.0);
                    c
                }
                None => 0.0,
            };
            entry.cost_usd = Some(cost);
        }
    }

    /// Resolve model pricing, preferring an explicit Vertex route.
    fn find_pricing(&self, model: &str) -> Option<&ModelPricing> {
        let (route, plain_model) = split_pricing_route(model);
        let normalized = normalize_model_name(plain_model);
        let mut candidates = Vec::with_capacity(10);

        if let Some(provider) = route {
            push_model_candidates(&mut candidates, Some(provider), plain_model, &normalized);
        }
        push_model_candidates(&mut candidates, None, plain_model, &normalized);

        for provider in ordered_provider_prefixes(route, &normalized) {
            push_model_candidates(&mut candidates, Some(provider), plain_model, &normalized);
        }

        for candidate in candidates {
            if let Some(pricing) = self.models.get(&candidate) {
                return Some(pricing);
            }
        }

        // Fall back to a deterministic longest-prefix match using cached normalized
        // keys. Provider rank breaks ties so an explicit route cannot select
        // another provider's otherwise-equivalent entry.
        let index = self.prefix_index.get_or_init(|| {
            self.models
                .iter()
                .map(|(key, pricing)| {
                    let (key_route, plain_key) = split_pricing_route(key);
                    PrefixEntry {
                        key: key.clone(),
                        normalized_key: normalize_model_name(plain_key),
                        key_route,
                        pricing: pricing.clone(),
                    }
                })
                .collect()
        });

        let mut matches: Vec<(&str, &ModelPricing, usize, usize)> = index
            .iter()
            .filter_map(|entry| {
                model_prefix_matches(&normalized, &entry.normalized_key).then_some((
                    entry.key.as_str(),
                    &entry.pricing,
                    entry.normalized_key.len(),
                    provider_rank(route, &normalized, entry.key_route),
                ))
            })
            .collect();
        matches.sort_unstable_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| a.3.cmp(&b.3))
                .then_with(|| a.0.cmp(b.0))
        });
        matches.first().map(|(_, pricing, _, _)| *pricing)
    }

    fn cache_path() -> PathBuf {
        paths::cache_dir().join("pricing.json")
    }

    fn compact_cache_path() -> PathBuf {
        paths::cache_dir().join(COMPACT_PRICING_FILENAME)
    }

    fn override_path() -> PathBuf {
        paths::config_dir().join(PRICING_OVERRIDE_FILENAME)
    }

    /// Return the modification timestamps of the pricing cache and override files
    /// so long-lived processes can reload pricing only when files change on disk.
    #[must_use]
    pub fn files_mtime_signature() -> (Option<SystemTime>, Option<SystemTime>) {
        let modified = |path: PathBuf| fs::metadata(path).and_then(|m| m.modified()).ok();
        (
            modified(Self::cache_path()),
            modified(Self::override_path()),
        )
    }

    fn apply_overrides_from_path(&mut self, path: &Path) -> Result<()> {
        let data = match fs::read_to_string(path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(TokemonError::Pricing(format!(
                    "failed to read pricing overrides from {}: {e}",
                    path.display()
                )));
            }
        };

        let overrides: HashMap<String, ModelPricing> =
            serde_json::from_str(&data).map_err(|e| {
                TokemonError::Pricing(format!(
                    "failed to parse pricing overrides from {}: {e}",
                    path.display()
                ))
            })?;
        self.merge_overrides(overrides);
        Ok(())
    }

    fn merge_overrides(&mut self, overrides: HashMap<String, ModelPricing>) {
        for (model, override_pricing) in overrides {
            if let Some(base_pricing) = self.models.get_mut(&model) {
                base_pricing.merge(&override_pricing);
            } else {
                self.models.insert(model, override_pricing);
            }
        }
        self.prefix_index.take();
    }

    fn is_cache_fresh(path: &Path) -> bool {
        fs::metadata(path)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age.as_secs() <= CACHE_TTL_SECS)
    }

    fn file_stamp(path: &Path) -> Option<(u64, u32, u64)> {
        let meta = fs::metadata(path).ok()?;
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some((modified.as_secs(), modified.subsec_nanos(), meta.len()))
    }

    fn load_cached_or_parse(cache_path: &Path, compact_path: &Path) -> Result<Self> {
        if let Some((secs, nanos, len)) = Self::file_stamp(cache_path) {
            if let Ok(compact_data) = fs::read_to_string(compact_path) {
                if let Ok(compact) = serde_json::from_str::<CompactPricingCache>(&compact_data) {
                    if compact.version == COMPACT_FORMAT_VERSION
                        && compact.source_mtime_secs == secs
                        && compact.source_mtime_nanos == nanos
                        && compact.source_len == len
                    {
                        return Ok(Self {
                            models: compact.models,
                            prefix_index: OnceLock::new(),
                        });
                    }
                }
            }
        }

        let raw = fs::read_to_string(cache_path)?;
        let engine = Self::parse_pricing(&raw)?;
        Self::write_compact_cache(cache_path, compact_path, &engine.models);
        Ok(engine)
    }

    fn write_compact_cache(
        cache_path: &Path,
        compact_path: &Path,
        models: &HashMap<String, ModelPricing>,
    ) {
        let Some((source_mtime_secs, source_mtime_nanos, source_len)) =
            Self::file_stamp(cache_path)
        else {
            return;
        };
        let compact = CompactPricingCache {
            version: COMPACT_FORMAT_VERSION,
            source_mtime_secs,
            source_mtime_nanos,
            source_len,
            models: models.clone(),
        };
        if let Ok(encoded) = serde_json::to_string(&compact) {
            let _ = fs::write(compact_path, encoded);
        }
    }

    fn fetch_remote() -> Result<String> {
        let agent = ureq::AgentBuilder::new()
            .timeout(std::time::Duration::from_secs(35))
            .timeout_connect(std::time::Duration::from_secs(5))
            .timeout_read(std::time::Duration::from_secs(30))
            .build();
        let resp = agent
            .get(PRICING_URL)
            .call()
            .map_err(|e| TokemonError::Pricing(e.to_string()))?;
        let text = resp
            .into_string()
            .map_err(|e| TokemonError::Pricing(e.to_string()))?;
        Ok(text)
    }

    fn parse_pricing(data: &str) -> Result<Self> {
        let models: HashMap<String, ModelPricing> = serde_json::from_str(data)
            .map_err(|e| TokemonError::Pricing(format!("failed to parse pricing JSON: {e}")))?;
        Ok(Self {
            models,
            prefix_index: OnceLock::new(),
        })
    }
}

impl ModelPricing {
    fn merge(&mut self, overrides: &Self) {
        if overrides.input_cost_per_token.is_some() {
            self.input_cost_per_token = overrides.input_cost_per_token;
        }
        if overrides.output_cost_per_token.is_some() {
            self.output_cost_per_token = overrides.output_cost_per_token;
        }
        if overrides.cache_read_cost.is_some() {
            self.cache_read_cost = overrides.cache_read_cost;
        }
        if overrides.cache_creation_cost.is_some() {
            self.cache_creation_cost = overrides.cache_creation_cost;
        }
    }
}

fn normalize_model_name(model: &str) -> String {
    let s = strip_deployment_suffix(model).to_lowercase();
    let stripped = crate::display::strip_date_suffix(&s);
    stripped.replace('.', "-")
}

const PRICING_PROVIDERS: [&str; 4] = ["anthropic", "openai", "google", "vertex_ai"];

fn split_pricing_route(model: &str) -> (Option<&'static str>, &str) {
    let route =
        (model.starts_with("vertexai.") || model.starts_with("vertex_ai/")).then_some("vertex_ai");
    (route, crate::display::strip_routing_prefix(model))
}

fn strip_deployment_suffix(model: &str) -> &str {
    model.split('@').next().unwrap_or(model)
}

fn push_model_candidates(
    candidates: &mut Vec<String>,
    provider: Option<&str>,
    model: &str,
    normalized: &str,
) {
    for variant in [model, normalized] {
        let candidate = provider.map_or_else(
            || variant.to_string(),
            |provider| format!("{provider}/{variant}"),
        );
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
}

fn ordered_provider_prefixes(route: Option<&str>, normalized_model: &str) -> Vec<&'static str> {
    let inferred = infer_pricing_provider(normalized_model);
    let mut providers = Vec::with_capacity(PRICING_PROVIDERS.len());

    if let Some(provider) = inferred {
        providers.push(provider);
    }
    for provider in PRICING_PROVIDERS {
        if Some(provider) != route && !providers.contains(&provider) {
            providers.push(provider);
        }
    }

    providers
}

fn infer_pricing_provider(model: &str) -> Option<&'static str> {
    if model.starts_with("claude-") {
        Some("anthropic")
    } else if model.starts_with("gpt-")
        || model.starts_with("o1-")
        || model.starts_with("o3-")
        || model.starts_with("o4-")
    {
        Some("openai")
    } else if model.starts_with("gemini-") || model.starts_with("gemma-") {
        Some("google")
    } else {
        None
    }
}

fn model_prefix_matches(model: &str, prefix: &str) -> bool {
    model.starts_with(prefix)
        && (model.len() == prefix.len()
            || matches!(model.as_bytes().get(prefix.len()), Some(b'-' | b'_' | b'.')))
}

fn provider_rank(route: Option<&str>, model: &str, candidate_route: Option<&str>) -> usize {
    if let Some(expected) = route {
        return match candidate_route {
            Some(actual) if expected == actual => 0,
            None => 1,
            Some(_) => 2,
        };
    }

    match candidate_route {
        Some(actual) if Some(actual) == infer_pricing_provider(model) => 0,
        None => 1,
        Some(_) => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const DUMMY_JSON: &str = r#"{
        "model-a": {
            "input_cost_per_token": 0.001,
            "output_cost_per_token": 0.002
        },
        "anthropic/claude-3-5-sonnet-20241022": {
            "input_cost_per_token": 0.003,
            "output_cost_per_token": 0.015,
            "cache_read_input_token_cost": 0.0003,
            "cache_creation_input_token_cost": 0.00375
        },
        "gpt-4o-mini": {
            "input_cost_per_token": 0.00015,
            "output_cost_per_token": 0.0006
        }
    }"#;

    fn temporary_override_path(test_name: &str) -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tokemon-pricing-override-{test_name}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.join(PRICING_OVERRIDE_FILENAME)
    }

    fn remove_temporary_override(path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }

    const ROUTED_PRICING_JSON: &str = r#"{
        "claude-opus-5": {
            "input_cost_per_token": 0.000005,
            "output_cost_per_token": 0.000025
        },
        "vertex_ai/claude-opus-5": {
            "input_cost_per_token": 0.000007,
            "output_cost_per_token": 0.000035
        }
    }"#;

    #[test]
    fn test_parse_pricing_valid_json() {
        let engine = PricingEngine::parse_pricing(DUMMY_JSON).expect("Failed to parse dummy JSON");
        assert!(!engine.models.is_empty());
        assert_eq!(engine.models.len(), 3);

        let model_a = engine.models.get("model-a").expect("model-a missing");
        assert_eq!(model_a.input_cost_per_token, Some(0.001));
        assert_eq!(model_a.output_cost_per_token, Some(0.002));
        assert_eq!(model_a.cache_read_cost, None);

        let claude = engine
            .models
            .get("anthropic/claude-3-5-sonnet-20241022")
            .expect("claude missing");
        assert_eq!(claude.cache_read_cost, Some(0.0003));
        assert_eq!(claude.cache_creation_cost, Some(0.00375));
    }

    #[test]
    fn pricing_availability_reflects_loaded_models() {
        let populated = PricingEngine::parse_pricing(DUMMY_JSON).expect("valid pricing");
        assert!(populated.has_prices());

        let empty = PricingEngine {
            models: HashMap::new(),
            prefix_index: OnceLock::new(),
        };
        assert!(!empty.has_prices());
    }

    #[test]
    fn test_parse_pricing_invalid_json() {
        let bad_json = r#"{ "model": { "input_cost_per_token": "not-a-number" } }"#;
        let result = PricingEngine::parse_pricing(bad_json);
        assert!(result.is_err());
    }

    #[test]
    fn test_find_pricing_exact_and_normalized() {
        let engine = PricingEngine::parse_pricing(DUMMY_JSON).unwrap();

        // 1. Exact match
        let p1 = engine.find_pricing("model-a").expect("should find model-a");
        assert_eq!(p1.input_cost_per_token, Some(0.001));

        // 2. Normalized match (strip date suffix)
        // 'gpt-4o-mini-2024-07-18' -> normalizes to 'gpt-4o-mini'
        let p2 = engine
            .find_pricing("gpt-4o-mini-2024-07-18")
            .expect("should normalize to gpt-4o-mini");
        assert_eq!(p2.input_cost_per_token, Some(0.00015));

        // 3. Normalized match replacing dots with dashes
        // 'gpt-4o.mini' -> normalizes to 'gpt-4o-mini'
        let p3 = engine
            .find_pricing("gpt-4o.mini")
            .expect("should normalize dots to dashes");
        assert_eq!(p3.input_cost_per_token, Some(0.00015));
    }

    #[test]
    fn test_find_pricing_prefixes() {
        let engine = PricingEngine::parse_pricing(DUMMY_JSON).unwrap();

        // Exact match with provider in pricing key
        let p1 = engine
            .find_pricing("anthropic/claude-3-5-sonnet-20241022")
            .expect("should find exact");
        assert_eq!(p1.input_cost_per_token, Some(0.003));

        // It should match common provider prefixes added dynamically during find_pricing
        // "claude-3-5-sonnet-20241022" shouldn't match exact because key has "anthropic/"
        // but `find_pricing` will check variants like `anthropic/{model}`.
        let p2 = engine
            .find_pricing("claude-3-5-sonnet-20241022")
            .expect("should find with added provider prefix");
        assert_eq!(p2.input_cost_per_token, Some(0.003));

        // Also test the vertexai. stripping
        let p3 = engine
            .find_pricing("vertexai.claude-3-5-sonnet-20241022")
            .expect("should strip vertexai. prefix");
        assert_eq!(p3.input_cost_per_token, Some(0.003));
    }

    #[test]
    fn test_claude_wrapper_variants_resolve_equivalently() {
        let engine = PricingEngine::parse_pricing(DUMMY_JSON).unwrap();
        let expected = engine
            .find_pricing("claude-3-5-sonnet-20241022")
            .expect("plain model should resolve");

        for model in [
            "anthropic/claude-3-5-sonnet-20241022",
            "vertexai.claude-3-5-sonnet-20241022",
            "bedrock/anthropic.claude-3-5-sonnet-20241022",
            "azure/anthropic.claude-3-5-sonnet-20241022",
            "openai/claude-3-5-sonnet-20241022",
        ] {
            let resolved = engine
                .find_pricing(model)
                .unwrap_or_else(|| panic!("{model} should resolve"));
            assert!(
                std::ptr::eq(resolved, expected),
                "{model} should resolve to the same pricing entry"
            );
        }
    }

    #[test]
    fn test_find_pricing_longest_prefix() {
        let engine = PricingEngine::parse_pricing(
            r#"{
            "gpt-4": { "input_cost_per_token": 0.03 },
            "gpt-4-32k": { "input_cost_per_token": 0.06 }
        }"#,
        )
        .unwrap();

        // "gpt-4-0613" should match "gpt-4" via prefix match because "gpt-4" is a prefix
        let p1 = engine
            .find_pricing("gpt-4-0613")
            .expect("should prefix match gpt-4");
        assert_eq!(p1.input_cost_per_token, Some(0.03));

        // "gpt-4-32k-0613" should match "gpt-4-32k" (longest match wins)
        let p2 = engine
            .find_pricing("gpt-4-32k-0613")
            .expect("should prefix match gpt-4-32k");
        assert_eq!(p2.input_cost_per_token, Some(0.06));
    }

    #[test]
    fn test_vertex_route_prefers_provider_specific_pricing() {
        let engine = PricingEngine::parse_pricing(ROUTED_PRICING_JSON).unwrap();

        let direct = engine
            .find_pricing("claude-opus-5")
            .expect("generic model should resolve");
        assert_eq!(direct.input_cost_per_token, Some(0.000005));

        let routed = engine
            .find_pricing("vertexai.claude-opus-5")
            .expect("routed model should resolve");
        assert_eq!(routed.input_cost_per_token, Some(0.000007));
    }

    #[test]
    fn test_vertex_routed_record_gets_provider_specific_cost() {
        use chrono::Utc;
        use std::borrow::Cow;

        let engine = PricingEngine::parse_pricing(ROUTED_PRICING_JSON).unwrap();
        let mut records = [Record {
            timestamp: Utc::now(),
            provider: Cow::Borrowed("test"),
            model: Some("vertexai.claude-opus-5".to_string()),
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(0.0),
            message_id: None,
            request_id: None,
            session_id: None,
        }];

        engine.apply_costs(&mut records);

        assert_eq!(records[0].cost_usd, Some(42.0));
    }

    #[test]
    fn test_vertex_route_normalizes_deployment_alias() {
        let engine = PricingEngine::parse_pricing(ROUTED_PRICING_JSON).unwrap();

        let routed = engine
            .find_pricing("vertexai.claude-opus-5@default")
            .expect("deployment alias should resolve");
        assert_eq!(routed.output_cost_per_token, Some(0.000035));
    }

    #[test]
    fn test_vertex_route_deterministically_prefers_provider_fallback() {
        let engine = PricingEngine::parse_pricing(
            r#"{
                "anthropic/claude-opus-5-20260724": {
                    "input_cost_per_token": 0.000005
                },
                "vertex_ai/claude-opus-5@20260724": {
                    "input_cost_per_token": 0.000007
                }
            }"#,
        )
        .unwrap();

        for _ in 0..10 {
            let routed = engine
                .find_pricing("vertexai.claude-opus-5@default")
                .expect("provider fallback should resolve");
            assert_eq!(routed.input_cost_per_token, Some(0.000007));
        }
    }

    #[test]
    fn test_missing_pricing_override_is_no_op() {
        let path = temporary_override_path("missing");
        let mut engine = PricingEngine::parse_pricing(DUMMY_JSON).unwrap();

        engine.apply_overrides_from_path(&path).unwrap();

        assert_eq!(engine.models.len(), 3);
        assert_eq!(engine.models["model-a"].input_cost_per_token, Some(0.001));
        remove_temporary_override(&path);
    }

    #[test]
    fn test_pricing_override_merges_existing_model_fields() {
        let path = temporary_override_path("existing");
        fs::write(
            &path,
            r#"{
                "model-a": {
                    "input_cost_per_token": 0.009,
                    "cache_read_cost": 0.0009
                }
            }"#,
        )
        .unwrap();
        let mut engine = PricingEngine::parse_pricing(DUMMY_JSON).unwrap();

        engine.apply_overrides_from_path(&path).unwrap();

        let pricing = &engine.models["model-a"];
        assert_eq!(pricing.input_cost_per_token, Some(0.009));
        assert_eq!(pricing.output_cost_per_token, Some(0.002));
        assert_eq!(pricing.cache_read_cost, Some(0.0009));
        remove_temporary_override(&path);
    }

    #[test]
    fn test_pricing_override_adds_custom_model() {
        let path = temporary_override_path("custom");
        fs::write(
            &path,
            r#"{
                "custom-model": {
                    "input_cost_per_token": 0.004,
                    "output_cost_per_token": 0.008,
                    "cache_creation_input_token_cost": 0.005
                }
            }"#,
        )
        .unwrap();
        let mut engine = PricingEngine::parse_pricing(DUMMY_JSON).unwrap();

        engine.apply_overrides_from_path(&path).unwrap();

        let pricing = engine
            .find_pricing("custom-model")
            .expect("custom model should be added");
        assert_eq!(pricing.input_cost_per_token, Some(0.004));
        assert_eq!(pricing.output_cost_per_token, Some(0.008));
        assert_eq!(pricing.cache_creation_cost, Some(0.005));
        remove_temporary_override(&path);
    }

    #[test]
    fn test_malformed_pricing_override_keeps_base_prices() {
        let path = temporary_override_path("malformed");
        fs::write(&path, r#"{"model-a": {"input_cost_per_token": "bad"}}"#).unwrap();
        let mut engine = PricingEngine::parse_pricing(DUMMY_JSON).unwrap();

        let error = engine.apply_overrides_from_path(&path).unwrap_err();

        assert!(error
            .to_string()
            .contains("failed to parse pricing overrides"));
        assert_eq!(engine.models["model-a"].input_cost_per_token, Some(0.001));
        remove_temporary_override(&path);
    }

    #[test]
    fn test_unreadable_pricing_override_keeps_base_prices() {
        let path = temporary_override_path("unreadable");
        fs::create_dir(&path).unwrap();
        let mut engine = PricingEngine::parse_pricing(DUMMY_JSON).unwrap();

        let error = engine.apply_overrides_from_path(&path).unwrap_err();

        assert!(error
            .to_string()
            .contains("failed to read pricing overrides"));
        assert_eq!(engine.models["model-a"].input_cost_per_token, Some(0.001));
        remove_temporary_override(&path);
    }

    #[test]
    fn test_zero_cost_gets_repriced() {
        use chrono::Utc;
        use std::borrow::Cow;

        let engine = PricingEngine::parse_pricing(DUMMY_JSON).unwrap();

        let mut records = vec![
            // Record with cost_usd = Some(0.0) should be re-priced
            Record {
                timestamp: Utc::now(),
                provider: Cow::Borrowed("test"),
                model: Some("model-a".to_string()),
                input_tokens: 1000,
                output_tokens: 500,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(0.0),
                message_id: None,
                request_id: None,
                session_id: None,
            },
            // Record with a positive cost should be kept as-is
            Record {
                timestamp: Utc::now(),
                provider: Cow::Borrowed("test"),
                model: Some("model-a".to_string()),
                input_tokens: 1000,
                output_tokens: 500,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(99.0),
                message_id: None,
                request_id: None,
                session_id: None,
            },
            // Record with cost_usd = None should also be priced
            Record {
                timestamp: Utc::now(),
                provider: Cow::Borrowed("test"),
                model: Some("model-a".to_string()),
                input_tokens: 1000,
                output_tokens: 500,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                thinking_tokens: 0,
                cost_usd: None,
                message_id: None,
                request_id: None,
                session_id: None,
            },
        ];

        engine.apply_costs(&mut records);

        // model-a: input=0.001, output=0.002
        // expected = 1000 * 0.001 + 500 * 0.002 = 1.0 + 1.0 = 2.0
        let expected_cost = 2.0;

        // Some(0.0) record got re-priced
        assert_eq!(
            records[0].cost_usd,
            Some(expected_cost),
            "record with cost_usd=Some(0.0) should be re-priced"
        );

        // Positive cost record kept original value
        assert_eq!(
            records[1].cost_usd,
            Some(99.0),
            "record with positive cost should not be re-priced"
        );

        // None record got priced
        assert_eq!(
            records[2].cost_usd,
            Some(expected_cost),
            "record with cost_usd=None should be priced"
        );
    }

    #[test]
    fn compact_pricing_cache_preserves_lookup_and_invalidates_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("pricing.json");
        let compact_path = dir.path().join("pricing_compact.json");

        fs::write(&cache_path, DUMMY_JSON).unwrap();
        let first = PricingEngine::load_cached_or_parse(&cache_path, &compact_path).unwrap();
        assert!(compact_path.exists());
        assert_eq!(
            first
                .find_pricing("claude-3-5-sonnet")
                .unwrap()
                .input_cost_per_token,
            Some(0.003)
        );

        // Overwrite pricing.json cleanly and verify compact cache invalidates instead of
        // serving stale entries, while reusing fast path when unchanged.
        let reloaded = PricingEngine::load_cached_or_parse(&cache_path, &compact_path).unwrap();
        assert_eq!(
            reloaded
                .find_pricing("model-a")
                .unwrap()
                .input_cost_per_token,
            Some(0.001)
        );

        let updated_json = r#"{
            "model-a": { "input_cost_per_token": 0.009, "output_cost_per_token": 0.018 }
        }"#;
        fs::write(&cache_path, updated_json).unwrap();
        let refreshed = PricingEngine::load_cached_or_parse(&cache_path, &compact_path).unwrap();
        assert_eq!(
            refreshed
                .find_pricing("model-a")
                .unwrap()
                .input_cost_per_token,
            Some(0.009)
        );
        assert!(refreshed.find_pricing("gpt-4o-mini").is_none());
    }
}
