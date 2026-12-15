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
    let (mut entries, dedup_dropped) = parse_with_cache(&registry, opts)?;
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
    let (mut entries, dedup_dropped) = parse_with_cache(&registry, opts)?;
    let mut pricing_available = false;

    if !opts.no_cost {
        let offline = force_offline || opts.offline;
        match cost::PricingEngine::load(offline) {
            Ok(engine) => {
                pricing_available = engine.has_prices();
                engine.apply_costs(&mut entries);
            }
            Err(e) => {
                if !force_offline {
                    eprintln!("[tokemon] Warning: pricing unavailable: {e}");
                }
            }
        }
    }

    Ok(LoadedEntries {
        entries,
        pricing_available,
        dedup_dropped,
    })
}

/// Parse entries using cache. Strategy:
/// 1. Get all cached (file, mtime) pairs in one query
/// 2. Discover provider files and check which have changed
/// 3. Only parse changed files, store results in cache
#[allow(clippy::too_many_lines)]
fn parse_with_cache(
    registry: &SourceSet,
    opts: &PipelineOptions,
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

    // Rebuild cached records for any source whose parser output changed since
    // they were cached (best-effort; a failure only leaves older records).
    for provider in &providers {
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
        TimezoneMode::Local => (
            opts.since.and_then(|d| d.pred_opt()),
            opts.until.and_then(|d| d.succ_opt()),
        ),
    };

    // If cache is fresh and no --refresh/--reparse flag, skip discovery entirely
    if !opts.refresh && !opts.reparse && !cache.should_rediscover(REDISCOVERY_INTERVAL_SECS) {
        let (mut entries, dedup_dropped) = if has_filters {
            cache.load_entries_filtered_with_stats(query_since, query_until, &opts.providers)?
        } else {
            cache.load_all_entries_with_stats()?
        };
        if opts.timezone == TimezoneMode::Local && (opts.since.is_some() || opts.until.is_some()) {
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

    // Discover all files and collect their paths for preservation tracking
    let all_discovered: Vec<(&dyn source::Source, std::path::PathBuf)> = providers
        .iter()
        .flat_map(|provider| {
            provider
                .discover_files()
                .into_iter()
                .map(move |file| (*provider, file))
        })
        .collect();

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

    // Parse changed files in parallel, then store in a single transaction
    let mut parsed_fallback = Vec::new();
    if files_to_parse.is_empty() {
        // No files changed, but update the discovery timestamp so we
        // don't re-discover on the next invocation within the interval.
        if let Err(e) = cache.set_last_discovery() {
            eprintln!("[tokemon] Warning: failed to update discovery timestamp: {e}");
        }
    } else {
        use rayon::prelude::*;

        // Parse in parallel
        let parsed: Vec<_> = files_to_parse
            .par_iter()
            .filter_map(|(provider, file, mtime)| match provider.parse_file(file) {
                Ok(entries) => Some((provider.name(), file.as_path(), *mtime, entries)),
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

    let (mut entries, mut dedup_dropped) = if has_filters {
        cache.load_entries_filtered_with_stats(query_since, query_until, &opts.providers)?
    } else {
        cache.load_all_entries_with_stats()?
    };

    if !parsed_fallback.is_empty() {
        let filtered_fallback = crate::rollup::filter_by_date_in(
            parsed_fallback,
            opts.since,
            opts.until,
            opts.timezone,
        );
        entries.extend(filtered_fallback);
        let (deduped, extra_dropped) = dedup::deduplicate_with_stats(entries);
        entries = deduped;
        dedup_dropped = dedup_dropped.saturating_add(extra_dropped);
    }

    if opts.timezone == TimezoneMode::Local && (opts.since.is_some() || opts.until.is_some()) {
        entries = crate::rollup::filter_by_date_in(entries, opts.since, opts.until, opts.timezone);
    }

    // Dedup is handled inside load_all_entries / load_entries_filtered.
    entries.sort_by_key(|e| e.timestamp);
    Ok((entries, dedup_dropped))
}

fn resolve_source_refs<'a>(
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
    let (mut entries, dropped) =
        dedup::deduplicate_with_stats(crate::rollup::filter_by_date_in(entries, since, until, tz));
    entries.sort_by_key(|e| e.timestamp);
    (entries, dropped)
}
