//! Shared data-loading pipeline.
//!
//! Discovers provider files, parses them (with cache acceleration),
//! de-duplicates, and optionally applies cost pricing.
//! Used by the CLI command handlers and the MCP server.

use chrono::NaiveDate;

use crate::cache::{self, Cache};
use crate::cli::Cli;
use crate::config::{Config, TimezoneMode};
use crate::cost;
use crate::dedup;
use crate::error;
use crate::source::{self, SourceSet};
use crate::types;

const REDISCOVERY_INTERVAL_SECS: u64 = 30;

#[derive(Debug, Clone, Default)]
pub struct PipelineOptions {
    pub providers: Vec<String>,
    pub since: Option<NaiveDate>,
    pub until: Option<NaiveDate>,
    pub timezone: TimezoneMode,
    pub no_cost: bool,
    pub offline: bool,
    pub refresh: bool,
    pub reparse: bool,
    pub global_run: bool,
}

/// Entries loaded by the pipeline together with pricing availability.
#[derive(Debug)]
pub struct LoadedEntries {
    pub entries: Vec<types::Record>,
    pub pricing_available: bool,
    pub dedup_dropped: usize,
}

impl PipelineOptions {
    #[must_use]
    pub fn from_cli_config(cli: &Cli, config: &Config) -> Self {
        Self {
            providers: if cli.providers.is_empty() {
                config.providers.clone()
            } else {
                cli.providers.clone()
            },
            since: cli.since,
            until: cli.until,
            timezone: config.timezone,
            no_cost: cli.no_cost || config.no_cost,
            offline: cli.offline || config.offline,
            refresh: cli.refresh || config.refresh,
            reparse: cli.reparse || config.reparse,
            global_run: cli.providers.is_empty() && config.providers.is_empty(),
        }
    }
}

/// Load usage entries from all matching providers, parse via cache, and
/// optionally apply pricing.
pub fn load_and_price(
    opts: &PipelineOptions,
    force_offline: bool,
) -> crate::error::Result<Vec<types::Record>> {
    Ok(load_and_price_with_status(opts, force_offline)?.entries)
}

/// Load entries and apply pricing using an already-loaded [`PricingEngine`].
pub fn load_with_pricing(
    opts: &PipelineOptions,
    pricing: Option<&cost::PricingEngine>,
) -> crate::error::Result<LoadedEntries> {
    let registry = SourceSet::new();
    load_with_registry_discovered(&registry, opts, pricing, None)
}

/// Load entries using an existing [`SourceSet`] and optional pre-discovered
/// `(source, path)` pairs so callers such as `tokemon doctor` avoid redundant
/// registry construction and filesystem scans.
pub fn load_with_registry_discovered(
    registry: &SourceSet,
    opts: &PipelineOptions,
    pricing: Option<&cost::PricingEngine>,
    prediscovered: Option<Vec<(&dyn source::Source, std::path::PathBuf)>>,
) -> crate::error::Result<LoadedEntries> {
    let (mut entries, dedup_dropped) = parse_with_cache(registry, opts, prediscovered, pricing)?;
    let mut pricing_available = false;

    if !opts.no_cost {
        if let Some(engine) = pricing {
            pricing_available = engine.has_prices();
            engine.apply_costs(&mut entries);
        }
    }

    Ok(LoadedEntries {
        entries,
        pricing_available,
        dedup_dropped,
    })
}

/// Load entries and report whether a pricing table was available.
pub fn load_and_price_with_status(
    opts: &PipelineOptions,
    force_offline: bool,
) -> crate::error::Result<LoadedEntries> {
    let registry = SourceSet::new();
    let offline = force_offline || opts.offline;
    let pricing_engine = if opts.no_cost {
        None
    } else {
        match cost::PricingEngine::load(offline) {
            Ok(engine) => Some(engine),
            Err(e) => {
                if !force_offline {
                    eprintln!("[tokemon] Warning: pricing unavailable: {e}");
                }
                None
            }
        }
    };

    load_with_registry_discovered(&registry, opts, pricing_engine.as_ref(), None)
}

/// Parse entries using cache. Strategy:
/// 1. Get all cached (file, mtime) pairs in one query
/// 2. Discover provider files and check which have changed
/// 3. Only parse changed files, dedup per file, and store results in cache
fn parse_with_cache(
    registry: &SourceSet,
    opts: &PipelineOptions,
    prediscovered: Option<Vec<(&dyn source::Source, std::path::PathBuf)>>,
    pricing: Option<&cost::PricingEngine>,
) -> crate::error::Result<(Vec<types::Record>, usize)> {
    let mut cache = match Cache::open() {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("[tokemon] Warning: cache unavailable ({e}); parsing all files");
            None
        }
    };

    let providers = resolve_source_refs(registry, &opts.providers)?;

    let Some(ref mut cache) = cache else {
        return Ok(parse_all_directly(
            &providers,
            opts.since,
            opts.until,
            opts.timezone,
        ));
    };

    parse_with_cache_inner(cache, &providers, opts, prediscovered, pricing)
}

#[allow(clippy::too_many_lines)]
fn parse_with_cache_inner(
    cache: &mut Cache,
    providers: &[&dyn source::Source],
    opts: &PipelineOptions,
    prediscovered: Option<Vec<(&dyn source::Source, std::path::PathBuf)>>,
    pricing: Option<&cost::PricingEngine>,
) -> crate::error::Result<(Vec<types::Record>, usize)> {
    // Rebuild cached records for any source whose parser output changed since
    // they were cached (best-effort; a failure only leaves older records).
    for provider in providers {
        if let Err(e) = cache.sync_parser_version(provider.name(), provider.parser_version()) {
            eprintln!(
                "[tokemon] Warning: failed to check parser version for {}: {e}",
                provider.name()
            );
        }
    }

    let has_filters = opts.since.is_some() || opts.until.is_some() || !opts.providers.is_empty();

    // For Local timezone, widen the UTC SQLite query by ±1 day and apply exact
    // local calendar-date filtering in Rust so UTC midnight boundaries match.
    let (query_since, query_until) = match opts.timezone {
        TimezoneMode::Utc => (opts.since, opts.until),
        TimezoneMode::Local | TimezoneMode::Iana(_) => (
            opts.since.and_then(|d| d.pred_opt()),
            opts.until.and_then(|d| d.succ_opt()),
        ),
    };

    // If cache is fresh and no --refresh/--reparse flag, skip discovery entirely
    if !opts.refresh && !opts.reparse && !cache.should_rediscover(REDISCOVERY_INTERVAL_SECS) {
        if !opts.no_cost {
            if let Some(engine) = pricing.filter(|p| p.has_prices()) {
                if cache
                    .preserved_stats()
                    .is_ok_and(|s| s.unfrozen_preserved_entries > 0)
                {
                    if let Err(e) = cache.freeze_preserved_costs(engine) {
                        eprintln!("[tokemon] Warning: failed to freeze preserved costs: {e}");
                    }
                }
            }
        }
        let (mut entries, dedup_dropped) = if has_filters {
            cache.load_entries_filtered_with_stats(query_since, query_until, &opts.providers)?
        } else {
            cache.load_all_entries_with_stats()?
        };
        if opts.timezone != TimezoneMode::Utc && (opts.since.is_some() || opts.until.is_some()) {
            entries =
                crate::rollup::filter_by_date_in(entries, opts.since, opts.until, opts.timezone);
        }
        // Dedup is handled inside load_all_entries / load_entries_filtered.
        entries.sort_by_key(|e| e.timestamp);
        return Ok((entries, dedup_dropped));
    }

    // When --reparse, ignore cached mtimes so every file gets re-parsed
    let cached_mtimes = if opts.reparse {
        std::collections::HashMap::new()
    } else {
        cache.cached_file_mtimes().unwrap_or_default()
    };

    // Discover all files (or reuse pre-discovered files) and collect paths for preservation tracking
    let all_discovered: Vec<(&dyn source::Source, std::path::PathBuf)> = prediscovered
        .unwrap_or_else(|| {
            providers
                .iter()
                .flat_map(|provider| {
                    provider
                        .discover_files()
                        .into_iter()
                        .map(move |file| (*provider, file))
                })
                .collect()
        });

    let discovered_files: std::collections::HashSet<String> = all_discovered
        .iter()
        .map(|(_, file)| file.display().to_string())
        .collect();

    // Mark entries from deleted files as preserved (only when discovering all providers,
    // otherwise we'd incorrectly mark entries from non-filtered providers).
    // Best-effort: log a warning if it fails rather than aborting the pipeline.
    if opts.global_run {
        if let Err(e) = cache.mark_preserved(&discovered_files) {
            eprintln!("[tokemon] Warning: failed to mark preserved entries: {e}");
        }
    }
    if !opts.no_cost {
        if let Some(engine) = pricing.filter(|p| p.has_prices()) {
            if let Err(e) = cache.freeze_preserved_costs(engine) {
                eprintln!("[tokemon] Warning: failed to freeze preserved costs: {e}");
            }
        }
    }

    // Find files that need (re)parsing.
    // Use WAL-aware mtime for .db files so we detect SQLite WAL writes.
    let files_to_parse: Vec<_> = all_discovered
        .into_iter()
        .filter_map(|(provider, file)| {
            let mtime = cache::file_mtime_secs_for_db(&file).unwrap_or(0);
            let file_key = file.display().to_string();
            if cached_mtimes.get(&file_key) == Some(&mtime) {
                None
            } else {
                Some((provider, file, mtime))
            }
        })
        .collect();

    // Parse changed files in parallel, dedup each file before writing, then store in a single transaction
    let mut parsed_fallback = Vec::new();
    let mut per_file_dedup_dropped = 0usize;
    if files_to_parse.is_empty() {
        // No files changed, but update the discovery timestamp so we
        // don't re-discover on the next invocation within the interval.
        if let Err(e) = cache.set_last_discovery() {
            eprintln!("[tokemon] Warning: failed to update discovery timestamp: {e}");
        }
    } else {
        use rayon::prelude::*;

        // Parse and deduplicate each file in parallel before writing to SQLite
        // so partial streaming chunks never pollute usage.db or double-count across midnight.
        let parsed_with_stats: Vec<_> = files_to_parse
            .par_iter()
            .filter_map(|(provider, file, mtime)| match provider.parse_file(file) {
                Ok(entries) => {
                    let (deduped, dropped) = dedup::deduplicate_with_stats(entries);
                    Some(((provider.name(), file.as_path(), *mtime, deduped), dropped))
                }
                Err(e) => {
                    eprintln!(
                        "[tokemon] Warning: failed to parse {}: {}",
                        file.display(),
                        e
                    );
                    None
                }
            })
            .collect();

        let mut parsed = Vec::with_capacity(parsed_with_stats.len());
        for (item, dropped) in parsed_with_stats {
            per_file_dedup_dropped = per_file_dedup_dropped.saturating_add(dropped);
            parsed.push(item);
        }

        // Write all parsed results in a single transaction
        if !parsed.is_empty() {
            let had_records = parsed.iter().any(|(_, _, _, entries)| !entries.is_empty());
            match cache.write_file_entries(&parsed) {
                Ok(n) => {
                    if had_records && n == 0 {
                        eprintln!("[tokemon] Warning: parsed files but wrote 0 entries to cache");
                    }
                }
                Err(e) => {
                    eprintln!("[tokemon] Warning: cache write failed: {e}");
                    // Save the parsed entries to append directly to the loaded entries
                    // since they failed to write to the database
                    parsed_fallback = parsed
                        .into_iter()
                        .flat_map(|(_, _, _, entries)| entries)
                        .collect();
                }
            }
        }
    }

    let (mut entries, loaded_dedup_dropped) = if has_filters {
        cache.load_entries_filtered_with_stats(query_since, query_until, &opts.providers)?
    } else {
        cache.load_all_entries_with_stats()?
    };
    let mut dedup_dropped = per_file_dedup_dropped.saturating_add(loaded_dedup_dropped);

    if !parsed_fallback.is_empty() {
        entries.extend(parsed_fallback);
        let (deduped, extra_dropped) = dedup::deduplicate_with_stats(entries);
        entries = crate::rollup::filter_by_date_in(deduped, opts.since, opts.until, opts.timezone);
        dedup_dropped = dedup_dropped.saturating_add(extra_dropped);
    } else if opts.timezone != TimezoneMode::Utc && (opts.since.is_some() || opts.until.is_some()) {
        entries = crate::rollup::filter_by_date_in(entries, opts.since, opts.until, opts.timezone);
    }

    // Dedup is handled per-file before write and cross-file inside load_all_entries / load_entries_filtered.
    entries.sort_by_key(|e| e.timestamp);
    Ok((entries, dedup_dropped))
}

pub(crate) fn resolve_source_refs<'a>(
    registry: &'a SourceSet,
    filter: &[String],
) -> crate::error::Result<Vec<&'a dyn source::Source>> {
    if filter.is_empty() {
        return Ok(registry.all());
    }

    filter
        .iter()
        .map(|name| {
            registry
                .get(name)
                .ok_or_else(|| error::TokemonError::ProviderNotFound(name.clone()))
        })
        .collect()
}

fn parse_all_directly(
    providers: &[&dyn source::Source],
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
    tz: TimezoneMode,
) -> (Vec<types::Record>, usize) {
    let mut entries = Vec::new();
    for provider in providers {
        match provider.parse_all() {
            Ok(e) => entries.extend(e),
            Err(e) => eprintln!("[tokemon] Warning: {}: {}", provider.name(), e),
        }
    }
    let (deduped, dropped) = dedup::deduplicate_with_stats(entries);
    let mut entries = crate::rollup::filter_by_date_in(deduped, since, until, tz);
    entries.sort_by_key(|e| e.timestamp);
    (entries, dropped)
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::fs;
    use std::path::{Path, PathBuf};

    use chrono::{DateTime, NaiveDate};

    use super::*;

    struct MidnightStreamingSource {
        dir: PathBuf,
        file: PathBuf,
    }

    impl source::Source for MidnightStreamingSource {
        fn name(&self) -> &'static str {
            "claude-code"
        }

        fn display_name(&self) -> &'static str {
            "Claude Code"
        }

        fn data_dir(&self) -> PathBuf {
            self.dir.clone()
        }

        fn discover_files(&self) -> Vec<PathBuf> {
            vec![self.file.clone()]
        }

        fn parse_file(&self, _path: &Path) -> crate::error::Result<Vec<types::Record>> {
            let chunk1 = types::Record {
                timestamp: DateTime::parse_from_rfc3339("2026-04-01T23:59:59Z")
                    .unwrap()
                    .to_utc(),
                provider: Cow::Borrowed("claude-code"),
                model: Some("claude-sonnet-4-6".to_string()),
                input_tokens: 100,
                output_tokens: 4,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: None,
                message_id: Some("msg_midnight".to_string()),
                request_id: Some("req_midnight".to_string()),
                session_id: Some("sess_midnight".to_string()),
            };
            let chunk2 = types::Record {
                timestamp: DateTime::parse_from_rfc3339("2026-04-02T00:00:01Z")
                    .unwrap()
                    .to_utc(),
                output_tokens: 250,
                ..chunk1.clone()
            };
            Ok(vec![chunk1, chunk2])
        }
    }

    #[test]
    fn midnight_spanning_streaming_request_counted_once_in_cache_and_direct_paths() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sess.jsonl");
        fs::write(&file, "{}\n").unwrap();

        let src = MidnightStreamingSource {
            dir: dir.path().to_path_buf(),
            file,
        };
        let providers: Vec<&dyn source::Source> = vec![&src];
        let day1 = NaiveDate::from_ymd_opt(2026, 4, 1).unwrap();
        let day2 = NaiveDate::from_ymd_opt(2026, 4, 2).unwrap();

        // 1. Cached path: per-file dedup prevents the 23:59:59 partial chunk from entering usage.db
        let mut cache = Cache::open_in_memory_for_test();
        let day1_opts = PipelineOptions {
            since: Some(day1),
            until: Some(day1),
            timezone: TimezoneMode::Utc,
            refresh: true,
            ..PipelineOptions::default()
        };
        let (day1_entries, day1_dropped) =
            parse_with_cache_inner(&mut cache, &providers, &day1_opts, None, None).unwrap();
        assert_eq!(day1_dropped, 1);
        assert!(day1_entries.is_empty());

        let day2_opts = PipelineOptions {
            since: Some(day2),
            until: Some(day2),
            timezone: TimezoneMode::Utc,
            ..PipelineOptions::default()
        };
        let (day2_entries, _) =
            parse_with_cache_inner(&mut cache, &providers, &day2_opts, None, None).unwrap();
        assert_eq!(day2_entries.len(), 1);
        assert_eq!(day2_entries[0].output_tokens, 250);

        // Verify SQLite itself only holds the single deduplicated final chunk
        let all_cached = cache.load_all_entries().unwrap();
        assert_eq!(all_cached.len(), 1);
        assert_eq!(all_cached[0].output_tokens, 250);

        // 2. Direct fallback path: dedup runs BEFORE date filtering
        let (direct_day1, _) =
            parse_all_directly(&providers, Some(day1), Some(day1), TimezoneMode::Utc);
        let (direct_day2, _) =
            parse_all_directly(&providers, Some(day2), Some(day2), TimezoneMode::Utc);
        assert!(direct_day1.is_empty());
        assert_eq!(direct_day2.len(), 1);
        assert_eq!(direct_day2[0].output_tokens, 250);
    }
}
