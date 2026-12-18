use std::collections::{HashMap, HashSet};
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
const COMPACT_FORMAT_VERSION: u32 = 2;
const PRICING_OVERRIDE_FILENAME: &str = "pricing_override.json";
pub(crate) const LONG_CONTEXT_THRESHOLD_TOKENS: u64 = 200_000;

#[derive(Debug, Clone, Copy)]
pub(crate) struct TierRates {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
}

/// Generic model/router tokens that must never fuzzy/prefix-match catalog entries.
const FUZZY_BLOCKLIST: &[&str] = &[
    "auto",
    "mini",
    "chat",
    "base",
    "claude",
    "anthropic",
    "gemini",
    "model",
    "router",
    "default",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostStatus {
    Reported,
    CatalogPriced,
    OverridePriced,
    SelfHostedFree,
    Unpriced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PricingProvenance {
    pub source: String,
    pub matched_key: Option<String>,
    pub match_kind: String,
    pub snapshot_age_days: Option<u64>,
}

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
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "cache_creation_input_token_cost_above_1hr"
    )]
    pub cache_creation_1h_cost: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "input_cost_per_token_above_200k_tokens"
    )]
    pub input_cost_per_token_above_200k: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "output_cost_per_token_above_200k_tokens"
    )]
    pub output_cost_per_token_above_200k: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "cache_read_input_token_cost_above_200k_tokens"
    )]
    pub cache_read_cost_above_200k: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "cache_creation_input_token_cost_above_200k_tokens"
    )]
    pub cache_creation_cost_above_200k: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "cache_creation_input_token_cost_above_1hr_above_200k_tokens"
    )]
    pub cache_creation_1h_cost_above_200k: Option<f64>,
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
    override_keys: HashSet<String>,
    snapshot_age_days: Option<u64>,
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

    /// Number of pricing entries loaded (base catalog + overrides).
    #[must_use]
    pub fn model_count(&self) -> usize {
        self.models.len()
    }

    /// Number of model keys provided or modified by local overrides.
    #[must_use]
    pub fn override_count(&self) -> usize {
        self.override_keys.len()
    }

    /// Age in whole days of the on-disk pricing catalog snapshot, if known.
    #[must_use]
    pub fn snapshot_age_days(&self) -> Option<u64> {
        self.snapshot_age_days
    }

    /// Path to the cached remote pricing catalog.
    #[must_use]
    pub fn cache_file_path() -> PathBuf {
        Self::cache_path()
    }

    /// Path to the user pricing override file.
    #[must_use]
    pub fn override_file_path() -> PathBuf {
        Self::override_path()
    }

    /// Explain how `model` would be priced by this engine without mutating records.
    #[must_use]
    pub fn explain_pricing(&self, model: &str) -> (CostStatus, PricingProvenance) {
        if model.trim().is_empty() {
            return (
                CostStatus::Unpriced,
                PricingProvenance {
                    source: "unpriced".to_string(),
                    matched_key: None,
                    match_kind: "missing_model".to_string(),
                    snapshot_age_days: self.snapshot_age_days,
                },
            );
        }

        match self.find_pricing_resolved(model) {
            Some((key, pricing, match_kind)) => {
                let is_override = self.override_keys.contains(key);
                let status = if pricing.is_explicit_zero() {
                    CostStatus::SelfHostedFree
                } else if is_override {
                    CostStatus::OverridePriced
                } else {
                    CostStatus::CatalogPriced
                };
                let source = if is_override { "override" } else { "catalog" };
                (
                    status,
                    PricingProvenance {
                        source: source.to_string(),
                        matched_key: Some(key.to_string()),
                        match_kind: match_kind.to_string(),
                        snapshot_age_days: self.snapshot_age_days,
                    },
                )
            }
            None => (
                CostStatus::Unpriced,
                PricingProvenance {
                    source: "unpriced".to_string(),
                    matched_key: None,
                    match_kind: "none".to_string(),
                    snapshot_age_days: self.snapshot_age_days,
                },
            ),
        }
    }

    /// Explain the effective cost status & provenance of a `Record`.
    #[must_use]
    pub fn explain_record(&self, record: &Record) -> (CostStatus, PricingProvenance) {
        if record.cost_usd.is_some_and(|c| c > 0.0) {
            return (
                CostStatus::Reported,
                PricingProvenance {
                    source: "reported".to_string(),
                    matched_key: record.model.clone(),
                    match_kind: "provider_reported".to_string(),
                    snapshot_age_days: self.snapshot_age_days,
                },
            );
        }
        match record.model.as_deref() {
            Some(model) => self.explain_pricing(model),
            None => self.explain_pricing(""),
        }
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
                    Ok(mut engine) => {
                        // Save to cache only if valid
                        if let Some(parent) = cache_path.parent() {
                            let _ = paths::ensure_private_dir(parent);
                        }
                        if fs::write(&cache_path, &data).is_ok() {
                            let _ = paths::set_private_file_permissions(&cache_path);
                            Self::write_compact_cache(&cache_path, &compact_path, &engine.models);
                            engine.snapshot_age_days = Self::file_age_days(&cache_path);
                        } else {
                            engine.snapshot_age_days = Some(0);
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
            override_keys: HashSet::new(),
            snapshot_age_days: None,
            prefix_index: OnceLock::new(),
        }
    }

    /// Apply costs to all entries in-place, caching pricing lookups per model.
    ///
    /// Records whose model is missing or unpriced remain `cost_usd = None`
    /// rather than `$0.00`. Explicitly free (`$0.0`) catalog or override models
    /// receive `Some(0.0)`.
    pub fn apply_costs(&self, entries: &mut [Record]) {
        let mut pricing_cache: HashMap<&str, Option<&ModelPricing>> = HashMap::new();

        for entry in entries.iter_mut() {
            // Skip records that already have a positive reported/cached cost —
            // re-pricing would cause cost fluctuations when records are loaded
            // from cache.
            //
            // Records with `Some(0.0)` are treated as unverified/unpriced unless
            // a catalog/override entry explicitly prices them at `$0.0`: some
            // parsers store `cost: 0` when they don't know the model price.
            if entry.cost_usd.is_some_and(|c| c > 0.0) {
                continue;
            }

            let model = match &entry.model {
                Some(m) if !m.trim().is_empty() => m.as_str(),
                _ => {
                    entry.cost_usd = None;
                    continue;
                }
            };

            let pricing = pricing_cache
                .entry(model)
                .or_insert_with(|| self.find_pricing(model));

            entry.cost_usd = pricing.map(|p| calculate_entry_cost(entry, p));
        }
    }

    /// Estimate USD saved by prompt cache reads compared to uncached input token pricing.
    #[must_use]
    pub fn estimate_cache_savings_refs(&self, entries: &[&Record]) -> f64 {
        if !self.has_prices() {
            return 0.0;
        }
        let mut pricing_cache: HashMap<&str, Option<&ModelPricing>> = HashMap::new();
        let mut saved = 0.0;
        for entry in entries {
            if entry.cache_read_tokens == 0 {
                continue;
            }
            let Some(model) = entry.model.as_deref().filter(|m| !m.trim().is_empty()) else {
                continue;
            };
            let pricing = pricing_cache
                .entry(model)
                .or_insert_with(|| self.find_pricing(model));
            if let Some(p) = pricing {
                let delta = cache_read_unit_savings(p);
                if delta > 0.0 {
                    saved += (entry.cache_read_tokens as f64) * delta;
                }
            }
        }
        saved
    }

    /// Estimate USD saved by prompt cache reads for a single aggregated model row.
    #[must_use]
    pub fn estimate_model_cache_savings(
        &self,
        raw_model: &str,
        cache_read_tokens: u64,
    ) -> Option<f64> {
        if cache_read_tokens == 0 || raw_model.trim().is_empty() || !self.has_prices() {
            return None;
        }
        let pricing = self.resolve_model_pricing(raw_model)?;
        let delta = cache_read_unit_savings(pricing);
        if delta <= 0.0 {
            return None;
        }
        let saved = (cache_read_tokens as f64) * delta;
        (saved > 0.005).then_some(saved)
    }

    /// Compute catalog/override USD cost for a single record without mutating it.
    #[cfg(test)]
    #[must_use]
    pub fn price_record(&self, entry: &Record) -> Option<f64> {
        let model = entry.model.as_deref().filter(|m| !m.trim().is_empty())?;
        let pricing = self.find_pricing(model)?;
        Some(calculate_entry_cost(entry, pricing))
    }

    /// Resolve catalog/override pricing for `model` (exposed crate-internally for batch caching).
    #[must_use]
    pub(crate) fn resolve_model_pricing(&self, model: &str) -> Option<&ModelPricing> {
        self.find_pricing(model)
    }

    /// Compute USD cost from an already-resolved [`ModelPricing`] entry.
    #[must_use]
    pub(crate) fn compute_entry_cost(entry: &Record, pricing: &ModelPricing) -> f64 {
        calculate_entry_cost(entry, pricing)
    }

    #[cfg(test)]
    pub(crate) fn parse_pricing_for_test(raw: &str) -> Result<Self> {
        Self::parse_pricing(raw)
    }

    /// Estimate the incremental USD rebuild penalty if `warm_tokens` drop out of cache
    /// and must be re-written rather than served as cache reads.
    #[must_use]
    pub fn estimate_cache_rebuild_cost(
        &self,
        model: &str,
        warm_tokens: u64,
        is_1h: bool,
    ) -> Option<f64> {
        if warm_tokens == 0 || model.trim().is_empty() || !self.has_prices() {
            return None;
        }
        let pricing = self.find_pricing(model)?;
        let long_ctx = warm_tokens > LONG_CONTEXT_THRESHOLD_TOKENS;
        let input_rate = if long_ctx {
            pricing
                .input_cost_per_token_above_200k
                .or(pricing.input_cost_per_token)
        } else {
            pricing.input_cost_per_token
        }
        .unwrap_or(0.0);
        let read_rate = if long_ctx {
            pricing
                .cache_read_cost_above_200k
                .or(pricing.cache_read_cost)
        } else {
            pricing.cache_read_cost
        }
        .unwrap_or(input_rate);
        let write_rate = if is_1h {
            if long_ctx {
                pricing
                    .cache_creation_1h_cost_above_200k
                    .or(pricing.cache_creation_1h_cost)
            } else {
                pricing.cache_creation_1h_cost
            }
            .unwrap_or(2.0 * input_rate)
        } else if long_ctx {
            pricing
                .cache_creation_cost_above_200k
                .or(pricing.cache_creation_cost)
                .unwrap_or(input_rate)
        } else {
            pricing.cache_creation_cost.unwrap_or(input_rate)
        };
        let delta = (write_rate - read_rate).max(0.0);
        (delta > 0.0).then_some((warm_tokens as f64) * delta)
    }

    /// Resolve model pricing, preferring an explicit Vertex route.
    fn find_pricing(&self, model: &str) -> Option<&ModelPricing> {
        self.find_pricing_resolved(model)
            .map(|(_, pricing, _)| pricing)
    }

    fn find_pricing_resolved(&self, model: &str) -> Option<(&str, &ModelPricing, &'static str)> {
        let (route, plain_model) = split_pricing_route(model);
        let normalized = normalize_model_name(plain_model);
        let is_blocklisted_query = is_fuzzy_blocklisted(&normalized);
        let mut candidates: Vec<(String, &'static str)> = Vec::with_capacity(12);

        if let Some((k, p)) = self.models.get_key_value(model) {
            if p.has_any_rate() && (!is_blocklisted_query || self.override_keys.contains(k)) {
                return Some((k.as_str(), p, "exact"));
            }
        }

        if let Some(provider) = route {
            push_model_candidates(
                &mut candidates,
                Some(provider),
                plain_model,
                &normalized,
                "routed_variant",
            );
        }
        push_model_candidates(
            &mut candidates,
            None,
            plain_model,
            &normalized,
            "normalized",
        );

        if !is_blocklisted_query {
            for provider in ordered_provider_prefixes(route, &normalized) {
                push_model_candidates(
                    &mut candidates,
                    Some(provider),
                    plain_model,
                    &normalized,
                    "provider_prefixed",
                );
            }
        }

        for (candidate, kind) in candidates {
            if let Some((k, p)) = self.models.get_key_value(&candidate) {
                if p.has_any_rate() && (!is_blocklisted_query || self.override_keys.contains(k)) {
                    let effective_kind = if candidate == model { "exact" } else { kind };
                    return Some((k.as_str(), p, effective_kind));
                }
            }
        }

        // Generic tokens in FUZZY_BLOCKLIST never fuzzy/prefix-match catalog entries.
        if is_blocklisted_query {
            return None;
        }

        // Fall back to a deterministic longest-prefix match using cached normalized
        // keys. Provider rank breaks ties so an explicit route cannot select
        // another provider's otherwise-equivalent entry.
        let index = self.prefix_index.get_or_init(|| {
            self.models
                .iter()
                .filter(|(_, pricing)| pricing.has_any_rate())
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
                if is_fuzzy_blocklisted(&entry.normalized_key)
                    && !self.override_keys.contains(&entry.key)
                {
                    return None;
                }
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
        matches
            .first()
            .map(|(key, pricing, _, _)| (*key, *pricing, "prefix"))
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

    fn file_age_days(path: &Path) -> Option<u64> {
        let modified = fs::metadata(path).ok()?.modified().ok()?;
        let age = SystemTime::now().duration_since(modified).ok()?;
        Some(age.as_secs() / 86_400)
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
            self.override_keys.insert(model.clone());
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
        let age_days = Self::file_age_days(cache_path);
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
                            override_keys: HashSet::new(),
                            snapshot_age_days: age_days,
                            prefix_index: OnceLock::new(),
                        });
                    }
                }
            }
        }

        let raw = fs::read_to_string(cache_path)?;
        let mut engine = Self::parse_pricing(&raw)?;
        engine.snapshot_age_days = age_days;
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
            if fs::write(compact_path, encoded).is_ok() {
                let _ = paths::set_private_file_permissions(compact_path);
            }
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
        let mut models: HashMap<String, ModelPricing> = serde_json::from_str(data)
            .map_err(|e| TokemonError::Pricing(format!("failed to parse pricing JSON: {e}")))?;
        models.retain(|key, pricing| key != "sample_spec" && pricing.has_any_rate());
        Ok(Self {
            models,
            override_keys: HashSet::new(),
            snapshot_age_days: None,
            prefix_index: OnceLock::new(),
        })
    }
}

fn cache_read_unit_savings(pricing: &ModelPricing) -> f64 {
    let input_rate = pricing.input_cost_per_token.unwrap_or(0.0);
    let cache_read_rate = pricing.cache_read_cost.unwrap_or(input_rate);
    (input_rate - cache_read_rate).max(0.0)
}

fn calculate_entry_cost(entry: &Record, p: &ModelPricing) -> f64 {
    let prompt_tokens = entry
        .input_tokens
        .saturating_add(entry.cache_read_tokens)
        .saturating_add(entry.cache_creation_tokens)
        .saturating_add(entry.cache_creation_1h_tokens);
    let long_ctx = prompt_tokens > LONG_CONTEXT_THRESHOLD_TOKENS;

    let input_rate = if long_ctx {
        p.input_cost_per_token_above_200k.or(p.input_cost_per_token)
    } else {
        p.input_cost_per_token
    }
    .unwrap_or(0.0);

    let output_rate = if long_ctx {
        p.output_cost_per_token_above_200k
            .or(p.output_cost_per_token)
    } else {
        p.output_cost_per_token
    }
    .unwrap_or(0.0);

    let cache_read_rate = if long_ctx {
        p.cache_read_cost_above_200k.or(p.cache_read_cost)
    } else {
        p.cache_read_cost
    }
    .unwrap_or(0.0);

    let cache_creation_rate = if long_ctx {
        p.cache_creation_cost_above_200k.or(p.cache_creation_cost)
    } else {
        p.cache_creation_cost
    }
    .unwrap_or(0.0);

    let cache_creation_1h_rate = if long_ctx {
        p.cache_creation_1h_cost_above_200k
            .or(p.cache_creation_1h_cost)
    } else {
        p.cache_creation_1h_cost
    }
    .unwrap_or(2.0 * input_rate);

    let mut c = 0.0;
    c += entry.input_tokens as f64 * input_rate;
    c += entry.output_tokens as f64 * output_rate;
    c += entry.cache_read_tokens as f64 * cache_read_rate;
    c += entry.cache_creation_tokens as f64 * cache_creation_rate;
    c += entry.cache_creation_1h_tokens as f64 * cache_creation_1h_rate;
    c += entry.thinking_tokens as f64 * output_rate;
    c
}

impl ModelPricing {
    #[must_use]
    pub(crate) fn has_above_200k_tier(&self) -> bool {
        self.input_cost_per_token_above_200k.is_some()
            || self.output_cost_per_token_above_200k.is_some()
            || self.cache_read_cost_above_200k.is_some()
            || self.cache_creation_cost_above_200k.is_some()
            || self.cache_creation_1h_cost_above_200k.is_some()
    }

    #[must_use]
    pub(crate) fn tier_rates(&self, above_200k: bool) -> TierRates {
        let input = if above_200k {
            self.input_cost_per_token_above_200k
                .or(self.input_cost_per_token)
        } else {
            self.input_cost_per_token
        }
        .unwrap_or(0.0);
        let output = if above_200k {
            self.output_cost_per_token_above_200k
                .or(self.output_cost_per_token)
        } else {
            self.output_cost_per_token
        }
        .unwrap_or(0.0);
        let cache_read = if above_200k {
            self.cache_read_cost_above_200k.or(self.cache_read_cost)
        } else {
            self.cache_read_cost
        }
        .unwrap_or(input);
        TierRates {
            input,
            output,
            cache_read,
        }
    }

    #[must_use]
    pub fn has_any_rate(&self) -> bool {
        self.input_cost_per_token.is_some()
            || self.output_cost_per_token.is_some()
            || self.cache_read_cost.is_some()
            || self.cache_creation_cost.is_some()
            || self.cache_creation_1h_cost.is_some()
            || self.input_cost_per_token_above_200k.is_some()
            || self.output_cost_per_token_above_200k.is_some()
            || self.cache_read_cost_above_200k.is_some()
            || self.cache_creation_cost_above_200k.is_some()
            || self.cache_creation_1h_cost_above_200k.is_some()
    }

    #[must_use]
    pub fn is_explicit_zero(&self) -> bool {
        self.has_any_rate()
            && self.input_cost_per_token.unwrap_or(0.0) == 0.0
            && self.output_cost_per_token.unwrap_or(0.0) == 0.0
            && self.cache_read_cost.unwrap_or(0.0) == 0.0
            && self.cache_creation_cost.unwrap_or(0.0) == 0.0
            && self.cache_creation_1h_cost.unwrap_or(0.0) == 0.0
            && self.input_cost_per_token_above_200k.unwrap_or(0.0) == 0.0
            && self.output_cost_per_token_above_200k.unwrap_or(0.0) == 0.0
            && self.cache_read_cost_above_200k.unwrap_or(0.0) == 0.0
            && self.cache_creation_cost_above_200k.unwrap_or(0.0) == 0.0
            && self.cache_creation_1h_cost_above_200k.unwrap_or(0.0) == 0.0
    }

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
        if overrides.cache_creation_1h_cost.is_some() {
            self.cache_creation_1h_cost = overrides.cache_creation_1h_cost;
        }
        if overrides.input_cost_per_token_above_200k.is_some() {
            self.input_cost_per_token_above_200k = overrides.input_cost_per_token_above_200k;
        }
        if overrides.output_cost_per_token_above_200k.is_some() {
            self.output_cost_per_token_above_200k = overrides.output_cost_per_token_above_200k;
        }
        if overrides.cache_read_cost_above_200k.is_some() {
            self.cache_read_cost_above_200k = overrides.cache_read_cost_above_200k;
        }
        if overrides.cache_creation_cost_above_200k.is_some() {
            self.cache_creation_cost_above_200k = overrides.cache_creation_cost_above_200k;
        }
        if overrides.cache_creation_1h_cost_above_200k.is_some() {
            self.cache_creation_1h_cost_above_200k = overrides.cache_creation_1h_cost_above_200k;
        }
    }
}

fn is_fuzzy_blocklisted(normalized: &str) -> bool {
    FUZZY_BLOCKLIST.contains(&normalized)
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
    candidates: &mut Vec<(String, &'static str)>,
    provider: Option<&str>,
    model: &str,
    normalized: &str,
    kind: &'static str,
) {
    for variant in [model, normalized] {
        let candidate = provider.map_or_else(
            || variant.to_string(),
            |provider| format!("{provider}/{variant}"),
        );
        if !candidates.iter().any(|(c, _)| c == &candidate) {
            candidates.push((candidate, kind));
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

        let empty = PricingEngine::empty();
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
            cache_creation_1h_tokens: 0,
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
        let (status, prov) = engine.explain_pricing("custom-model");
        assert_eq!(status, CostStatus::OverridePriced);
        assert_eq!(prov.source, "override");
        assert_eq!(prov.matched_key.as_deref(), Some("custom-model"));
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
    fn test_zero_cost_gets_repriced_and_unpriced_stays_none() {
        use chrono::Utc;
        use std::borrow::Cow;

        let engine = PricingEngine::parse_pricing(DUMMY_JSON).unwrap();

        let make_rec = |model: Option<&str>, cost: Option<f64>| Record {
            timestamp: Utc::now(),
            provider: Cow::Borrowed("test"),
            model: model.map(String::from),
            input_tokens: 1000,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: cost,
            message_id: None,
            request_id: None,
            session_id: None,
        };

        let mut records = vec![
            // Record with cost_usd = Some(0.0) and known model gets re-priced
            make_rec(Some("model-a"), Some(0.0)),
            // Record with a positive cost is kept as-is
            make_rec(Some("model-a"), Some(99.0)),
            // Record with cost_usd = None and known model gets priced
            make_rec(Some("model-a"), None),
            // Record with cost_usd = None and unknown model stays None (unpriced != $0)
            make_rec(Some("unknown-future-model"), None),
            // Record with cost_usd = Some(0.0) and unknown model becomes None (not verified free)
            make_rec(Some("unknown-future-model"), Some(0.0)),
            // Record with missing model stays None
            make_rec(None, None),
        ];

        engine.apply_costs(&mut records);

        let expected_cost = 2.0;
        assert_eq!(records[0].cost_usd, Some(expected_cost));
        assert_eq!(records[1].cost_usd, Some(99.0));
        assert_eq!(records[2].cost_usd, Some(expected_cost));
        assert_eq!(
            records[3].cost_usd, None,
            "record with cost_usd=None stays None when unpriced"
        );
        assert_eq!(
            records[4].cost_usd, None,
            "raw Some(0.0) unpriced model should become None"
        );
        assert_eq!(records[5].cost_usd, None);
    }

    #[test]
    fn explicit_zero_override_and_free_catalog_stay_some_zero() {
        use chrono::Utc;
        use std::borrow::Cow;

        let path = temporary_override_path("selfhosted");
        fs::write(
            &path,
            r#"{
                "ollama/llama3.3": {
                    "input_cost_per_token": 0.0,
                    "output_cost_per_token": 0.0
                }
            }"#,
        )
        .unwrap();
        let mut engine = PricingEngine::parse_pricing(DUMMY_JSON).unwrap();
        engine.apply_overrides_from_path(&path).unwrap();

        let mut records = vec![Record {
            timestamp: Utc::now(),
            provider: Cow::Borrowed("custom"),
            model: Some("ollama/llama3.3".to_string()),
            input_tokens: 5000,
            output_tokens: 1000,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: None,
            message_id: None,
            request_id: None,
            session_id: None,
        }];

        engine.apply_costs(&mut records);
        assert_eq!(records[0].cost_usd, Some(0.0));
        let (status, prov) = engine.explain_pricing("ollama/llama3.3");
        assert_eq!(status, CostStatus::SelfHostedFree);
        assert_eq!(prov.source, "override");

        remove_temporary_override(&path);
    }

    #[test]
    fn fuzzy_blocklist_prevents_generic_token_matches() {
        let engine = PricingEngine::parse_pricing(
            r#"{
                "sample_spec": { "input_cost_per_token": 0.0, "output_cost_per_token": 0.0 },
                "zoom_ai/auto": { "input_cost_per_token": 0.01 },
                "gradium/default": { "input_cost_per_token": 0.02 },
                "deepgram/base": { "input_cost_per_token": 0.03 },
                "anthropic/claude": { "input_cost_per_token": 0.04 },
                "google/gemini": { "input_cost_per_token": 0.05 },
                "openai/chat": { "input_cost_per_token": 0.06 },
                "openai/mini": { "input_cost_per_token": 0.07 },
                "custom/router": { "input_cost_per_token": 0.08 },
                "vendor/model": { "input_cost_per_token": 0.09 },
                "anthropic/claude-3-5-sonnet-20241022": { "input_cost_per_token": 0.003 }
            }"#,
        )
        .unwrap();

        for generic in FUZZY_BLOCKLIST {
            assert!(
                engine.find_pricing(generic).is_none(),
                "generic token '{generic}' must not match catalog entries"
            );
        }
        assert!(engine.find_pricing("claude-unreleased-99").is_none());
        assert!(engine.find_pricing("gemini-unreleased-99").is_none());
        assert!(engine.find_pricing("auto-router-v2").is_none());
        assert!(engine.find_pricing("sample_spec").is_none());

        // Real model still matches cleanly
        assert_eq!(
            engine
                .find_pricing("claude-3-5-sonnet-20241022")
                .unwrap()
                .input_cost_per_token,
            Some(0.003)
        );
    }

    #[test]
    fn cache_creation_1h_and_long_context_pricing() {
        use chrono::Utc;
        use std::borrow::Cow;

        let engine = PricingEngine::parse_pricing(
            r#"{
                "claude-opus-4-6": {
                    "input_cost_per_token": 0.000005,
                    "output_cost_per_token": 0.000025,
                    "cache_read_input_token_cost": 0.0000005,
                    "cache_creation_input_token_cost": 0.00000625,
                    "cache_creation_input_token_cost_above_1hr": 0.00001
                },
                "claude-fallback-1h": {
                    "input_cost_per_token": 0.000003,
                    "output_cost_per_token": 0.000015,
                    "cache_creation_input_token_cost": 0.00000375
                },
                "gemini-long-ctx": {
                    "input_cost_per_token": 0.000001,
                    "output_cost_per_token": 0.00001,
                    "input_cost_per_token_above_200k_tokens": 0.000002,
                    "output_cost_per_token_above_200k_tokens": 0.000015
                }
            }"#,
        )
        .unwrap();

        // Explicit 1h rate: 100k 5m ($0.625) + 100k 1h ($1.00) = $1.625
        let r_explicit = Record {
            timestamp: Utc::now(),
            provider: Cow::Borrowed("claude-code"),
            model: Some("claude-opus-4-6".to_string()),
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 100_000,
            cache_creation_1h_tokens: 100_000,
            thinking_tokens: 0,
            cost_usd: None,
            message_id: None,
            request_id: None,
            session_id: None,
        };
        // Fallback 1h rate (2.0 * input = 0.000006): 100k 5m ($0.375) + 100k 1h ($0.60) = $0.975
        let r_fallback = Record {
            model: Some("claude-fallback-1h".to_string()),
            ..r_explicit.clone()
        };
        // Long context (> 200k prompt tokens) uses above_200k rates
        let r_long = Record {
            timestamp: Utc::now(),
            provider: Cow::Borrowed("gemini"),
            model: Some("gemini-long-ctx".to_string()),
            input_tokens: 250_000,
            output_tokens: 10_000,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: None,
            message_id: None,
            request_id: None,
            session_id: None,
        };

        let mut records = vec![r_explicit.clone(), r_fallback, r_long];
        // Before apply_costs (cost_usd = None), explain_record classifies catalog-priced
        let (st_before, prov_before) = engine.explain_record(&records[0]);
        assert_eq!(st_before, CostStatus::CatalogPriced);
        assert_eq!(prov_before.matched_key.as_deref(), Some("claude-opus-4-6"));

        engine.apply_costs(&mut records);

        assert!((records[0].cost_usd.unwrap() - 1.625).abs() < 1e-9);
        assert!((records[1].cost_usd.unwrap() - 0.975).abs() < 1e-9);
        // 250k * 2e-6 ($0.50) + 10k * 1.5e-5 ($0.15) = $0.65
        assert!((records[2].cost_usd.unwrap() - 0.65).abs() < 1e-9);

        // Verify explain_record treats positive cost_usd as Reported and unknown models as Unpriced
        let (st_rep, _) = engine.explain_record(&records[0]);
        assert_eq!(st_rep, CostStatus::Reported);
        let (st_cat, prov_cat) = engine.explain_pricing("claude-opus-4-6");
        assert_eq!(st_cat, CostStatus::CatalogPriced);
        assert_eq!(prov_cat.matched_key.as_deref(), Some("claude-opus-4-6"));
        let (st_unp, _) = engine.explain_pricing("nonexistent-xyz");
        assert_eq!(st_unp, CostStatus::Unpriced);
    }

    #[test]
    fn compact_pricing_cache_preserves_lookup_and_invalidates_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("pricing.json");
        let compact_path = dir.path().join("pricing_compact.json");

        fs::write(&cache_path, DUMMY_JSON).unwrap();
        let first = PricingEngine::load_cached_or_parse(&cache_path, &compact_path).unwrap();
        assert!(compact_path.exists());
        assert_eq!(first.snapshot_age_days(), Some(0));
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

    #[test]
    fn estimate_cache_rebuild_cost_accounts_for_5m_and_1h_tiers() {
        let json = r#"{
            "anthropic/claude-opus-4-6": {
                "input_cost_per_token": 0.000005,
                "output_cost_per_token": 0.000025,
                "cache_read_input_token_cost": 0.0000005,
                "cache_creation_input_token_cost": 0.00000625,
                "cache_creation_input_token_cost_above_1hr": 0.000010
            }
        }"#;
        let engine = PricingEngine::parse_pricing(json).unwrap();
        // 5m delta = 0.00000625 - 0.0000005 = 0.00000575/tok -> 100k toks = $0.575
        let cost_5m = engine
            .estimate_cache_rebuild_cost("claude-opus-4-6", 100_000, false)
            .expect("5m rebuild cost");
        assert!((cost_5m - 0.575).abs() < 1e-6);

        // 1h delta = 0.000010 - 0.0000005 = 0.0000095/tok -> 100k toks = $0.95
        let cost_1h = engine
            .estimate_cache_rebuild_cost("claude-opus-4-6", 100_000, true)
            .expect("1h rebuild cost");
        assert!((cost_1h - 0.95).abs() < 1e-6);

        assert_eq!(
            engine.estimate_cache_rebuild_cost("claude-opus-4-6", 0, false),
            None
        );
    }

    #[test]
    fn price_record_computes_cost_without_mutating_entry() {
        let json = r#"{
            "claude-sonnet-4-6": {
                "input_cost_per_token": 0.000003,
                "output_cost_per_token": 0.000015
            }
        }"#;
        let engine = PricingEngine::parse_pricing(json).unwrap();
        let rec = Record {
            timestamp: chrono::Utc::now(),
            provider: std::borrow::Cow::Borrowed("claude-code"),
            model: Some("claude-sonnet-4-6".to_string()),
            input_tokens: 1_000,
            output_tokens: 200,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: None,
            message_id: None,
            request_id: None,
            session_id: None,
        };
        let priced = engine.price_record(&rec).expect("priced");
        assert!((priced - 0.006).abs() < 1e-9);
    }

    #[test]
    fn estimate_cache_rebuild_cost_applies_long_context_and_1h_fallback() {
        let json = r#"{
            "anthropic/claude-sonnet-4-6": {
                "input_cost_per_token": 0.000003,
                "input_cost_per_token_above_200k_tokens": 0.000006,
                "cache_read_input_token_cost": 0.0000003,
                "cache_read_input_token_cost_above_200k_tokens": 0.0000006,
                "cache_creation_input_token_cost": 0.00000375,
                "cache_creation_input_token_cost_above_200k_tokens": 0.0000075
            }
        }"#;
        let engine = PricingEngine::parse_pricing(json).unwrap();
        // >200k 5m delta = 0.000_007_5 - 0.000_000_6 = 0.000_006_9/tok * 300_000 = $2.07
        let five_min_long = engine
            .estimate_cache_rebuild_cost("claude-sonnet-4-6", 300_000, false)
            .expect("long-context 5m rebuild cost");
        assert!((five_min_long - 2.07).abs() < 1e-6);

        // >200k 1h falls back to 2x long-context input rate (0.000_012) - 0.000_000_6 = 0.000_011_4 * 300_000 = $3.42
        let one_hour_long = engine
            .estimate_cache_rebuild_cost("claude-sonnet-4-6", 300_000, true)
            .expect("long-context 1h fallback cost");
        assert!((one_hour_long - 3.42).abs() < 1e-6);
    }
}
