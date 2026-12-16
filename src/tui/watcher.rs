//! File watcher and background poller for live data updates.
//!
//! Uses the `notify` crate to watch source data directories for changes and
//! falls back to bounded `recv_timeout(poll_interval)` polling so writes that
//! bypass filesystem notifications (such as SQLite WAL appends) are still
//! detected. Updated records are written to the cache off the UI thread and
//! the UI is notified via [`Event::DataChanged`].

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use notify_debouncer_mini::{new_debouncer, DebouncedEventKind};
use rayon::prelude::*;
use tokio::sync::mpsc;

use crate::source::SourceSet;
use crate::{cache, dedup};

use super::event::Event;

/// Start the file watcher in the background.
///
/// This spawns a thread that watches source data directories for file changes
/// and periodically polls at `poll_interval`. When changes are detected, it
/// re-parses only the modified files, updates the cache off the UI thread,
/// and sends [`Event::DataChanged`] through the event channel.
pub fn start(event_tx: mpsc::UnboundedSender<Event>, poll_interval: Duration) {
    std::thread::spawn(move || {
        run_watcher(&event_tx, poll_interval);
    });
}

/// Send a warning through the event channel. If the channel is closed,
/// silently discard — the TUI is shutting down.
fn warn(tx: &mpsc::UnboundedSender<Event>, msg: String) {
    let _ = tx.send(Event::Warning(msg));
}

fn run_poll_cycle(
    registry: &SourceSet,
    cache: &mut Option<cache::Cache>,
    versions_synced: &mut bool,
    event_tx: &mpsc::UnboundedSender<Event>,
) -> bool {
    if cache.is_none() {
        match cache::Cache::open_with_busy_timeout(Duration::from_secs(2)) {
            Ok(c) => {
                *cache = Some(c);
                *versions_synced = false;
            }
            Err(e) => {
                warn(event_tx, format!("Incremental update failed: {e}"));
                return false;
            }
        }
    }

    let Some(c) = cache.as_mut() else {
        return false;
    };

    if !*versions_synced {
        for provider in registry.all() {
            let _ = c.sync_parser_version(provider.name(), provider.parser_version());
        }
        *versions_synced = true;
    }

    match incremental_update(registry, c, event_tx) {
        Ok(changed) => changed,
        Err(e) => {
            *cache = None;
            *versions_synced = false;
            warn(event_tx, format!("Incremental update failed: {e}"));
            false
        }
    }
}

fn run_watcher(event_tx: &mpsc::UnboundedSender<Event>, poll_interval: Duration) {
    let registry = SourceSet::new();
    let poll_interval = poll_interval.max(Duration::from_millis(250));

    // Collect unique data directories to watch across all registered sources so
    // directories created later still get picked up by periodic polling.
    let mut watch_dirs: Vec<PathBuf> = registry
        .all()
        .iter()
        .flat_map(|s| s.watch_dirs())
        .filter(|d| d.exists())
        .collect();
    watch_dirs.sort();
    watch_dirs.dedup();

    // Keep one persistent Cache connection across polls so opening a writable
    // cache does not repeat `verify_writable()` and bump `PRAGMA data_version`
    // on the UI thread when no source files changed.
    let mut cache: Option<cache::Cache> = None;
    let mut versions_synced = false;

    let (tx, rx) = std::sync::mpsc::channel();
    let debouncer = if watch_dirs.is_empty() {
        None
    } else {
        match new_debouncer(Duration::from_millis(500), tx) {
            Ok(mut debouncer) => {
                for dir in &watch_dirs {
                    if let Err(e) = debouncer
                        .watcher()
                        .watch(dir, notify::RecursiveMode::Recursive)
                    {
                        warn(event_tx, format!("Could not watch {}: {e}", dir.display()));
                    }
                }
                Some(debouncer)
            }
            Err(e) => {
                warn(
                    event_tx,
                    format!("Filesystem watcher unavailable ({e}); falling back to polling"),
                );
                None
            }
        }
    };

    if debouncer.is_none() {
        while !event_tx.is_closed() {
            std::thread::sleep(poll_interval);
            if event_tx.is_closed() {
                break;
            }
            if run_poll_cycle(&registry, &mut cache, &mut versions_synced, event_tx)
                && event_tx.send(Event::DataChanged).is_err()
            {
                break;
            }
        }
        return;
    }

    // Process debounced events and wake on `poll_interval` to catch SQLite WAL
    // writes or newly created source directories.
    loop {
        if event_tx.is_closed() {
            break;
        }
        match rx.recv_timeout(poll_interval) {
            Ok(Ok(events)) => {
                let has_changes = events
                    .iter()
                    .any(|e| matches!(e.kind, DebouncedEventKind::Any));

                if has_changes
                    && run_poll_cycle(&registry, &mut cache, &mut versions_synced, event_tx)
                    && event_tx.send(Event::DataChanged).is_err()
                {
                    break;
                }
            }
            Ok(Err(errors)) => {
                warn(event_tx, format!("Watch error: {errors}"));
            }
            Err(RecvTimeoutError::Timeout) => {
                if run_poll_cycle(&registry, &mut cache, &mut versions_synced, event_tx)
                    && event_tx.send(Event::DataChanged).is_err()
                {
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Re-discover files, parse any that have changed, and write them to the cache.
/// Returns `Ok(true)` when at least one changed file was written.
fn incremental_update(
    registry: &SourceSet,
    cache: &mut cache::Cache,
    event_tx: &mpsc::UnboundedSender<Event>,
) -> anyhow::Result<bool> {
    let cached_mtimes = cache.cached_file_mtimes()?;
    let discovered = registry.discover_all();

    let mut discovered_files = HashSet::new();
    let mut files_to_parse: Vec<(&dyn crate::source::Source, PathBuf, i64)> = Vec::new();
    for (provider, files) in discovered {
        for file in files {
            let file_key = file.display().to_string();
            let mtime = cache::file_mtime_secs_for_db(&file).unwrap_or(0);
            let up_to_date = cached_mtimes.get(&file_key) == Some(&mtime);
            discovered_files.insert(file_key);
            if !up_to_date {
                files_to_parse.push((provider, file, mtime));
            }
        }
    }

    let _ = cache.mark_preserved(&discovered_files);
    if cache
        .preserved_stats()
        .is_ok_and(|s| s.unfrozen_preserved_entries > 0)
    {
        if let Ok(engine) = crate::cost::PricingEngine::load(true) {
            if engine.has_prices() {
                let _ = cache.freeze_preserved_costs(&engine);
            }
        }
    }

    if files_to_parse.is_empty() {
        return Ok(false);
    }

    let parsed_results: Vec<_> = files_to_parse
        .par_iter()
        .map(|(provider, file, mtime)| match provider.parse_file(file) {
            Ok(entries) => Ok((
                provider.name(),
                file.as_path(),
                *mtime,
                dedup::deduplicate(entries),
            )),
            Err(e) => Err(format!("failed to parse {}: {e}", file.display())),
        })
        .collect();

    let mut parsed_files = Vec::new();
    for res in parsed_results {
        match res {
            Ok(item) => parsed_files.push(item),
            Err(msg) => warn(event_tx, msg),
        }
    }

    if parsed_files.is_empty() {
        return Ok(false);
    }

    cache.write_file_entries(&parsed_files)?;
    Ok(true)
}
