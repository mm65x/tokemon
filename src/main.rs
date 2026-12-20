// Pedantic lint suppressions — see lib.rs for rationale.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::missing_errors_doc,
    clippy::must_use_candidate,
    clippy::struct_excessive_bools,
    clippy::struct_field_names,
    clippy::doc_markdown
)]

use std::io::Write as _;
use std::path::Path;

use chrono::{Datelike, Duration, NaiveDate, Utc};
use clap::{CommandFactory, Parser};

mod archive;
mod cache;
mod cli;
mod config;
mod cost;
mod csv_util;
mod currency;
mod dedup;
mod display;
mod doctor;
mod error;
mod estimate;
mod mcp;
mod pacemaker;
mod paths;
mod pipeline;
mod quota;
mod reconcile;
mod render;
mod rollup;
mod source;
mod tail;
mod timestamp;
mod tray;
mod tui;
mod types;
mod update;

use cache::Cache;
use cli::{
    Cli, CliOutputFormat, Commands, ConfigCommands, EstimateArgs, Frequency, McpCommands,
    OutputFormat, QuotaCommands, ReconcileArgs, SourceCommands,
};
use config::{Config, TimezoneMode};
use pipeline::load_and_price;
use source::{Source, SourceSet};
use types::{
    DiscoverReport, PeriodSummary, Report, SessionReport, StatusCapabilities, StatusReport,
    StatusScope,
};

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match &cli.command {
        Commands::Completions { shell } => {
            cmd_completions(*shell);
            return Ok(());
        }
        Commands::Init => return cmd_init(),
        Commands::Config {
            command: Some(ConfigCommands::Path),
        } => return cmd_config_path(cli.json),
        _ => {}
    }
    let mut config = Config::load();
    init_display_currency(&cli, &config)?;

    match &cli.command {
        Commands::Report {
            last,
            top,
            hide_zero,
            md,
            toon,
        } => cmd_report(&cli, &config, last.as_deref(), *top, *hide_zero, *md, *toon),
        Commands::Status {
            burn_rate,
            format,
            exit_code,
            write_state,
        } => cmd_status(
            &cli,
            &config,
            *burn_rate,
            format.as_deref(),
            *exit_code,
            write_state.as_deref(),
        ),
        Commands::Discover => {
            cmd_discover(cli.json);
            Ok(())
        }
        Commands::Doctor => cmd_doctor(&cli, &config),
        Commands::Init => cmd_init(),
        Commands::Source { command } => cmd_source(command, &config),
        Commands::Config { command } => match command {
            Some(sub) => cmd_config(&cli, &mut config, sub),
            None => tui::run_config(&config, cli.offline || config.offline),
        },
        Commands::Completions { shell } => {
            cmd_completions(*shell);
            Ok(())
        }
        Commands::Budget => cmd_budget(&cli, &config),
        Commands::Quota { command } => cmd_quota(&cli, &config, command.as_ref()),
        Commands::Sessions { top } => cmd_sessions(&cli, &config, *top),
        Commands::Prune { before } => cmd_prune(*before),
        Commands::Export { output } => cmd_export(&cli, &config, output.as_deref()),
        Commands::Import { input, dry_run } => cmd_import(&cli, &config, input, *dry_run),
        Commands::Mcp {
            command,
            no_watch,
            watch_interval,
        } => match command {
            Some(McpCommands::Config { client }) => mcp::print_client_config(client, cli.json),
            None => mcp::run(&cli, &config, !*no_watch, *watch_interval),
        },
        Commands::Update {
            check,
            version,
            prerelease,
            force,
            allow_unverified,
        } => update::run(&update::UpdateOptions {
            check: *check,
            version: version.clone(),
            prerelease: *prerelease,
            force: *force,
            allow_unverified: *allow_unverified,
            json: cli.json,
            offline: cli.offline || config.offline,
        }),
        Commands::Top {
            view,
            interval,
            sample,
        } => {
            let (effective_config, tick, offline) =
                resolve_top_config(&cli, &config, *interval, *sample);
            tui::run(&effective_config, view, tick, offline, *sample)
        }
        cmd @ Commands::Tray { .. } => cmd_tray(&cli, &config, cmd),
        Commands::Tail(args) => tail::run(&cli, &config, args),
        Commands::Estimate(args) => cmd_estimate(&cli, &config, args),
        Commands::Reconcile(args) => cmd_reconcile(&cli, &config, args),
    }
}

fn cmd_tray(cli: &Cli, config: &Config, cmd: &Commands) -> anyhow::Result<()> {
    let Commands::Tray {
        scope,
        metric,
        style,
        interval,
        no_notifications,
        once,
        waybar,
        install_autostart,
        uninstall_autostart,
        detach,
    } = cmd
    else {
        unreachable!();
    };
    tray::run(
        cli,
        config,
        &tray::TrayOptions {
            scope: *scope,
            metric: *metric,
            style: *style,
            interval: *interval,
            no_notifications: *no_notifications,
            once: *once,
            waybar: *waybar,
            install_autostart: *install_autostart,
            uninstall_autostart: *uninstall_autostart,
            detach: *detach,
        },
    )
}

fn cmd_discover(as_json: bool) {
    let registry = SourceSet::new();

    let info: Vec<crate::types::ProviderInfo> = registry
        .all()
        .iter()
        .map(|p| {
            let files = p.discover_files();
            let file_count = files.len();
            let available = file_count > 0;
            let data_dir = p.data_dir().display().to_string();
            crate::types::ProviderInfo {
                name: p.name().to_string(),
                display_name: p.display_name().to_string(),
                available,
                data_dir,
                file_count,
            }
        })
        .collect();

    if as_json {
        let total_providers = info.len();
        let detected_count = info.iter().filter(|p| p.available).count();
        render::print_discover_json(&DiscoverReport {
            providers: info,
            total_providers,
            detected_count,
        });
    } else {
        render::print_discover(&info);
    }
}

fn cmd_doctor(cli: &Cli, config: &Config) -> anyhow::Result<()> {
    let opts = pipeline::PipelineOptions::from_cli_config(cli, config);
    let report = doctor::build_report(&opts, config.timezone)?;
    if cli.json {
        render::print_doctor_json(&report);
    } else {
        println!("{}", doctor::format_doctor_text(&report));
    }
    Ok(())
}

fn cmd_quota(cli: &Cli, config: &Config, command: Option<&QuotaCommands>) -> anyhow::Result<()> {
    match command {
        None => {
            let report = quota::collect(quota::CollectOptions {
                include_antigravity: !(cli.offline || config.offline),
            });
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", quota::format_text(&report, Utc::now()));
            }
            Ok(())
        }
        Some(
            QuotaCommands::Status
            | QuotaCommands::Login {
                status: true,
                provider: None,
                ..
            },
        ) => {
            let statuses = quota::auth_statuses();
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&statuses)?);
            } else {
                print!("{}", quota::format_auth_statuses(&statuses));
            }
            Ok(())
        }
        Some(QuotaCommands::Login {
            provider,
            no_browser,
            status,
        }) => {
            let target = provider
                .as_deref()
                .map(str::parse::<quota::QuotaAuthProvider>)
                .transpose()
                .map_err(anyhow::Error::msg)?;
            if *status {
                let statuses: Vec<_> = quota::auth_statuses()
                    .into_iter()
                    .filter(|s| target.is_none_or(|t| s.provider == t))
                    .collect();
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&statuses)?);
                } else {
                    print!("{}", quota::format_auth_statuses(&statuses));
                }
                return Ok(());
            }
            if cli.offline || config.offline {
                anyhow::bail!("Cannot run `tokemon quota login` while --offline is enabled");
            }
            quota::run_login(target, *no_browser)
        }
    }
}

fn cmd_init() -> anyhow::Result<()> {
    let path = Config::write_default()?;
    println!("Config written to: {}", path.display());
    println!("Edit this file to customize default behavior.");
    Ok(())
}

fn cmd_source(command: &SourceCommands, config: &Config) -> anyhow::Result<()> {
    match command {
        SourceCommands::Configure => {
            tui::run_source_config(config)?;
            Ok(())
        }
        SourceCommands::Validate { definition } => {
            let source = source::custom::CustomSource::from_file(definition)?;
            let files = source.discover_files();
            println!("Valid custom source: {}", source.display_name());
            println!("Schema version: {}", source.definition().schema_version);
            println!("Discovered files: {}", files.len());
            if let Some(sample) = files.first() {
                let records = source.parse_file(sample)?;
                println!("Preview file: {}", sample.display());
                println!("Parsed records: {}", records.len());
                for record in records.iter().take(5) {
                    println!(
                        "  {} | model={} | input={} | output={} | cache_read={} | cache_write={} | thinking={}",
                        record.timestamp.to_rfc3339(),
                        record.model.as_deref().unwrap_or("unknown"),
                        record.input_tokens,
                        record.output_tokens,
                        record.cache_read_tokens,
                        record.cache_creation_tokens + record.cache_creation_1h_tokens,
                        record.thinking_tokens,
                    );
                }
            } else {
                println!("No matching files found.");
            }
            Ok(())
        }
    }
}

// --- Shared helpers for command handlers ---

/// Compute the start date for a given frequency.
#[must_use]
fn frequency_since(freq: Frequency, tz: TimezoneMode) -> NaiveDate {
    match freq {
        Frequency::Daily => timestamp::today_in(tz),
        Frequency::Weekly => timestamp::start_of_week_in(tz),
        Frequency::Monthly => timestamp::start_of_month_in(tz),
    }
}

fn init_display_currency(cli: &Cli, config: &Config) -> anyhow::Result<()> {
    if let Some(ref raw_currency) = cli.currency {
        currency::parse_currency_code(raw_currency)?;
    }
    if let Some(rate) = cli.fx_rate {
        if !rate.is_finite() || rate <= 0.0 {
            anyhow::bail!("invalid --fx-rate '{rate}': expected a positive finite number");
        }
    }
    if !matches!(cli.command, Commands::Mcp { .. }) {
        let (active_code, active_rate) = resolve_effective_currency(cli, config);
        currency::set_active_from_config(
            Some(active_code),
            active_rate,
            cli.offline || config.offline,
        );
    }
    Ok(())
}

/// Resolve effective display currency code and manual FX rate override from CLI + config.
#[must_use]
fn resolve_effective_currency<'a>(cli: &'a Cli, config: &'a Config) -> (&'a str, Option<f64>) {
    let code = match cli.currency.as_deref() {
        Some(c) if !c.trim().is_empty() => c.trim(),
        _ => config.display_currency.as_str(),
    };
    let rate = match cli.currency.as_deref() {
        Some(c)
            if cli.fx_rate.is_none()
                && !c.trim().is_empty()
                && !c.trim().eq_ignore_ascii_case(&config.display_currency) =>
        {
            None
        }
        _ => cli.fx_rate.or(config.fx_rate),
    };
    (code, rate)
}

/// Resolve effective TUI config, tick interval, and offline mode from CLI + config.
#[must_use]
fn resolve_top_config(
    cli: &Cli,
    config: &Config,
    interval: u64,
    sample: bool,
) -> (Config, u64, bool) {
    let mut effective_config = config.clone();
    let (eff_currency, eff_rate) = resolve_effective_currency(cli, config);
    if let Some(norm) = currency::normalized_code(eff_currency) {
        effective_config.display_currency = norm;
    }
    effective_config.fx_rate = eff_rate;
    if !cli.providers.is_empty() {
        effective_config.providers.clone_from(&cli.providers);
    } else if sample {
        // In `--sample` demo mode, ignore saved `config.providers` so the bundled
        // dataset isn't silently filtered to empty by a user's real provider filter.
        effective_config.providers.clear();
    }
    if cli.no_cost {
        effective_config.no_cost = true;
    }
    if cli.refresh {
        effective_config.refresh = true;
    }
    if cli.reparse {
        effective_config.reparse = true;
    }
    // CLI --interval overrides config, config overrides hardcoded default
    let tick = if interval > 0 {
        interval
    } else {
        effective_config.tick_interval
    };
    let offline = cli.offline || effective_config.offline;
    (effective_config, tick, offline)
}

/// Merge two optional start dates, taking the later of the two.
#[must_use]
fn merge_since(a: Option<NaiveDate>, b: Option<NaiveDate>) -> Option<NaiveDate> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, y) => x.or(y),
    }
}

/// Merge two optional end dates, taking the earlier of the two.
#[must_use]
fn merge_until(a: Option<NaiveDate>, b: Option<NaiveDate>) -> Option<NaiveDate> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

/// Resolve a `--last <SPEC>` preset relative to `today`.
fn resolve_last_spec(
    spec: &str,
    today: NaiveDate,
) -> anyhow::Result<(NaiveDate, Option<NaiveDate>)> {
    let trimmed = spec.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "today" => Ok((today, None)),
        "yesterday" => {
            let y = today.pred_opt().unwrap_or(today);
            Ok((y, Some(y)))
        }
        "week" => {
            let week_start =
                today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
            Ok((week_start, None))
        }
        other => {
            if let Some(num_str) = other.strip_suffix('d') {
                let days: i64 = num_str.parse().map_err(|_| {
                    anyhow::anyhow!(
                        "invalid --last value '{spec}': expected today, yesterday, week, or <N>d (e.g. 7d, 30d)"
                    )
                })?;
                if days < 1 {
                    anyhow::bail!("--last duration must be at least 1d (got '{spec}')");
                }
                let offset = days
                    .checked_sub(1)
                    .and_then(Duration::try_days)
                    .ok_or_else(|| {
                        anyhow::anyhow!("--last duration '{spec}' is out of supported date range")
                    })?;
                let since = today.checked_sub_signed(offset).ok_or_else(|| {
                    anyhow::anyhow!("--last duration '{spec}' is out of supported date range")
                })?;
                Ok((since, None))
            } else {
                anyhow::bail!(
                    "invalid --last value '{spec}': expected today, yesterday, week, or <N>d (e.g. 7d, 30d)"
                )
            }
        }
    }
}

fn filter_report_summaries(
    mut summaries: Vec<PeriodSummary>,
    breakdown: bool,
    hide_zero: bool,
    top: Option<usize>,
) -> (Vec<PeriodSummary>, Option<String>) {
    if hide_zero {
        for summary in &mut summaries {
            summary
                .models
                .retain(|m| m.total_tokens() > 0 || m.cost_usd > 0.0);
            rollup::recompute_summary_totals(summary);
        }
        summaries.retain(|s| {
            let tokens = s.total_input + s.total_output + s.total_cache() + s.total_thinking;
            tokens > 0 || s.total_cost > 0.0
        });
    }

    let mut truncation_note = None;
    if let Some(limit) = top {
        if breakdown {
            let mut omitted_models = 0usize;
            for summary in &mut summaries {
                summary.models.sort_by(|a, b| {
                    b.cost_usd
                        .total_cmp(&a.cost_usd)
                        .then_with(|| b.total_tokens().cmp(&a.total_tokens()))
                        .then_with(|| a.model.cmp(&b.model))
                });
                if summary.models.len() > limit {
                    omitted_models += summary.models.len() - limit;
                    summary.preserve_cache_totals();
                    summary.models.truncate(limit);
                }
            }
            summaries.retain(|s| !s.models.is_empty());
            if omitted_models > 0 {
                truncation_note = Some(format!(
                    "Showing top {limit} model(s) per period ({omitted_models} omitted); period and grand totals include all models."
                ));
            }
        } else {
            summaries.sort_by(|a, b| {
                let a_tokens = a.total_input + a.total_output + a.total_cache() + a.total_thinking;
                let b_tokens = b.total_input + b.total_output + b.total_cache() + b.total_thinking;
                b.total_cost
                    .total_cmp(&a.total_cost)
                    .then_with(|| b_tokens.cmp(&a_tokens))
                    .then_with(|| b.date.cmp(&a.date))
            });
            summaries.truncate(limit);
        }
    }

    (summaries, truncation_note)
}

// --- Command handlers ---

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn cmd_report(
    cli: &Cli,
    config: &Config,
    last: Option<&str>,
    top: Option<usize>,
    hide_zero: bool,
    md: bool,
    toon: bool,
) -> anyhow::Result<()> {
    let freq = cli.frequency(config);
    let output_format = cli.report_output_format(config, md, toon);
    let breakdown = cli.display_mode(config) == cli::DisplayMode::Breakdown;
    let period = match freq {
        Frequency::Daily => "daily",
        Frequency::Weekly => "weekly",
        Frequency::Monthly => "monthly",
    };

    let mut pipeline_opts = pipeline::PipelineOptions::from_cli_config(cli, config);
    if let Some(spec) = last {
        let (preset_since, preset_until) =
            resolve_last_spec(spec, timestamp::today_in(config.timezone))?;
        pipeline_opts.since = merge_since(pipeline_opts.since, Some(preset_since));
        pipeline_opts.until = merge_until(pipeline_opts.until, preset_until);
    }

    let entries = load_and_price(&pipeline_opts, false)?;

    let mut summaries = if entries.is_empty() {
        Vec::new()
    } else {
        match freq {
            Frequency::Weekly => rollup::aggregate_weekly_in(&entries, config.timezone),
            Frequency::Monthly => rollup::aggregate_monthly_in(&entries, config.timezone),
            Frequency::Daily => rollup::aggregate_daily_in(&entries, config.timezone),
        }
    };

    if cli.is_desc(config) {
        summaries.reverse();
    }

    let no_cost = cli.no_cost || config.no_cost;
    let report = build_report(period, summaries, breakdown, hide_zero, top, no_cost);

    if report.summaries.is_empty() {
        match output_format {
            OutputFormat::Json => render::print_json(&report),
            OutputFormat::Csv => {
                if breakdown {
                    render::print_csv_breakdown(&report);
                } else {
                    render::print_csv_compact(&report);
                }
            }
            OutputFormat::Markdown => {
                render::print_markdown(&report, breakdown, &config.columns);
            }
            OutputFormat::Toon => render::print_toon(&report, breakdown),
            OutputFormat::Table => {
                println!("No usage data found.");
                if pipeline_opts.providers.is_empty() {
                    println!("Run `tokemon discover` to see which providers are available.");
                }
            }
        }
        return Ok(());
    }

    match output_format {
        OutputFormat::Json => render::print_json(&report),
        OutputFormat::Csv => {
            if breakdown {
                render::print_csv_breakdown(&report);
            } else {
                render::print_csv_compact(&report);
            }
        }
        OutputFormat::Markdown => render::print_markdown(&report, breakdown, &config.columns),
        OutputFormat::Toon => render::print_toon(&report, breakdown),
        OutputFormat::Table => render::print_table(&report, breakdown, &config.columns),
    }

    Ok(())
}

fn build_report(
    period: &str,
    summaries: Vec<PeriodSummary>,
    breakdown: bool,
    hide_zero: bool,
    top: Option<usize>,
    no_cost: bool,
) -> Report {
    // Apply hide_zero and (for compact mode) --top before collecting providers/unpriced metadata,
    // then apply breakdown --top model truncation without rewriting period/grand totals.
    let (pre_trunc, _) = filter_report_summaries(
        summaries,
        breakdown,
        hide_zero,
        if breakdown { None } else { top },
    );

    if pre_trunc.is_empty() {
        return Report {
            period: period.to_string(),
            generated_at: Utc::now(),
            providers_found: Vec::new(),
            summaries: Vec::new(),
            total_cost: 0.0,
            total_tokens: 0,
            unpriced_requests: 0,
            unpriced_models: Vec::new(),
            priced_coverage_pct: None,
            truncation_note: None,
        };
    }

    let providers_found: Vec<String> = pre_trunc
        .iter()
        .flat_map(|s| s.models.iter().map(|m| m.provider.clone()))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();

    let (mut unpriced_requests, mut unpriced_models, mut priced_coverage_pct) =
        rollup::summarize_unpriced(&pre_trunc);

    let (mut summaries, truncation_note) = if breakdown && top.is_some() {
        filter_report_summaries(pre_trunc, true, false, top)
    } else {
        (pre_trunc, None)
    };

    if summaries.is_empty() {
        return Report {
            period: period.to_string(),
            generated_at: Utc::now(),
            providers_found: Vec::new(),
            summaries: Vec::new(),
            total_cost: 0.0,
            total_tokens: 0,
            unpriced_requests: 0,
            unpriced_models: Vec::new(),
            priced_coverage_pct: None,
            truncation_note: None,
        };
    }

    let total_cost: f64 = summaries.iter().map(|s| s.total_cost).sum();
    let total_tokens: u64 = summaries
        .iter()
        .map(|s| s.total_input + s.total_output + s.total_cache() + s.total_thinking)
        .sum();
    if no_cost {
        rollup::clear_unpriced_counts(&mut summaries);
        unpriced_requests = 0;
        unpriced_models.clear();
        priced_coverage_pct = None;
    }

    Report {
        period: period.to_string(),
        generated_at: Utc::now(),
        providers_found,
        summaries,
        total_cost,
        total_tokens,
        unpriced_requests,
        unpriced_models,
        priced_coverage_pct,
        truncation_note,
    }
}

struct StatusTemplateVars {
    cost: String,
    tokens: String,
    providers: String,
    period: String,
    budget: String,
    burn: String,
    cache: String,
}

fn format_status_template(template: &str, vars: &StatusTemplateVars) -> String {
    template
        .replace("{cost}", &vars.cost)
        .replace("{tokens}", &vars.tokens)
        .replace("{providers}", &vars.providers)
        .replace("{period}", &vars.period)
        .replace("{budget}", &vars.budget)
        .replace("{burn}", &vars.burn)
        .replace("{cache}", &vars.cache)
}

fn status_cache_warmth_with_pricing(
    entries: &[types::Record],
    pricing: Option<&cost::PricingEngine>,
    no_cost: bool,
) -> Option<pacemaker::CacheWarmth> {
    let now = Utc::now();
    let cutoff = now - Duration::hours(1);
    let any_warm_candidate = entries.iter().any(|r| {
        r.timestamp >= cutoff
            && (r.cache_read_tokens > 0
                || r.cache_creation_tokens > 0
                || r.cache_creation_1h_tokens > 0)
    });
    if !any_warm_candidate {
        return None;
    }
    pacemaker::compute_cache_warmth_refs_at(entries.iter(), pricing, no_cost, now)
}

#[must_use]
fn compute_status_exit_code(is_empty: bool, budget: Option<&pacemaker::BudgetStatus>) -> i32 {
    if let Some(status) = budget {
        let max_ratio = [status.daily, status.weekly, status.monthly]
            .into_iter()
            .flatten()
            .filter(|bp| bp.limit > 0.0)
            .map(|bp| bp.spent / bp.limit)
            .fold(0.0_f64, f64::max);
        if max_ratio >= 1.0 {
            return 11;
        }
        if max_ratio >= 0.8 {
            return 10;
        }
    }
    if is_empty {
        return 20;
    }
    0
}

#[must_use]
fn budget_window_since(budget: &config::BudgetConfig, tz: TimezoneMode) -> Option<NaiveDate> {
    let mut bound: Option<NaiveDate> = None;
    if budget.daily.is_some() {
        let d = timestamp::today_in(tz);
        bound = Some(bound.map_or(d, |b| b.min(d)));
    }
    if budget.weekly.is_some() {
        let d = timestamp::start_of_week_in(tz);
        bound = Some(bound.map_or(d, |b| b.min(d)));
    }
    if budget.monthly.is_some() {
        let d = timestamp::start_of_month_in(tz);
        bound = Some(bound.map_or(d, |b| b.min(d)));
    }
    bound
}

/// Compute `(load_since, load_until)` for status commands so budget evaluation
/// and live burn-rate windows are never truncated by display `--since`/`--until`.
#[must_use]
fn resolve_status_load_bounds(
    display_since: Option<NaiveDate>,
    display_until: Option<NaiveDate>,
    budget_since: Option<NaiveDate>,
    want_live: bool,
    today: NaiveDate,
) -> (Option<NaiveDate>, Option<NaiveDate>) {
    let base_since = match (display_since, budget_since) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let load_since = if want_live {
        let yesterday = today.pred_opt().unwrap_or(today);
        base_since
            .and_then(|d| d.pred_opt())
            .or(base_since)
            .map(|d| d.min(yesterday))
    } else {
        base_since
    };
    let load_until = if budget_since.is_some() || want_live {
        None
    } else {
        display_until
    };
    (load_since, load_until)
}

fn load_pricing_for_status(
    no_cost: bool,
    offline: bool,
    warn_on_err: bool,
) -> Option<cost::PricingEngine> {
    if no_cost {
        return None;
    }
    match cost::PricingEngine::load(offline) {
        Ok(engine) => Some(engine),
        Err(e) => {
            if warn_on_err {
                eprintln!("[tokemon] Warning: pricing unavailable: {e}");
            }
            None
        }
    }
}

fn write_status_state_atomic(path: &Path, status: &StatusReport) -> anyhow::Result<()> {
    let mut payload = serde_json::to_string_pretty(status)?;
    payload.push('\n');
    paths::write_file_atomic_private(path, payload.as_bytes(), false)?;
    Ok(())
}

fn build_status_report(
    freq: Frequency,
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
    entries: &[&types::Record],
    pricing_available: bool,
    no_cost: bool,
    tz: TimezoneMode,
) -> StatusReport {
    let mut summaries = match freq {
        Frequency::Weekly => rollup::aggregate_weekly_refs_in(entries, tz),
        Frequency::Monthly => rollup::aggregate_monthly_refs_in(entries, tz),
        Frequency::Daily => rollup::aggregate_daily_refs_in(entries, tz),
    };
    summaries.sort_unstable_by_key(|summary| summary.date);

    let providers: Vec<String> = entries
        .iter()
        .map(|entry| entry.provider.to_string())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let total_cost = summaries.iter().map(|summary| summary.total_cost).sum();
    let total_tokens = entries.iter().map(|e| e.total_tokens()).sum();
    let total_requests = summaries.iter().map(|summary| summary.total_requests).sum();
    let (mut unpriced_requests, mut unpriced_models, mut priced_coverage_pct) =
        rollup::summarize_unpriced(&summaries);
    if no_cost {
        rollup::clear_unpriced_counts(&mut summaries);
        unpriced_requests = 0;
        unpriced_models.clear();
        priced_coverage_pct = None;
    }

    StatusReport {
        schema_version: 1,
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        generated_at: Utc::now(),
        state: if entries.is_empty() {
            "empty".to_string()
        } else {
            "populated".to_string()
        },
        scope: StatusScope {
            frequency: frequency_label(freq).to_string(),
            since,
            until,
        },
        providers,
        summaries,
        total_cost,
        total_tokens,
        total_requests,
        capabilities: StatusCapabilities {
            cost: pricing_available,
            date_filters: true,
            provider_filters: true,
            periodic_summaries: true,
            session_view: true,
        },
        unpriced_requests,
        unpriced_models,
        priced_coverage_pct,
        cache_warmth: None,
    }
}

fn cmd_status(
    cli: &Cli,
    config: &Config,
    show_burn_rate: bool,
    format_tpl: Option<&str>,
    exit_code: bool,
    write_state: Option<&Path>,
) -> anyhow::Result<()> {
    if cli.json {
        cmd_status_json(cli, config, exit_code, write_state)
    } else {
        cmd_status_line(
            cli,
            config,
            show_burn_rate,
            format_tpl,
            exit_code,
            write_state,
        )
    }
}

fn cmd_status_json(
    cli: &Cli,
    config: &Config,
    exit_code: bool,
    write_state: Option<&Path>,
) -> anyhow::Result<()> {
    let freq = cli.frequency(config);
    let today = timestamp::today_in(config.timezone);
    let budget_since = exit_code
        .then(|| budget_window_since(&config.budget, config.timezone))
        .flatten();
    let (load_since, load_until) =
        resolve_status_load_bounds(cli.since, cli.until, budget_since, true, today);

    let no_cost = cli.no_cost || config.no_cost;
    let offline = cli.offline || config.offline;
    let pricing = load_pricing_for_status(no_cost, offline, true);
    let opts = pipeline::PipelineOptions {
        since: load_since,
        until: load_until,
        ..pipeline::PipelineOptions::from_cli_config(cli, config)
    };
    let pipeline::LoadedEntries {
        entries,
        pricing_available,
        ..
    } = pipeline::load_with_pricing(&opts, pricing.as_ref())?;

    let scoped_entries: Vec<&types::Record> = entries
        .iter()
        .filter(|e| {
            let d = timestamp::date_for(e.timestamp, config.timezone);
            cli.since.is_none_or(|s| d >= s) && cli.until.is_none_or(|u| d <= u)
        })
        .collect();

    let cache_warmth = status_cache_warmth_with_pricing(&entries, pricing.as_ref(), no_cost);

    let mut status = build_status_report(
        freq,
        cli.since,
        cli.until,
        &scoped_entries,
        pricing_available,
        no_cost,
        config.timezone,
    );
    status.cache_warmth = cache_warmth;

    if let Some(path) = write_state {
        write_status_state_atomic(path, &status)?;
    }

    render::print_status_json(&status);

    if exit_code {
        let budget_status = budget_since
            .is_some()
            .then(|| pacemaker::evaluate_in(&entries, &config.budget, config.timezone));
        let code = compute_status_exit_code(scoped_entries.is_empty(), budget_status.as_ref());
        if code != 0 {
            let _ = std::io::stdout().flush();
            std::process::exit(code);
        }
    }
    Ok(())
}

fn status_cost_scale(freq: Frequency, budget: &config::BudgetConfig) -> render::CostScale {
    match freq {
        Frequency::Daily => render::CostScale::Daily {
            budget: budget.daily,
        },
        Frequency::Weekly => render::CostScale::Weekly {
            budget: budget.weekly,
        },
        Frequency::Monthly => render::CostScale::Monthly {
            budget: budget.monthly,
        },
    }
}

#[allow(clippy::too_many_lines)]
fn cmd_status_line(
    cli: &Cli,
    config: &Config,
    show_burn_rate: bool,
    format_tpl: Option<&str>,
    exit_code: bool,
    write_state: Option<&Path>,
) -> anyhow::Result<()> {
    let freq = cli.frequency(config);
    let today = timestamp::today_in(config.timezone);
    let since = frequency_since(freq, config.timezone);
    let effective_since = merge_since(cli.since, Some(since));
    let budget_since = budget_window_since(&config.budget, config.timezone);
    let has_budget = budget_since.is_some();
    let no_cost = cli.no_cost || config.no_cost;
    let want_burn = show_burn_rate || format_tpl.is_some_and(|tpl| tpl.contains("{burn}"));
    let want_cache = show_burn_rate || format_tpl.is_some_and(|tpl| tpl.contains("{cache}"));
    let want_live = want_burn || want_cache || write_state.is_some();
    let (load_since, load_until) =
        resolve_status_load_bounds(effective_since, cli.until, budget_since, want_live, today);
    let pricing = load_pricing_for_status(no_cost, true, false);
    let opts = pipeline::PipelineOptions {
        since: load_since,
        until: load_until,
        ..pipeline::PipelineOptions::from_cli_config(cli, config)
    };
    let loaded = pipeline::load_with_pricing(&opts, pricing.as_ref())?;
    let entries = loaded.entries;
    let period_label = match freq {
        Frequency::Daily => "today",
        Frequency::Weekly => "this week",
        Frequency::Monthly => "this month",
    };

    let scoped_entries: Vec<&types::Record> = entries
        .iter()
        .filter(|e| {
            let d = timestamp::date_for(e.timestamp, config.timezone);
            effective_since.is_none_or(|s| d >= s) && cli.until.is_none_or(|u| d <= u)
        })
        .collect();

    let cache_warmth = (want_cache || write_state.is_some())
        .then(|| status_cache_warmth_with_pricing(&entries, pricing.as_ref(), no_cost))
        .flatten();
    if let Some(path) = write_state {
        let mut state_report = build_status_report(
            freq,
            effective_since,
            cli.until,
            &scoped_entries,
            loaded.pricing_available,
            no_cost,
            config.timezone,
        );
        state_report.cache_warmth.clone_from(&cache_warmth);
        write_status_state_atomic(path, &state_report)?;
    }

    let mut providers_seen = std::collections::HashSet::new();
    let (total_cost, total_tokens, unpriced_requests) =
        scoped_entries
            .iter()
            .fold((0.0f64, 0u64, 0u64), |(cost, tokens, unpriced), e| {
                providers_seen.insert(&*e.provider);
                let add_unpriced = u64::from(!no_cost && e.cost_usd.is_none());
                (
                    cost + e.cost_usd.unwrap_or(0.0),
                    tokens + e.total_tokens(),
                    unpriced + add_unpriced,
                )
            });
    let provider_count = providers_seen.len();

    let budget_eval =
        has_budget.then(|| pacemaker::evaluate_in(&entries, &config.budget, config.timezone));
    let budget_str = budget_eval.as_ref().and_then(|status| match freq {
        Frequency::Daily => status.daily.map(|b| format_budget_short(b.spent, b.limit)),
        Frequency::Weekly => status.weekly.map(|b| format_budget_short(b.spent, b.limit)),
        Frequency::Monthly => status
            .monthly
            .map(|b| format_budget_short(b.spent, b.limit)),
    });

    let burn_suffix =
        want_burn.then(|| pacemaker::format_burn_rate(&pacemaker::compute_burn_rate(&entries)));
    let cache_suffix = want_cache
        .then(|| cache_warmth.as_ref().map(pacemaker::format_cache_warmth))
        .flatten();

    if let Some(tpl) = format_tpl {
        let cost_str = if unpriced_requests > 0 && total_cost == 0.0 {
            "—".to_string()
        } else {
            render::format_cost(total_cost)
        };
        let rendered = format_status_template(
            tpl,
            &StatusTemplateVars {
                cost: cost_str,
                tokens: render::format_tokens_short(total_tokens),
                providers: format_provider_count(provider_count),
                period: period_label.to_string(),
                budget: budget_str.unwrap_or_default(),
                burn: burn_suffix.unwrap_or_default(),
                cache: cache_suffix.unwrap_or_default(),
            },
        );
        println!("{rendered}");
    } else {
        let cost_scale = status_cost_scale(freq, &config.budget);
        let use_color = render::use_color();

        if budget_str.is_none() && burn_suffix.is_none() && cache_suffix.is_none() {
            render::print_statusline(
                total_cost,
                unpriced_requests,
                total_tokens,
                provider_count,
                period_label,
                cost_scale,
                use_color,
            );
        } else {
            let cost_display = if unpriced_requests > 0 && total_cost == 0.0 {
                render::helpers::dim("—", use_color)
            } else {
                render::format_cost_styled_for(total_cost, cost_scale, use_color)
            };
            let mut line = format!(
                "{} | {} | {} | {}",
                cost_display,
                render::format_tokens_short(total_tokens),
                format_provider_count(provider_count),
                period_label,
            );
            if let Some(bs) = budget_str {
                line.push_str(" | ");
                line.push_str(&bs);
            }
            if let Some(br) = burn_suffix {
                line.push_str(" | ");
                line.push_str(&br);
            }
            if let Some(cs) = cache_suffix {
                line.push_str(" | ");
                line.push_str(&cs);
            }
            println!("{line}");
        }
    }

    if exit_code {
        let code = compute_status_exit_code(scoped_entries.is_empty(), budget_eval.as_ref());
        if code != 0 {
            let _ = std::io::stdout().flush();
            std::process::exit(code);
        }
    }

    Ok(())
}

fn cmd_budget(cli: &Cli, config: &Config) -> anyhow::Result<()> {
    let entries = load_and_price(
        &pipeline::PipelineOptions::from_cli_config(cli, config),
        false,
    )?;
    let status = pacemaker::evaluate_in(&entries, &config.budget, config.timezone);
    render::print_budget(&status);
    Ok(())
}

fn cmd_sessions(cli: &Cli, config: &Config, top: usize) -> anyhow::Result<()> {
    let output_format = cli.output_format(config);
    let entries = load_and_price(
        &pipeline::PipelineOptions::from_cli_config(cli, config),
        false,
    )?;

    if entries.is_empty() {
        let empty_report = SessionReport {
            generated_at: Utc::now(),
            sessions: Vec::new(),
            total_cost: 0.0,
            total_tokens: 0,
        };
        match output_format {
            OutputFormat::Json => render::print_sessions_json(&empty_report),
            OutputFormat::Csv => render::print_csv_sessions(&empty_report),
            OutputFormat::Table | OutputFormat::Markdown | OutputFormat::Toon => {
                println!("No usage data found.");
            }
        }
        return Ok(());
    }

    let mut sessions = rollup::aggregate_by_session_in(&entries, config.timezone);
    sessions.truncate(top);

    let total_cost: f64 = sessions.iter().map(|s| s.cost).sum();
    let total_tokens: u64 = sessions.iter().map(|s| s.total_tokens).sum();

    let report = SessionReport {
        generated_at: Utc::now(),
        sessions,
        total_cost,
        total_tokens,
    };

    match output_format {
        OutputFormat::Json => render::print_sessions_json(&report),
        OutputFormat::Csv => render::print_csv_sessions(&report),
        OutputFormat::Table | OutputFormat::Markdown | OutputFormat::Toon => {
            render::print_sessions_table(&report);
        }
    }

    Ok(())
}

fn cmd_prune(before: NaiveDate) -> anyhow::Result<()> {
    let cache = Cache::open()?;
    let deleted = cache.prune_before(before)?;
    println!("Pruned {deleted} preserved entries with timestamps before {before}.");
    Ok(())
}

fn cmd_export(cli: &Cli, config: &Config, output: Option<&Path>) -> anyhow::Result<()> {
    let opts = pipeline::PipelineOptions::from_cli_config(cli, config);
    let loaded = pipeline::load_and_price_with_status(&opts, cli.offline || config.offline)?;
    if let Some(path) = output {
        let envelope = archive::write_archive(path, loaded.entries)?;
        if cli.json {
            let summary = serde_json::json!({
                "output": path.display().to_string(),
                "schema_version": envelope.schema_version,
                "entry_count": envelope.entry_count,
                "sha256": envelope.sha256,
            });
            println!("{}", serde_json::to_string_pretty(&summary)?);
        } else {
            println!(
                "Exported {} entries to {} (sha256: {}).",
                envelope.entry_count,
                path.display(),
                envelope.sha256
            );
        }
    } else {
        let envelope = archive::build_envelope(loaded.entries)?;
        println!("{}", serde_json::to_string_pretty(&envelope)?);
    }
    Ok(())
}

fn cmd_import(cli: &Cli, config: &Config, input: &Path, dry_run: bool) -> anyhow::Result<()> {
    let envelope = archive::read_archive(input)?;
    let filtered = archive::filter_entries(
        envelope.entries,
        cli.since,
        cli.until,
        &cli.providers,
        config.timezone,
    );

    let result = if dry_run {
        let cache_path = Cache::cache_file_path();
        if cache_path.is_file() {
            let cache = Cache::open_read_only_path(&cache_path, std::time::Duration::from_secs(5))?;
            cache.preview_import_preserved(&filtered)?
        } else {
            let mut empty = std::collections::HashMap::new();
            let (to_insert, skipped_duplicates) =
                Cache::plan_import_entries_against(&mut empty, &filtered);
            cache::ImportResult {
                total: filtered.len(),
                imported: to_insert.len(),
                skipped_duplicates,
            }
        }
    } else {
        let cache = Cache::open()?;
        let name = input
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("archive.json");
        let sha_prefix = &envelope.sha256[..envelope.sha256.len().min(12)];
        let source_tag = format!("archive:{name}:{sha_prefix}");
        let res = cache.import_preserved_entries(&source_tag, &filtered)?;
        if res.imported > 0 && !cli.no_cost && !config.no_cost {
            if let Ok(engine) = cost::PricingEngine::load(true) {
                if engine.has_prices() {
                    if let Err(e) = cache.freeze_preserved_costs(&engine) {
                        eprintln!("[tokemon] Warning: failed to freeze preserved costs: {e}");
                    }
                }
            }
        }
        res
    };

    if cli.json {
        let report = serde_json::json!({
            "input": input.display().to_string(),
            "dry_run": dry_run,
            "archive_entry_count": envelope.entry_count,
            "sha256": envelope.sha256,
            "total": result.total,
            "imported": result.imported,
            "skipped_duplicates": result.skipped_duplicates,
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if dry_run {
        println!(
            "[dry-run] Would import {} of {} entries from {} ({} duplicates skipped).",
            result.imported,
            result.total,
            input.display(),
            result.skipped_duplicates
        );
    } else {
        println!(
            "Imported {} of {} entries from {} ({} duplicates skipped).",
            result.imported,
            result.total,
            input.display(),
            result.skipped_duplicates
        );
    }
    Ok(())
}

fn cmd_config_path(json: bool) -> anyhow::Result<()> {
    let path = Config::config_path();
    if json {
        let out = serde_json::json!({ "path": path.display().to_string() });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("{}", path.display());
    }
    Ok(())
}

fn cmd_config(cli: &Cli, config: &mut Config, command: &ConfigCommands) -> anyhow::Result<()> {
    match command {
        ConfigCommands::Path => cmd_config_path(cli.json)?,
        ConfigCommands::Get { key } => {
            let value = config.get_key(key)?;
            if cli.json {
                let out = serde_json::json!({ "key": key.trim(), "value": value });
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!("{value}");
            }
        }
        ConfigCommands::Set { key, value } => {
            let canonical = config.set_key(key, value)?;
            if cli.json {
                let out = serde_json::json!({
                    "key": key.trim(),
                    "value": canonical,
                    "path": Config::config_path().display().to_string(),
                });
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!("{} = {canonical}", key.trim());
            }
        }
        ConfigCommands::List => {
            let entries = config.list_entries();
            if cli.json {
                let map: std::collections::BTreeMap<_, _> = entries.into_iter().collect();
                println!("{}", serde_json::to_string_pretty(&map)?);
            } else {
                for (k, v) in entries {
                    println!("{k} = {v}");
                }
            }
        }
    }
    Ok(())
}

fn cmd_completions(shell: clap_complete::Shell) {
    let mut cmd = Cli::command();
    clap_complete::generate(shell, &mut cmd, "tokemon", &mut std::io::stdout());
    let _ = std::io::stdout().flush();
}

#[must_use]
fn resolve_cli_output_format(
    cli: &Cli,
    config: &Config,
    explicit: Option<CliOutputFormat>,
) -> OutputFormat {
    match explicit {
        Some(CliOutputFormat::Table) => OutputFormat::Table,
        Some(CliOutputFormat::Json) => OutputFormat::Json,
        Some(CliOutputFormat::Markdown) => OutputFormat::Markdown,
        None => {
            if cli.json || config.default_format.eq_ignore_ascii_case("json") {
                OutputFormat::Json
            } else {
                OutputFormat::Table
            }
        }
    }
}

fn cmd_estimate(cli: &Cli, config: &Config, args: &EstimateArgs) -> anyhow::Result<()> {
    use std::io::{IsTerminal as _, Read as _};

    let wants_stdin_via_path = args
        .paths
        .iter()
        .any(|p| p.as_os_str() == "-" && !p.exists());
    let wants_stdin_via_prompt = args.prompt.as_deref() == Some("-");
    let has_non_dash_paths = args
        .paths
        .iter()
        .any(|p| p.as_os_str() != "-" || p.exists());
    let wants_piped_stdin =
        !has_non_dash_paths && args.prompt.is_none() && !std::io::stdin().is_terminal();

    let stdin_text = if wants_stdin_via_path || wants_stdin_via_prompt || wants_piped_stdin {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        if wants_stdin_via_path || wants_stdin_via_prompt || !buf.is_empty() {
            Some(buf)
        } else {
            None
        }
    } else {
        None
    };

    let opts = estimate::EstimateOptions {
        paths: args.paths.clone(),
        prompt: args.prompt.clone(),
        stdin_text,
        model: args.model.clone(),
        turns: args.turns,
        output_tokens: args.output_tokens,
        cached_ratio: args.cached_ratio,
        no_instructions: args.no_instructions,
        no_cost: cli.no_cost || config.no_cost,
        offline: cli.offline || config.offline,
    };
    let report = estimate::build_estimate(&opts)?;
    let format = resolve_cli_output_format(cli, config, args.format);
    estimate::print_estimate(&report, format);
    Ok(())
}

fn resolve_reconcile_providers(
    explicit_schema: Option<reconcile::CsvProvider>,
    cli_providers: &[String],
    explicit_clients: &[String],
    config_providers: &[String],
) -> anyhow::Result<(reconcile::CsvProvider, Vec<String>)> {
    let mut local_providers = explicit_clients.to_vec();
    if let Some(schema) = explicit_schema {
        local_providers.extend(cli_providers.iter().cloned());
        if local_providers.is_empty() {
            local_providers.extend(config_providers.iter().cloned());
        }
        return Ok((schema, local_providers));
    }

    let mut detected_schema: Option<reconcile::CsvProvider> = None;
    for raw in cli_providers {
        if let Some(kind) = reconcile::CsvProvider::from_keyword(raw) {
            if let Some(prev) = detected_schema {
                if prev != kind {
                    anyhow::bail!(
                        "conflicting CSV provider formats specified: '{prev}' and '{kind}'"
                    );
                }
            }
            detected_schema = Some(kind);
            if kind == reconcile::CsvProvider::Cursor
                && !local_providers.iter().any(|p| p == "cursor")
            {
                local_providers.push("cursor".to_string());
            }
        } else {
            local_providers.push(raw.clone());
        }
    }

    if local_providers.is_empty() && detected_schema.is_none() {
        local_providers.extend(config_providers.iter().cloned());
    }

    Ok((
        detected_schema.unwrap_or(reconcile::CsvProvider::Auto),
        local_providers,
    ))
}

fn cmd_reconcile(cli: &Cli, config: &Config, args: &ReconcileArgs) -> anyhow::Result<()> {
    let csv_path = args
        .csv_path
        .as_ref()
        .or(args.file.as_ref())
        .ok_or_else(|| {
            anyhow::anyhow!("missing billing CSV path: pass <CSV_PATH> or --file <PATH>")
        })?;
    let (csv_provider, local_providers) = resolve_reconcile_providers(
        args.schema,
        &cli.providers,
        &args.clients,
        &config.providers,
    )?;

    let opts = reconcile::ReconcileOptions {
        csv_path: csv_path.clone(),
        provider: csv_provider,
        local_providers,
        since: cli.since,
        until: cli.until,
        no_cost: cli.no_cost || config.no_cost,
        offline: cli.offline || config.offline,
        refresh: cli.refresh || config.refresh,
        reparse: cli.reparse || config.reparse,
        timezone: config.timezone,
    };
    let report = reconcile::run_reconcile(&opts)?;
    let format = resolve_cli_output_format(cli, config, args.format);
    reconcile::print_reconcile(&report, format);
    Ok(())
}

// --- Formatting helpers ---

fn format_budget_short(spent: f64, limit: f64) -> String {
    let pct = if limit > 0.0 {
        spent / limit * 100.0
    } else {
        0.0
    };
    if limit > 0.0 && spent >= limit {
        format!("OVER {} limit", currency::format_whole_active(limit))
    } else {
        format!("{pct:.0}%")
    }
}

fn format_provider_count(count: usize) -> String {
    if count == 1 {
        "1 provider".to_string()
    } else {
        format!("{count} providers")
    }
}

fn frequency_label(freq: Frequency) -> &'static str {
    match freq {
        Frequency::Daily => "daily",
        Frequency::Weekly => "weekly",
        Frequency::Monthly => "monthly",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_top_config_forwards_global_cli_flags() {
        let mut config = Config::default();
        config.tick_interval = 5;

        let cli = Cli::try_parse_from([
            "tokemon",
            "-p",
            "codex",
            "-p",
            "antigravity",
            "--no-cost",
            "--offline",
            "--refresh",
            "--reparse",
            "top",
            "--interval",
            "10",
        ])
        .expect("parse top cli");

        let (effective, tick, offline) = resolve_top_config(&cli, &config, 10, false);
        assert_eq!(effective.providers, ["codex", "antigravity"]);
        assert!(effective.no_cost);
        assert!(effective.refresh);
        assert!(effective.reparse);
        assert_eq!(tick, 10);
        assert!(offline);
    }

    #[test]
    fn resolve_top_config_falls_back_to_config_when_flags_omitted() {
        let mut config = Config::default();
        config.providers = vec!["gemini".to_string()];
        config.tick_interval = 7;
        config.offline = true;

        let cli = Cli::try_parse_from(["tokemon", "top"]).expect("parse top cli");
        let (effective, tick, offline) = resolve_top_config(&cli, &config, 0, false);
        assert_eq!(effective.providers, ["gemini"]);
        assert!(!effective.no_cost);
        assert_eq!(tick, 7);
        assert!(offline);
    }

    #[test]
    fn resolve_last_spec_handles_all_presets_and_rejects_invalid() {
        let today = NaiveDate::from_ymd_opt(2026, 6, 17).unwrap(); // Wednesday
        assert_eq!(resolve_last_spec("today", today).unwrap(), (today, None));
        assert_eq!(
            resolve_last_spec("yesterday", today).unwrap(),
            (
                NaiveDate::from_ymd_opt(2026, 6, 16).unwrap(),
                Some(NaiveDate::from_ymd_opt(2026, 6, 16).unwrap())
            )
        );
        assert_eq!(
            resolve_last_spec("week", today).unwrap(),
            (NaiveDate::from_ymd_opt(2026, 6, 15).unwrap(), None)
        );
        assert_eq!(
            resolve_last_spec("7d", today).unwrap(),
            (NaiveDate::from_ymd_opt(2026, 6, 11).unwrap(), None)
        );
        assert_eq!(
            resolve_last_spec("30d", today).unwrap(),
            (NaiveDate::from_ymd_opt(2026, 5, 19).unwrap(), None)
        );
        assert!(resolve_last_spec("0d", today).is_err());
        assert!(resolve_last_spec("bogus", today).is_err());
        // Huge --last values must return an Err instead of panicking
        assert!(resolve_last_spec("999999999d", today).is_err());
        assert!(resolve_last_spec("9223372036854775807d", today).is_err());

        // --last yesterday intersected with a later --until respects yesterday
        let (_, preset_until) = resolve_last_spec("yesterday", today).unwrap();
        let explicit_until = NaiveDate::from_ymd_opt(2026, 12, 31);
        assert_eq!(merge_until(explicit_until, preset_until), preset_until);
    }

    #[test]
    fn filter_report_summaries_supports_hide_zero_and_top() {
        use crate::types::ModelUsage;

        let s1 = PeriodSummary {
            date: NaiveDate::from_ymd_opt(2026, 6, 1).unwrap(),
            label: "2026-06-01".to_string(),
            models: vec![
                ModelUsage {
                    model: "zero-model".to_string(),
                    provider: "p".to_string(),
                    ..Default::default()
                },
                ModelUsage {
                    model: "cheap".to_string(),
                    provider: "p".to_string(),
                    input_tokens: 100,
                    cache_read_tokens: 40,
                    cost_usd: 0.1,
                    request_count: 1,
                    ..Default::default()
                },
                ModelUsage {
                    model: "expensive".to_string(),
                    provider: "p".to_string(),
                    input_tokens: 500,
                    cache_read_tokens: 100,
                    cost_usd: 2.0,
                    request_count: 1,
                    ..Default::default()
                },
            ],
            total_input: 600,
            total_output: 0,
            total_thinking: 0,
            total_cost: 2.1,
            total_requests: 2,
            unpriced_requests: 0,
            total_cache_creation_override: None,
            total_cache_read_override: None,
        };
        let s2 = PeriodSummary {
            date: NaiveDate::from_ymd_opt(2026, 6, 2).unwrap(),
            label: "2026-06-02".to_string(),
            models: vec![ModelUsage {
                model: "all-zero".to_string(),
                provider: "p".to_string(),
                ..Default::default()
            }],
            total_input: 0,
            total_output: 0,
            total_thinking: 0,
            total_cost: 0.0,
            total_requests: 1,
            unpriced_requests: 1,
            total_cache_creation_override: None,
            total_cache_read_override: None,
        };

        // Breakdown --top 1 keeps top model row while preserving true period totals & note
        let (hidden, note) = filter_report_summaries(vec![s1.clone(), s2], true, true, Some(1));
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].models.len(), 1);
        assert_eq!(hidden[0].models[0].model, "expensive");
        assert!((hidden[0].total_cost - 2.1).abs() < 1e-9);
        assert_eq!(hidden[0].total_input, 600);
        assert_eq!(hidden[0].total_cache_read(), 140);
        assert!(note.as_deref().is_some_and(|n| n.contains("1 omitted")));

        // Compact --top 1 keeps highest-cost period
        let s3 = PeriodSummary {
            date: NaiveDate::from_ymd_opt(2026, 6, 3).unwrap(),
            label: "2026-06-03".to_string(),
            models: vec![ModelUsage {
                model: "mega".to_string(),
                provider: "p".to_string(),
                input_tokens: 1000,
                cost_usd: 10.0,
                request_count: 1,
                ..Default::default()
            }],
            total_input: 1000,
            total_output: 0,
            total_thinking: 0,
            total_cost: 10.0,
            total_requests: 1,
            unpriced_requests: 0,
            total_cache_creation_override: None,
            total_cache_read_override: None,
        };
        let (top_compact, compact_note) =
            filter_report_summaries(vec![s1, s3], false, false, Some(1));
        assert_eq!(top_compact.len(), 1);
        assert_eq!(top_compact[0].label, "2026-06-03");
        assert!(compact_note.is_none());
    }

    #[test]
    fn no_cost_zeroes_unpriced_requests_in_report_json_toon_and_status() {
        use crate::types::{ModelUsage, Record};
        use std::borrow::Cow;

        let summary = PeriodSummary {
            date: NaiveDate::from_ymd_opt(2026, 6, 1).unwrap(),
            label: "2026-06-01".to_string(),
            models: vec![ModelUsage {
                model: "custom-local".to_string(),
                raw_model: "custom-local".to_string(),
                provider: "custom".to_string(),
                input_tokens: 100,
                output_tokens: 50,
                cost_usd: 0.0,
                request_count: 2,
                unpriced_requests: 2,
                ..Default::default()
            }],
            total_input: 100,
            total_output: 50,
            total_thinking: 0,
            total_cost: 0.0,
            total_requests: 2,
            unpriced_requests: 2,
            total_cache_creation_override: None,
            total_cache_read_override: None,
        };

        let report = build_report("daily", vec![summary], true, false, None, true);
        assert_eq!(report.unpriced_requests, 0);
        assert!(report.unpriced_models.is_empty());
        assert_eq!(report.priced_coverage_pct, None);
        assert_eq!(report.summaries[0].unpriced_requests, 0);
        assert_eq!(report.summaries[0].models[0].unpriced_requests, 0);

        let json_str = serde_json::to_string(&report).unwrap();
        assert!(!json_str.contains("unpriced_requests"));
        assert!(!json_str.contains("unpriced_models"));

        let toon = render::toon::render_toon(&report, true);
        assert!(!toon.contains("unpriced_requests"));
        assert!(!toon.contains("—"));

        let rec = Record {
            timestamp: Utc::now(),
            provider: Cow::Borrowed("custom"),
            model: Some("custom-local".to_string()),
            input_tokens: 100,
            output_tokens: 50,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: None,
            message_id: None,
            request_id: None,
            session_id: None,
        };
        let status = build_status_report(
            Frequency::Daily,
            None,
            None,
            &[&rec],
            false,
            true,
            TimezoneMode::Utc,
        );
        assert_eq!(status.unpriced_requests, 0);
        assert_eq!(status.summaries[0].unpriced_requests, 0);
        assert_eq!(status.summaries[0].models[0].unpriced_requests, 0);
        let status_json = serde_json::to_string(&status).unwrap();
        assert!(!status_json.contains("unpriced_requests"));
    }

    #[test]
    fn status_template_exit_code_and_atomic_write_state() {
        let rendered = format_status_template(
            "{cost} | {tokens} | {providers} | {period} | {budget} | {burn} | {cache}",
            &StatusTemplateVars {
                cost: "$1.25".to_string(),
                tokens: "1.5K".to_string(),
                providers: "2 providers".to_string(),
                period: "today".to_string(),
                budget: "85%".to_string(),
                burn: "$2.00/hr · 100/m".to_string(),
                cache: "cache 03:45".to_string(),
            },
        );
        assert_eq!(
            rendered,
            "$1.25 | 1.5K | 2 providers | today | 85% | $2.00/hr · 100/m | cache 03:45"
        );

        assert_eq!(compute_status_exit_code(true, None), 20);
        assert_eq!(compute_status_exit_code(false, None), 0);

        let ok_budget = pacemaker::BudgetStatus {
            daily: Some(pacemaker::BudgetPeriod {
                spent: 7.9,
                limit: 10.0,
                projected_spend: None,
                pace_status: pacemaker::PaceStatus::EarlyWindow,
            }),
            weekly: None,
            monthly: None,
            workdays_only: false,
        };
        assert_eq!(compute_status_exit_code(false, Some(&ok_budget)), 0);

        let near_budget = pacemaker::BudgetStatus {
            daily: Some(pacemaker::BudgetPeriod {
                spent: 8.0,
                limit: 10.0,
                projected_spend: Some(16.0),
                pace_status: pacemaker::PaceStatus::Ahead,
            }),
            weekly: None,
            monthly: None,
            workdays_only: false,
        };
        assert_eq!(compute_status_exit_code(false, Some(&near_budget)), 10);

        let over_budget = pacemaker::BudgetStatus {
            daily: Some(pacemaker::BudgetPeriod {
                spent: 8.5,
                limit: 10.0,
                projected_spend: Some(17.0),
                pace_status: pacemaker::PaceStatus::Ahead,
            }),
            weekly: Some(pacemaker::BudgetPeriod {
                spent: 50.0,
                limit: 50.0,
                projected_spend: Some(100.0),
                pace_status: pacemaker::PaceStatus::Ahead,
            }),
            monthly: None,
            workdays_only: false,
        };
        assert_eq!(compute_status_exit_code(false, Some(&over_budget)), 11);
        // Budget breaches take precedence over empty today (20)
        assert_eq!(compute_status_exit_code(true, Some(&over_budget)), 11);
        assert_eq!(compute_status_exit_code(true, Some(&near_budget)), 10);
        assert_eq!(compute_status_exit_code(true, Some(&ok_budget)), 20);

        // Budget >= 100% boundary consistency
        assert_eq!(format_budget_short(50.0, 50.0), "OVER $50 limit");
        assert_eq!(format_budget_short(49.5, 50.0), "99%");
        {
            let _eur = currency::TestCurrencyGuard::set(currency::CurrencySpec {
                code: "EUR".into(),
                symbol: "€".into(),
                decimals: 2,
                rate_per_usd: 0.9,
            });
            assert_eq!(format_budget_short(50.0, 50.0), "OVER €45 limit");
        }

        // Status load bounds widen since to cover budget window and clear until
        let today = NaiveDate::from_ymd_opt(2026, 6, 17).unwrap();
        let week_start = NaiveDate::from_ymd_opt(2026, 6, 15).unwrap();
        let (ls, lu) =
            resolve_status_load_bounds(Some(today), Some(today), Some(week_start), false, today);
        assert_eq!(ls, Some(week_start));
        assert_eq!(lu, None);
        // Live windows include yesterday even when caller restricts to future/today
        let tomorrow = today.succ_opt().unwrap();
        let yesterday = today.pred_opt().unwrap();
        let (live_since, live_until) =
            resolve_status_load_bounds(Some(tomorrow), Some(tomorrow), None, true, today);
        assert_eq!(live_since, Some(yesterday));
        assert_eq!(live_until, None);

        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("nested/state.json");
        let report = StatusReport {
            schema_version: 1,
            version: Some("0.7.1".to_string()),
            generated_at: Utc::now(),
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
        write_status_state_atomic(&state_path, &report).unwrap();
        let raw = std::fs::read_to_string(&state_path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["schema_version"], 1);
        // No leftover .tmp files in parent dir
        let entries: Vec<_> = std::fs::read_dir(state_path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn resolve_top_config_sample_ignores_saved_providers_unless_cli_specified() {
        let mut config = Config::default();
        config.providers = vec!["cursor".to_string()];

        let cli_no_p = Cli::try_parse_from(["tokemon", "top", "--sample"]).expect("parse sample");
        let (effective, _, _) = resolve_top_config(&cli_no_p, &config, 0, true);
        assert!(effective.providers.is_empty());

        let cli_with_p = Cli::try_parse_from(["tokemon", "-p", "claude-code", "top", "--sample"])
            .expect("parse sample with -p");
        let (effective_p, _, _) = resolve_top_config(&cli_with_p, &config, 0, true);
        assert_eq!(effective_p.providers, ["claude-code"]);
    }

    #[test]
    fn resolve_effective_currency_prevents_config_fx_rate_leak_on_cli_override() {
        let config = Config {
            display_currency: "EUR".to_string(),
            fx_rate: Some(0.9),
            ..Config::default()
        };

        // No CLI flags -> inherits config EUR + 0.9
        let cli_none = Cli::try_parse_from(["tokemon", "report"]).unwrap();
        assert_eq!(
            resolve_effective_currency(&cli_none, &config),
            ("EUR", Some(0.9))
        );

        // CLI overrides currency to JPY without --fx-rate -> drops EUR's 0.9 rate
        let cli_jpy = Cli::try_parse_from(["tokemon", "--currency", "JPY", "report"]).unwrap();
        assert_eq!(resolve_effective_currency(&cli_jpy, &config), ("JPY", None));

        // CLI overrides both currency and rate -> uses CLI values
        let cli_both =
            Cli::try_parse_from(["tokemon", "--currency", "JPY", "--fx-rate", "155", "top"])
                .unwrap();
        let (effective_top, _, _) = resolve_top_config(&cli_both, &config, 0, false);
        assert_eq!(effective_top.display_currency, "JPY");
        assert_eq!(effective_top.fx_rate, Some(155.0));
    }
}
