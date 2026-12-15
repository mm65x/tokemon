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

use std::fs;
use std::io::Write as _;
use std::path::Path;

use chrono::{Datelike, Duration, NaiveDate, Utc};
use clap::Parser;

mod cache;
mod cli;
mod config;
mod cost;
mod dedup;
mod display;
mod doctor;
mod error;
mod mcp;
mod pacemaker;
mod paths;
mod pipeline;
mod render;
mod rollup;
mod source;
mod timestamp;
mod tui;
mod types;
mod update;

use cache::Cache;
use cli::{Cli, Commands, Frequency, McpCommands, OutputFormat, SourceCommands};
use config::{Config, TimezoneMode};
use pipeline::load_and_price;
use source::{Source, SourceSet};
use types::{
    DiscoverReport, PeriodSummary, Report, SessionReport, StatusCapabilities, StatusReport,
    StatusScope,
};

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let config = Config::load();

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
        Commands::Source { command } => cmd_source(command),
        Commands::Config => tui::run_config(&config, cli.offline || config.offline),
        Commands::Budget => cmd_budget(&cli, &config),
        Commands::Sessions { top } => cmd_sessions(&cli, &config, *top),
        Commands::Prune { before } => cmd_prune(*before),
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
        Commands::Top { view, interval } => {
            let (effective_config, tick, offline) = resolve_top_config(&cli, &config, *interval);
            tui::run(&effective_config, view, tick, offline)
        }
    }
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

fn cmd_init() -> anyhow::Result<()> {
    let path = Config::write_default()?;
    println!("Config written to: {}", path.display());
    println!("Edit this file to customize default behavior.");
    Ok(())
}

fn cmd_source(command: &SourceCommands) -> anyhow::Result<()> {
    match command {
        SourceCommands::Configure => {
            tui::run_source_config()?;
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

/// Resolve effective TUI config, tick interval, and offline mode from CLI + config.
#[must_use]
fn resolve_top_config(cli: &Cli, config: &Config, interval: u64) -> (Config, u64, bool) {
    let mut effective_config = config.clone();
    if !cli.providers.is_empty() {
        effective_config.providers.clone_from(&cli.providers);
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

/// Merge two optional dates, taking the later of the two.
#[must_use]
fn merge_since(a: Option<NaiveDate>, b: Option<NaiveDate>) -> Option<NaiveDate> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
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
                let since = today - Duration::days(days - 1);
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
) -> Vec<PeriodSummary> {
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

    if let Some(limit) = top {
        if breakdown {
            for summary in &mut summaries {
                summary.models.sort_by(|a, b| {
                    b.cost_usd
                        .total_cmp(&a.cost_usd)
                        .then_with(|| b.total_tokens().cmp(&a.total_tokens()))
                        .then_with(|| a.model.cmp(&b.model))
                });
                summary.models.truncate(limit);
                rollup::recompute_summary_totals(summary);
            }
            summaries.retain(|s| !s.models.is_empty());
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

    summaries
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
        pipeline_opts.since = Some(preset_since);
        if pipeline_opts.until.is_none() {
            pipeline_opts.until = preset_until;
        }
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

    summaries = filter_report_summaries(summaries, breakdown, hide_zero, top);

    if summaries.is_empty() {
        let empty_report = Report {
            period: period.to_string(),
            generated_at: Utc::now(),
            providers_found: Vec::new(),
            summaries: Vec::new(),
            total_cost: 0.0,
            total_tokens: 0,
            unpriced_requests: 0,
            unpriced_models: Vec::new(),
            priced_coverage_pct: None,
        };
        match output_format {
            OutputFormat::Json => render::print_json(&empty_report),
            OutputFormat::Csv => {
                if breakdown {
                    render::print_csv_breakdown(&empty_report);
                } else {
                    render::print_csv_compact(&empty_report);
                }
            }
            OutputFormat::Markdown => {
                render::print_markdown(&empty_report, breakdown, &config.columns);
            }
            OutputFormat::Toon => render::print_toon(&empty_report, breakdown),
            OutputFormat::Table => {
                println!("No usage data found.");
                if pipeline_opts.providers.is_empty() {
                    println!("Run `tokemon discover` to see which providers are available.");
                }
            }
        }
        return Ok(());
    }

    let providers_found: Vec<String> = summaries
        .iter()
        .flat_map(|s| s.models.iter().map(|m| m.provider.clone()))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();

    let total_cost: f64 = summaries.iter().map(|s| s.total_cost).sum();
    let total_tokens: u64 = summaries
        .iter()
        .map(|s| s.total_input + s.total_output + s.total_cache() + s.total_thinking)
        .sum();
    let (unpriced_requests, mut unpriced_models, mut priced_coverage_pct) =
        rollup::summarize_unpriced(&summaries);
    if cli.no_cost || config.no_cost {
        unpriced_models.clear();
        priced_coverage_pct = None;
    }

    let report = Report {
        period: period.to_string(),
        generated_at: Utc::now(),
        providers_found,
        summaries,
        total_cost,
        total_tokens,
        unpriced_requests,
        unpriced_models,
        priced_coverage_pct,
    };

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

struct StatusTemplateVars {
    cost: String,
    tokens: String,
    providers: String,
    period: String,
    budget: String,
    burn: String,
}

fn format_status_template(template: &str, vars: &StatusTemplateVars) -> String {
    template
        .replace("{cost}", &vars.cost)
        .replace("{tokens}", &vars.tokens)
        .replace("{providers}", &vars.providers)
        .replace("{period}", &vars.period)
        .replace("{budget}", &vars.budget)
        .replace("{burn}", &vars.burn)
}

#[must_use]
fn compute_status_exit_code(is_empty: bool, budget: Option<&pacemaker::BudgetStatus>) -> i32 {
    if is_empty {
        return 20;
    }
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
    0
}

fn write_status_state_atomic(path: &Path, status: &StatusReport) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("status.json");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp_path = parent.join(format!(".{file_name}.{}.{nonce}.tmp", std::process::id()));

    let mut payload = serde_json::to_string_pretty(status)?;
    payload.push('\n');
    fs::write(&tmp_path, payload)?;

    match fs::rename(&tmp_path, path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            fs::remove_file(path)?;
            if let Err(rename_err) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(rename_err.into());
            }
            Ok(())
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            Err(err.into())
        }
    }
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
    let (unpriced_requests, mut unpriced_models, mut priced_coverage_pct) =
        rollup::summarize_unpriced(&summaries);
    if no_cost {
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
    let pipeline::LoadedEntries {
        entries,
        pricing_available,
        ..
    } = pipeline::load_and_price_with_status(
        &pipeline::PipelineOptions::from_cli_config(cli, config),
        false,
    )?;

    let refs: Vec<&types::Record> = entries.iter().collect();
    let status = build_status_report(
        freq,
        cli.since,
        cli.until,
        &refs,
        pricing_available,
        cli.no_cost || config.no_cost,
        config.timezone,
    );

    if let Some(path) = write_state {
        write_status_state_atomic(path, &status)?;
    }

    render::print_status_json(&status);

    if exit_code {
        let has_budget = config.budget.daily.is_some()
            || config.budget.weekly.is_some()
            || config.budget.monthly.is_some();
        let budget_status =
            has_budget.then(|| pacemaker::evaluate_in(&entries, &config.budget, config.timezone));
        let code = compute_status_exit_code(entries.is_empty(), budget_status.as_ref());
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
    let since = frequency_since(freq, config.timezone);
    let effective_since = merge_since(cli.since, Some(since));
    let has_budget = config.budget.daily.is_some()
        || config.budget.weekly.is_some()
        || config.budget.monthly.is_some();
    let mut budget_since = since;
    if config.budget.weekly.is_some() {
        budget_since = budget_since.min(timestamp::start_of_week_in(config.timezone));
    }
    if config.budget.monthly.is_some() {
        budget_since = budget_since.min(timestamp::start_of_month_in(config.timezone));
    }
    let base_since = if has_budget {
        effective_since.map_or(Some(budget_since), |e| Some(e.min(budget_since)))
    } else {
        effective_since
    };
    let want_burn = show_burn_rate || format_tpl.is_some_and(|tpl| tpl.contains("{burn}"));
    let load_since = if want_burn {
        base_since.and_then(|d| d.pred_opt()).or(base_since)
    } else {
        base_since
    };
    let loaded = pipeline::load_and_price_with_status(
        &pipeline::PipelineOptions {
            since: load_since,
            ..pipeline::PipelineOptions::from_cli_config(cli, config)
        },
        true,
    )?;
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

    if let Some(path) = write_state {
        let state_report = build_status_report(
            freq,
            effective_since,
            cli.until,
            &scoped_entries,
            loaded.pricing_available,
            cli.no_cost || config.no_cost,
            config.timezone,
        );
        write_status_state_atomic(path, &state_report)?;
    }

    let mut providers_seen = std::collections::HashSet::new();
    let (total_cost, total_tokens) =
        scoped_entries
            .iter()
            .fold((0.0f64, 0u64), |(cost, tokens), e| {
                providers_seen.insert(&*e.provider);
                (cost + e.cost_usd.unwrap_or(0.0), tokens + e.total_tokens())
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

    if let Some(tpl) = format_tpl {
        let rendered = format_status_template(
            tpl,
            &StatusTemplateVars {
                cost: render::format_cost(total_cost),
                tokens: render::format_tokens_short(total_tokens),
                providers: format_provider_count(provider_count),
                period: period_label.to_string(),
                budget: budget_str.unwrap_or_default(),
                burn: burn_suffix.unwrap_or_default(),
            },
        );
        println!("{rendered}");
    } else {
        let cost_scale = status_cost_scale(freq, &config.budget);
        let use_color = render::use_color();

        if budget_str.is_none() && burn_suffix.is_none() {
            render::print_statusline(
                total_cost,
                total_tokens,
                provider_count,
                period_label,
                cost_scale,
                use_color,
            );
        } else {
            let mut line = format!(
                "{} | {} | {} | {}",
                render::format_cost_styled_for(total_cost, cost_scale, use_color),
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

// --- Formatting helpers ---

fn format_budget_short(spent: f64, limit: f64) -> String {
    let pct = if limit > 0.0 {
        spent / limit * 100.0
    } else {
        0.0
    };
    if pct > 100.0 {
        format!("OVER ${limit:.0} limit")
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

        let (effective, tick, offline) = resolve_top_config(&cli, &config, 10);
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
        let (effective, tick, offline) = resolve_top_config(&cli, &config, 0);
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
                    cost_usd: 0.1,
                    request_count: 1,
                    ..Default::default()
                },
                ModelUsage {
                    model: "expensive".to_string(),
                    provider: "p".to_string(),
                    input_tokens: 500,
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
        };

        let hidden = filter_report_summaries(vec![s1.clone(), s2], true, true, Some(1));
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].models.len(), 1);
        assert_eq!(hidden[0].models[0].model, "expensive");
        assert!((hidden[0].total_cost - 2.0).abs() < 1e-9);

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
        };
        let top_compact = filter_report_summaries(vec![s1, s3], false, false, Some(1));
        assert_eq!(top_compact.len(), 1);
        assert_eq!(top_compact[0].label, "2026-06-03");
    }

    #[test]
    fn status_template_exit_code_and_atomic_write_state() {
        let rendered = format_status_template(
            "{cost} | {tokens} | {providers} | {period} | {budget} | {burn}",
            &StatusTemplateVars {
                cost: "$1.25".to_string(),
                tokens: "1.5K".to_string(),
                providers: "2 providers".to_string(),
                period: "today".to_string(),
                budget: "85%".to_string(),
                burn: "$2.00/hr · 100/m".to_string(),
            },
        );
        assert_eq!(
            rendered,
            "$1.25 | 1.5K | 2 providers | today | 85% | $2.00/hr · 100/m"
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
        };
        assert_eq!(compute_status_exit_code(false, Some(&over_budget)), 11);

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
        };
        write_status_state_atomic(&state_path, &report).unwrap();
        let raw = fs::read_to_string(&state_path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["schema_version"], 1);
        // No leftover .tmp files in parent dir
        let entries: Vec<_> = fs::read_dir(state_path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(entries.len(), 1);
    }
}
