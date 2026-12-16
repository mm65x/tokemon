//! MCP (Model Context Protocol) server over stdio.
//!
//! Implements JSON-RPC 2.0 transport with:
//! - Lifecycle & keepalive (`initialize`, `notifications/initialized`, `ping`)
//! - Tools (`tools/list`, `tools/call`) with `readOnlyHint` annotations
//! - Live resources (`resources/list`, `resources/read`, `resources/subscribe`,
//!   `resources/unsubscribe`) backed by an in-process cache-warming watcher
//! - Reusable analysis prompts (`prompts/list`, `prompts/get`)
//! - Client setup helper (`tokemon mcp config`)

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{self, BufRead, ErrorKind, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use chrono::{NaiveDate, Utc};
use notify_debouncer_mini::{new_debouncer, DebouncedEventKind};
use rayon::prelude::*;
use serde_json::{json, Value};

use crate::cli::Cli;
use crate::config::{BudgetConfig, Config, TimezoneMode};
use crate::cost::PricingEngine;
use crate::pacemaker::{self, BurnRate};
use crate::pipeline::{self, LoadedEntries, PipelineOptions};
use crate::render::helpers::cache_hit_pct;
use crate::source::{Source, SourceSet};
use crate::types::{GroupBy, ModelUsage, Record, SessionReport, SessionSummary};
use crate::{cache, dedup, display, rollup, timestamp};

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_LIMIT: usize = 20;
const DEFAULT_BREAKDOWN_LIMIT: usize = 25;
const MAX_LIMIT: usize = 200;
const DEFAULT_BURN_WINDOW_MINS: i64 = 60;
const MAX_BURN_WINDOW_MINS: i64 = 1440;

const RESOURCE_USAGE_TODAY: &str = "tokemon://usage/today";
const RESOURCE_USAGE_WEEK: &str = "tokemon://usage/week";
const RESOURCE_USAGE_MONTH: &str = "tokemon://usage/month";
const RESOURCE_BUDGET_STATUS: &str = "tokemon://budget/status";
const RESOURCE_BURN_RATE: &str = "tokemon://burn-rate";
const RESOURCE_PROVIDERS: &str = "tokemon://providers";

const KNOWN_RESOURCES: &[(&str, &str, &str)] = &[
    (
        RESOURCE_USAGE_TODAY,
        "Today's Usage",
        "Live summary of today's tokens, USD cost, models, and active burn rate",
    ),
    (
        RESOURCE_USAGE_WEEK,
        "This Week Usage",
        "Daily-bucket usage report from the start of the current week",
    ),
    (
        RESOURCE_USAGE_MONTH,
        "This Month Usage",
        "Daily-bucket usage report from the start of the current month",
    ),
    (
        RESOURCE_BUDGET_STATUS,
        "Budget Status",
        "Current spending progress and remaining headroom vs configured limits",
    ),
    (
        RESOURCE_BURN_RATE,
        "Active Burn Rate",
        "Gap-trimmed rolling 60-minute velocity and today's active pace",
    ),
    (
        RESOURCE_PROVIDERS,
        "Detected Providers",
        "Auto-detected local provider log sources and file counts",
    ),
];

/// Print an MCP client configuration snippet to stdout.
pub fn print_client_config(client: &str, as_json: bool) -> anyhow::Result<()> {
    let exe = std::env::current_exe()
        .ok()
        .map_or_else(|| "tokemon".to_string(), |p| p.display().to_string());
    let output = format_client_config(client, &exe, as_json).map_err(anyhow::Error::msg)?;
    println!("{output}");
    Ok(())
}

/// Format an MCP client configuration snippet for `client` pointing at `binary_path`.
pub fn format_client_config(
    client: &str,
    binary_path: &str,
    as_json: bool,
) -> Result<String, String> {
    let normalized = client.trim().to_ascii_lowercase();
    let config_path = client_config_path(&normalized).ok_or_else(|| {
        format!(
            "Unknown MCP client '{client}'. Supported: generic, claude-desktop, claude-code, cursor, codex"
        )
    })?;

    let snippet = match normalized.as_str() {
        "generic" | "claude-desktop" | "cursor" => serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "tokemon": {
                    "command": binary_path,
                    "args": ["mcp"]
                }
            }
        }))
        .map_err(|e| e.to_string())?,
        "claude-code" => {
            let quoted = shell_quote_if_needed(binary_path);
            format!("claude mcp add tokemon -- {quoted} mcp")
        }
        "codex" => {
            let escaped = escape_toml_basic_string(binary_path);
            format!("[mcp_servers.tokemon]\ncommand = \"{escaped}\"\nargs = [\"mcp\"]")
        }
        _ => unreachable!(),
    };

    if as_json {
        serde_json::to_string_pretty(&json!({
            "client": normalized,
            "config_path": config_path,
            "snippet": snippet,
        }))
        .map_err(|e| e.to_string())
    } else {
        Ok(snippet)
    }
}

#[must_use]
fn client_config_path(client: &str) -> Option<&'static str> {
    match client {
        "generic" => Some("(client-specific MCP config)"),
        "claude-desktop" => {
            if cfg!(target_os = "macos") {
                Some("~/Library/Application Support/Claude/claude_desktop_config.json")
            } else if cfg!(target_os = "windows") {
                Some("%APPDATA%\\Claude\\claude_desktop_config.json")
            } else {
                Some("~/.config/Claude/claude_desktop_config.json")
            }
        }
        "claude-code" => Some("~/.claude.json (via `claude mcp add`)"),
        "cursor" => Some("~/.cursor/mcp.json"),
        "codex" => Some("~/.codex/config.toml"),
        _ => None,
    }
}

#[must_use]
fn shell_quote_if_needed(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | ':' | '+'))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[must_use]
fn escape_toml_basic_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// Run the MCP server, reading JSON-RPC from stdin and writing to stdout.
pub fn run(
    cli: &Cli,
    config: &Config,
    watch_enabled: bool,
    watch_interval: u64,
) -> anyhow::Result<()> {
    let mut server = McpServer::new(cli, config, watch_enabled, watch_interval);
    let stdin = io::stdin();

    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = server.handle_line(&line) {
            if let Err(err) = write_json_line(&server.writer, &response) {
                if err.kind() == ErrorKind::BrokenPipe {
                    break;
                }
                return Err(err.into());
            }
        }
    }

    server.shutdown_watcher();
    Ok(())
}

fn write_json_line(writer: &Arc<Mutex<Box<dyn Write + Send>>>, value: &Value) -> io::Result<()> {
    let serialized = serde_json::to_string(value).map_err(io::Error::other)?;
    let mut guard = writer
        .lock()
        .map_err(|_| io::Error::other("MCP output mutex poisoned"))?;
    writeln!(guard, "{serialized}")?;
    guard.flush()
}

struct WatcherHandle {
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<()>, Condvar)>,
    join: Option<JoinHandle<()>>,
}

impl WatcherHandle {
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.wake.1.notify_all();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Debug, Clone)]
struct CliOverrides {
    providers: Vec<String>,
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
    no_cost: bool,
    offline: bool,
    refresh: bool,
    reparse: bool,
}

impl CliOverrides {
    fn from_cli(cli: &Cli) -> Self {
        Self {
            providers: cli.providers.clone(),
            since: cli.since,
            until: cli.until,
            no_cost: cli.no_cost,
            offline: cli.offline,
            refresh: cli.refresh,
            reparse: cli.reparse,
        }
    }

    fn to_pipeline_options(&self, config: &Config) -> PipelineOptions {
        let providers = if self.providers.is_empty() {
            config.providers.clone()
        } else {
            self.providers.clone()
        };
        let global_run = self.providers.is_empty() && config.providers.is_empty();
        PipelineOptions {
            providers,
            since: self.since,
            until: self.until,
            timezone: config.timezone,
            no_cost: self.no_cost || config.no_cost,
            offline: self.offline || config.offline,
            refresh: self.refresh || config.refresh,
            reparse: self.reparse || config.reparse,
            global_run,
        }
    }
}

/// Stateful JSON-RPC server handling tools, resources, prompts, and background cache warming.
pub struct McpServer {
    cli: CliOverrides,
    config: Config,
    config_mtime: Option<SystemTime>,
    pricing: Option<PricingEngine>,
    pricing_sig: (Option<SystemTime>, Option<SystemTime>),
    watch_enabled: bool,
    watch_interval: Duration,
    request_count: u64,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    subscriptions: Arc<Mutex<HashSet<String>>>,
    watcher: Option<WatcherHandle>,
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.shutdown_watcher();
    }
}

impl McpServer {
    /// Construct a new [`McpServer`] writing responses to stdout.
    pub fn new(cli: &Cli, config: &Config, watch_enabled: bool, watch_interval_secs: u64) -> Self {
        Self::with_writer(
            cli,
            config,
            watch_enabled,
            watch_interval_secs,
            Box::new(io::stdout()),
        )
    }

    /// Construct a new [`McpServer`] writing JSON-RPC lines to a custom writer.
    pub fn with_writer(
        cli: &Cli,
        config: &Config,
        watch_enabled: bool,
        watch_interval_secs: u64,
        writer: Box<dyn Write + Send>,
    ) -> Self {
        Self {
            cli: CliOverrides::from_cli(cli),
            config: config.clone(),
            config_mtime: file_modified_time(&Config::config_path()),
            pricing: None,
            pricing_sig: (None, None),
            watch_enabled,
            watch_interval: Duration::from_secs(watch_interval_secs.max(1)),
            request_count: 0,
            writer: Arc::new(Mutex::new(writer)),
            subscriptions: Arc::new(Mutex::new(HashSet::new())),
            watcher: None,
        }
    }

    /// Process a single line of JSON-RPC input, returning `None` for blank lines or notifications.
    pub fn handle_line(&mut self, line: &str) -> Option<Value> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }

        let request: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                return Some(json_rpc_error(
                    &Value::Null,
                    -32700,
                    format!("Parse error: {err}"),
                ));
            }
        };

        let Some(obj) = request.as_object() else {
            return Some(json_rpc_error(
                &Value::Null,
                -32600,
                "Invalid Request: expected JSON object",
            ));
        };

        let id_opt = obj.get("id");
        let method = match obj.get("method").and_then(Value::as_str) {
            Some(m) if !m.is_empty() => m,
            _ => {
                let err_id = id_opt.cloned().unwrap_or(Value::Null);
                return Some(json_rpc_error(
                    &err_id,
                    -32600,
                    "Invalid Request: missing non-empty string 'method'",
                ));
            }
        };

        // Notifications carry no "id" member and must never elicit a JSON-RPC response.
        let Some(id) = id_opt else {
            if matches!(method, "notifications/initialized" | "initialized") {
                self.ensure_watcher_started();
            }
            return None;
        };

        if !matches!(method, "initialize" | "ping") {
            self.request_count = self.request_count.saturating_add(1);
            if self.request_count >= 2 {
                self.ensure_watcher_started();
            }
        }

        let params = obj
            .get("params")
            .cloned()
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

        let response = match method {
            "initialize" => handle_initialize(id, &params),
            "ping" => json_rpc_result(id, &json!({})),
            "tools/list" => handle_tools_list(id),
            "tools/call" => self.handle_tools_call(id, &params),
            "resources/list" => handle_resources_list(id),
            "resources/read" => self.handle_resources_read(id, &params),
            "resources/subscribe" => self.handle_resource_subscribe(id, &params, true),
            "resources/unsubscribe" => self.handle_resource_subscribe(id, &params, false),
            "prompts/list" => handle_prompts_list(id),
            "prompts/get" => self.handle_prompts_get(id, &params),
            _ => json_rpc_error(id, -32601, format!("Method not found: {method}")),
        };

        Some(response)
    }

    fn ensure_watcher_started(&mut self) {
        if !self.watch_enabled || self.watcher.is_some() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(()), Condvar::new()));
        let handle = spawn_background_watcher(
            Arc::clone(&stop),
            Arc::clone(&wake),
            self.watch_interval,
            Arc::clone(&self.subscriptions),
            Arc::clone(&self.writer),
        );
        self.watcher = Some(WatcherHandle {
            stop,
            wake,
            join: Some(handle),
        });
    }

    /// Signal the background watcher (if running) to stop and wait for exit.
    pub fn shutdown_watcher(&mut self) {
        if let Some(mut handle) = self.watcher.take() {
            handle.shutdown();
        }
    }

    fn refresh_runtime_state(&mut self) {
        let current_config_mtime = file_modified_time(&Config::config_path());
        if current_config_mtime != self.config_mtime {
            self.config = Config::load();
            self.config_mtime = current_config_mtime;
        }

        let no_cost = self.cli.no_cost || self.config.no_cost;
        if no_cost {
            self.pricing = None;
            return;
        }

        let sig = PricingEngine::files_mtime_signature();
        if self.pricing.is_none() || sig != self.pricing_sig {
            match PricingEngine::load(true) {
                Ok(engine) => {
                    self.pricing = Some(engine);
                    self.pricing_sig = sig;
                }
                Err(err) => {
                    eprintln!("[tokemon] MCP warning: failed to reload pricing: {err}");
                }
            }
        }
    }

    fn load_entries(
        &mut self,
        since: Option<NaiveDate>,
        until: Option<NaiveDate>,
        provider_override: Option<Vec<String>>,
    ) -> Result<LoadedEntries, String> {
        self.refresh_runtime_state();
        let mut opts = self.cli.to_pipeline_options(&self.config);
        opts.offline = true;
        opts.since = match (opts.since, since) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        opts.until = match (opts.until, until) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Some(providers) = provider_override {
            opts.global_run = false;
            opts.providers = providers;
        }
        pipeline::load_with_pricing(&opts, self.pricing.as_ref()).map_err(|e| e.to_string())
    }

    fn handle_tools_call(&mut self, id: &Value, params: &Value) -> Value {
        let Some(tool_name) = params
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
        else {
            return json_rpc_error(id, -32602, "Invalid params: missing tool 'name'");
        };
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));

        let result = match tool_name {
            "get_usage_today" => self.tool_usage_today(&arguments),
            "get_usage_period" => self.tool_usage_period(&arguments),
            "get_budget_status" => self.tool_budget_status(&arguments),
            "get_session_cost" => self.tool_session_cost(&arguments),
            "get_burn_rate" => self.tool_burn_rate(&arguments),
            "list_sessions" => self.tool_list_sessions(&arguments),
            "get_model_breakdown" => self.tool_model_breakdown(&arguments),
            "get_providers" => tool_providers(),
            _ => Err(format!("Unknown tool: {tool_name}")),
        };

        match result {
            Ok(content) => json_rpc_result(
                id,
                &json!({
                    "content": [{
                        "type": "text",
                        "text": content
                    }]
                }),
            ),
            Err(err) => json_rpc_result(
                id,
                &json!({
                    "content": [{
                        "type": "text",
                        "text": format!("Error: {err}")
                    }],
                    "isError": true
                }),
            ),
        }
    }

    fn handle_resources_read(&mut self, id: &Value, params: &Value) -> Value {
        let Some(uri) = params.get("uri").and_then(Value::as_str) else {
            return json_rpc_error(id, -32602, "Invalid params: missing resource 'uri'");
        };
        let tz = self.config.timezone;
        let payload = match uri {
            RESOURCE_USAGE_TODAY => self.tool_usage_today(&json!({})),
            RESOURCE_USAGE_WEEK => {
                let week_start = timestamp::start_of_week_in(tz).to_string();
                self.tool_usage_period(&json!({"since": week_start, "period": "daily"}))
            }
            RESOURCE_USAGE_MONTH => {
                let month_start = timestamp::start_of_month_in(tz).to_string();
                self.tool_usage_period(&json!({"since": month_start, "period": "daily"}))
            }
            RESOURCE_BUDGET_STATUS => self.tool_budget_status(&json!({})),
            RESOURCE_BURN_RATE => self.tool_burn_rate(&json!({})),
            RESOURCE_PROVIDERS => tool_providers(),
            _ => return json_rpc_error(id, -32602, format!("Unknown resource URI: {uri}")),
        };

        match payload {
            Ok(text) => json_rpc_result(
                id,
                &json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": text
                    }]
                }),
            ),
            Err(err) => json_rpc_error(id, -32603, err),
        }
    }

    fn handle_resource_subscribe(&mut self, id: &Value, params: &Value, subscribe: bool) -> Value {
        let Some(uri) = params
            .get("uri")
            .and_then(Value::as_str)
            .filter(|u| KNOWN_RESOURCES.iter().any(|(known, _, _)| known == u))
        else {
            return json_rpc_error(
                id,
                -32602,
                "Invalid params: unknown or missing resource 'uri'",
            );
        };

        if let Ok(mut guard) = self.subscriptions.lock() {
            if subscribe {
                guard.insert(uri.to_string());
            } else {
                guard.remove(uri);
            }
        }
        if subscribe {
            self.ensure_watcher_started();
        }
        json_rpc_result(id, &json!({}))
    }

    fn handle_prompts_get(&mut self, id: &Value, params: &Value) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return json_rpc_error(id, -32602, "Invalid params: missing prompt 'name'");
        };
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let provider = match parse_opt_provider(&args) {
            Ok(p) => p,
            Err(err) => return json_rpc_error(id, -32602, err),
        };
        let provider_arg = provider.as_ref().map(|v| Value::String(v[0].clone()));

        match name {
            "cost_summary" => self.build_cost_summary_prompt(id, &args, provider_arg),
            "budget_check" => self.build_budget_check_prompt(id, provider_arg),
            _ => json_rpc_error(id, -32602, format!("Unknown prompt: {name}")),
        }
    }

    fn build_cost_summary_prompt(
        &mut self,
        id: &Value,
        args: &Value,
        provider_arg: Option<Value>,
    ) -> Value {
        let period = match args.get("period") {
            None | Some(Value::Null) => "today",
            Some(Value::String(val)) => val.as_str(),
            Some(_) => return json_rpc_error(id, -32602, "'period' must be a string"),
        };
        let tz = self.config.timezone;
        let today = timestamp::today_in(tz);
        let since = match period {
            "today" => today,
            "week" => timestamp::start_of_week_in(tz),
            "month" => timestamp::start_of_month_in(tz),
            other => {
                return json_rpc_error(
                    id,
                    -32602,
                    format!("Invalid period '{other}': expected 'today', 'week', or 'month'"),
                );
            }
        };

        let mut filter_args = json!({
            "since": since.to_string(),
            "until": today.to_string(),
        });
        if let Some(prov) = provider_arg {
            filter_args["provider"] = prov;
        }
        let breakdown = match self.tool_model_breakdown(&filter_args) {
            Ok(s) => s,
            Err(err) => return json_rpc_error(id, -32603, err),
        };
        let mut burn_args = json!({});
        if let Some(prov) = filter_args.get("provider").cloned() {
            burn_args["provider"] = prov;
        }
        let burn = match self.tool_burn_rate(&burn_args) {
            Ok(s) => s,
            Err(err) => return json_rpc_error(id, -32603, err),
        };

        let prompt_text = format!(
            "Summarize my LLM token usage and spending for period '{period}' ({since} to {today}). Highlight total cost, token efficiency/cache hit rate, active burn rate, and top model/client drivers.\n\nModel breakdown JSON:\n{breakdown}\n\nBurn rate JSON:\n{burn}"
        );
        json_rpc_result(
            id,
            &json!({
                "description": "Analyze token usage, spend, and top cost drivers",
                "messages": [{
                    "role": "user",
                    "content": { "type": "text", "text": prompt_text }
                }]
            }),
        )
    }

    fn build_budget_check_prompt(&mut self, id: &Value, provider_arg: Option<Value>) -> Value {
        let mut tool_args = json!({});
        if let Some(prov) = provider_arg {
            tool_args["provider"] = prov;
        }
        let budget = match self.tool_budget_status(&tool_args) {
            Ok(s) => s,
            Err(err) => return json_rpc_error(id, -32603, err),
        };
        let burn = match self.tool_burn_rate(&tool_args) {
            Ok(s) => s,
            Err(err) => return json_rpc_error(id, -32603, err),
        };

        let prompt_text = format!(
            "Evaluate my current LLM spend against configured daily, weekly, and monthly budget limits and active burn rate. Flag any limits nearing or over threshold, or note if limits are unset.\n\nBudget status JSON:\n{budget}\n\nBurn rate JSON:\n{burn}"
        );
        json_rpc_result(
            id,
            &json!({
                "description": "Assess spending pace against configured budgets",
                "messages": [{
                    "role": "user",
                    "content": { "type": "text", "text": prompt_text }
                }]
            }),
        )
    }

    fn tool_usage_today(&mut self, args: &Value) -> Result<String, String> {
        let provider = parse_opt_provider(args)?;
        let tz = self.config.timezone;
        let today = timestamp::today_in(tz);
        let since = today.pred_opt().or(Some(today));
        let loaded = self.load_entries(since, Some(today), provider)?;
        let val = build_usage_today_json(&loaded.entries, today, tz, loaded.pricing_available);
        serde_json::to_string_pretty(&val).map_err(|e| e.to_string())
    }

    fn tool_usage_period(&mut self, args: &Value) -> Result<String, String> {
        let (since, until) = parse_date_range(args)?;
        let period = parse_period_arg(args)?;
        let provider = parse_opt_provider(args)?;
        let tz = self.config.timezone;

        let loaded = self.load_entries(since, until, provider)?;
        let filtered = rollup::filter_by_date_in(loaded.entries, since, until, tz);
        let providers_found: Vec<String> = filtered
            .iter()
            .map(|r| r.provider.to_string())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let mut summaries = match period {
            "weekly" => rollup::aggregate_weekly_in(&filtered, tz),
            "monthly" => rollup::aggregate_monthly_in(&filtered, tz),
            _ => rollup::aggregate_daily_in(&filtered, tz),
        };

        let total_cost: f64 = summaries.iter().map(|s| s.total_cost).sum();
        let total_tokens: u64 = filtered.iter().map(Record::total_tokens).sum();
        let (mut unpriced_requests, mut unpriced_models, mut priced_coverage_pct) =
            rollup::summarize_unpriced(&summaries);
        if self.cli.no_cost || self.config.no_cost {
            rollup::clear_unpriced_counts(&mut summaries);
            unpriced_requests = 0;
            unpriced_models.clear();
            priced_coverage_pct = None;
        }

        let report = crate::types::Report {
            period: period.to_string(),
            generated_at: Utc::now(),
            providers_found,
            summaries,
            total_cost,
            total_tokens,
            unpriced_requests,
            unpriced_models,
            priced_coverage_pct,
            truncation_note: None,
        };
        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
    }

    fn tool_budget_status(&mut self, args: &Value) -> Result<String, String> {
        let provider = parse_opt_provider(args)?;
        let tz = self.config.timezone;
        let bound = timestamp::start_of_week_in(tz).min(timestamp::start_of_month_in(tz));
        let loaded = self.load_entries(Some(bound), None, provider)?;
        let val = build_budget_status_json(
            &loaded.entries,
            &self.config.budget,
            tz,
            loaded.pricing_available,
        );
        serde_json::to_string_pretty(&val).map_err(|e| e.to_string())
    }

    fn tool_session_cost(&mut self, args: &Value) -> Result<String, String> {
        let session_id = match args.get("session_id").and_then(Value::as_str) {
            Some(id) if !id.trim().is_empty() => id.trim(),
            _ => return Err("session_id must be a non-empty string".to_string()),
        };
        let (since, until) = parse_date_range(args)?;
        let provider = parse_opt_provider(args)?;
        let limit = parse_limit(args, DEFAULT_LIMIT)?;
        let tz = self.config.timezone;

        let loaded = self.load_entries(since, until, provider)?;
        let filtered = rollup::filter_by_date_in(loaded.entries, since, until, tz);
        let sessions = rollup::aggregate_by_session_in(&filtered, tz);

        let mut matched: Vec<_> = sessions
            .into_iter()
            .filter(|s| s.session_id.starts_with(session_id))
            .collect();
        if matched.is_empty() {
            return Err(format!("No session found matching '{session_id}'"));
        }
        matched.truncate(limit);

        let total_cost: f64 = matched.iter().map(|s| s.cost).sum();
        let total_tokens: u64 = matched.iter().map(|s| s.total_tokens).sum();

        let report = SessionReport {
            generated_at: Utc::now(),
            sessions: matched,
            total_cost,
            total_tokens,
        };
        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
    }

    fn tool_burn_rate(&mut self, args: &Value) -> Result<String, String> {
        let provider = parse_opt_provider(args)?;
        let window_minutes = parse_window_minutes(args)?;
        let tz = self.config.timezone;
        let today = timestamp::today_in(tz);
        let since = today.pred_opt().or(Some(today));

        let loaded = self.load_entries(since, Some(today), provider)?;
        let val = build_burn_rate_json(
            &loaded.entries,
            window_minutes,
            tz,
            loaded.pricing_available,
        );
        serde_json::to_string_pretty(&val).map_err(|e| e.to_string())
    }

    fn tool_list_sessions(&mut self, args: &Value) -> Result<String, String> {
        let (since, until) = parse_date_range(args)?;
        let provider = parse_opt_provider(args)?;
        let limit = parse_limit(args, DEFAULT_LIMIT)?;
        let sort = parse_session_sort(args)?;
        let tz = self.config.timezone;

        let loaded = self.load_entries(since, until, provider)?;
        let filtered = rollup::filter_by_date_in(loaded.entries, since, until, tz);
        let val = build_list_sessions_json(&filtered, tz, sort, limit, loaded.pricing_available);
        serde_json::to_string_pretty(&val).map_err(|e| e.to_string())
    }

    fn tool_model_breakdown(&mut self, args: &Value) -> Result<String, String> {
        let (since, until) = parse_date_range(args)?;
        let provider = parse_opt_provider(args)?;
        let group_by = parse_group_by(args)?;
        let limit = parse_limit(args, DEFAULT_BREAKDOWN_LIMIT)?;
        let tz = self.config.timezone;

        let loaded = self.load_entries(since, until, provider)?;
        let filtered = rollup::filter_by_date_in(loaded.entries, since, until, tz);
        let val =
            build_model_breakdown_json(&filtered, tz, group_by, limit, loaded.pricing_available);
        serde_json::to_string_pretty(&val).map_err(|e| e.to_string())
    }
}

fn tool_providers() -> Result<String, String> {
    let registry = SourceSet::new();
    let providers: Vec<Value> = registry
        .all()
        .into_iter()
        .map(|src| {
            let files = src.discover_files();
            let file_count = files.len();
            json!({
                "name": src.name(),
                "display_name": src.display_name(),
                "data_dir": src.data_dir().display().to_string(),
                "detected": file_count > 0,
                "file_count": file_count,
            })
        })
        .collect();
    let total_providers = providers.len();
    let detected_count = providers
        .iter()
        .filter(|p| p["detected"].as_bool() == Some(true))
        .count();

    serde_json::to_string_pretty(&json!({
        "providers": providers,
        "total_providers": total_providers,
        "detected_count": detected_count,
    }))
    .map_err(|e| e.to_string())
}

// ── Background Cache-Warming Watcher ───────────────────────────────────────

fn spawn_background_watcher(
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<()>, Condvar)>,
    poll_interval: Duration,
    subscriptions: Arc<Mutex<HashSet<String>>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let registry = SourceSet::new();
        let poll_interval = poll_interval.max(Duration::from_secs(1));
        let mut watch_dirs: Vec<PathBuf> = registry
            .all()
            .into_iter()
            .flat_map(Source::watch_dirs)
            .filter(|dir| dir.exists())
            .collect();
        watch_dirs.sort();
        watch_dirs.dedup();

        let (tx, rx) = std::sync::mpsc::channel();
        let debouncer = if watch_dirs.is_empty() {
            None
        } else {
            new_debouncer(Duration::from_millis(500), tx)
                .ok()
                .map(|mut deb| {
                    for dir in &watch_dirs {
                        let _ = deb.watcher().watch(dir, notify::RecursiveMode::Recursive);
                    }
                    deb
                })
        };

        let mut cache: Option<cache::Cache> = None;
        let mut versions_synced = false;

        while !stop.load(Ordering::Acquire) {
            if let Some(ref _deb) = debouncer {
                match wait_watcher_channel(&rx, &stop, poll_interval) {
                    ChannelWait::Event(has_changes) => {
                        if has_changes
                            && run_watcher_cycle(&registry, &mut cache, &mut versions_synced)
                            && !notify_subscribed_resources(&subscriptions, &writer)
                        {
                            break;
                        }
                    }
                    ChannelWait::Timeout => {
                        if run_watcher_cycle(&registry, &mut cache, &mut versions_synced)
                            && !notify_subscribed_resources(&subscriptions, &writer)
                        {
                            break;
                        }
                    }
                    ChannelWait::Stopped => break,
                }
            } else {
                wait_condvar(&wake, &stop, poll_interval);
                if stop.load(Ordering::Acquire) {
                    break;
                }
                if run_watcher_cycle(&registry, &mut cache, &mut versions_synced)
                    && !notify_subscribed_resources(&subscriptions, &writer)
                {
                    break;
                }
            }
        }
    })
}

enum ChannelWait {
    Event(bool),
    Timeout,
    Stopped,
}

fn wait_watcher_channel(
    rx: &std::sync::mpsc::Receiver<
        Result<Vec<notify_debouncer_mini::DebouncedEvent>, notify::Error>,
    >,
    stop: &Arc<AtomicBool>,
    timeout: Duration,
) -> ChannelWait {
    let chunk = Duration::from_millis(25);
    let mut elapsed = Duration::ZERO;
    while elapsed < timeout {
        if stop.load(Ordering::Acquire) {
            return ChannelWait::Stopped;
        }
        let wait_slice = chunk.min(timeout.saturating_sub(elapsed));
        match rx.recv_timeout(wait_slice) {
            Ok(Ok(events)) => {
                let any_change = events
                    .iter()
                    .any(|ev| matches!(ev.kind, DebouncedEventKind::Any));
                return ChannelWait::Event(any_change);
            }
            Ok(Err(_)) => return ChannelWait::Event(false),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => elapsed += wait_slice,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return ChannelWait::Stopped,
        }
    }
    ChannelWait::Timeout
}

fn wait_condvar(wake: &Arc<(Mutex<()>, Condvar)>, stop: &Arc<AtomicBool>, timeout: Duration) {
    if let Ok(guard) = wake.0.lock() {
        if !stop.load(Ordering::Acquire) {
            let _ = wake.1.wait_timeout(guard, timeout);
        }
    }
}

fn run_watcher_cycle(
    registry: &SourceSet,
    cache_slot: &mut Option<cache::Cache>,
    versions_synced: &mut bool,
) -> bool {
    if cache_slot.is_none() {
        let Ok(c) = cache::Cache::open_with_busy_timeout(Duration::from_secs(2)) else {
            return false;
        };
        *cache_slot = Some(c);
        *versions_synced = false;
    }

    let Some(cache) = cache_slot.as_mut() else {
        return false;
    };

    if !*versions_synced {
        for provider in registry.all() {
            let _ = cache.sync_parser_version(provider.name(), provider.parser_version());
        }
        *versions_synced = true;
    }

    if let Ok(changed) = sync_changed_files(registry, cache) {
        changed
    } else {
        *cache_slot = None;
        *versions_synced = false;
        false
    }
}

fn sync_changed_files(registry: &SourceSet, cache: &mut cache::Cache) -> anyhow::Result<bool> {
    let cached_mtimes = cache.cached_file_mtimes()?;
    let discovered = registry.discover_all();

    let mut discovered_files = HashSet::new();
    let mut files_to_parse: Vec<(&dyn Source, PathBuf, i64)> = Vec::new();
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
        let _ = cache.set_last_discovery();
        return Ok(false);
    }

    let parsed: Vec<_> = files_to_parse
        .par_iter()
        .filter_map(|(provider, file, mtime)| {
            provider.parse_file(file).ok().map(|entries| {
                (
                    provider.name(),
                    file.as_path(),
                    *mtime,
                    dedup::deduplicate(entries),
                )
            })
        })
        .collect();

    if parsed.is_empty() {
        let _ = cache.set_last_discovery();
        return Ok(false);
    }

    cache.write_file_entries(&parsed)?;
    Ok(true)
}

fn notify_subscribed_resources(
    subscriptions: &Arc<Mutex<HashSet<String>>>,
    writer: &Arc<Mutex<Box<dyn Write + Send>>>,
) -> bool {
    let uris: Vec<String> = match subscriptions.lock() {
        Ok(guard) => {
            let mut list: Vec<String> = guard.iter().cloned().collect();
            list.sort();
            list
        }
        Err(_) => return true,
    };
    for uri in uris {
        let notification = json!({
            "jsonrpc": "2.0",
            "method": "notifications/resources/updated",
            "params": { "uri": uri }
        });
        if let Err(err) = write_json_line(writer, &notification) {
            if err.kind() == ErrorKind::BrokenPipe {
                return false;
            }
        }
    }
    true
}

// ── Protocol Response Builders ─────────────────────────────────────────────

#[must_use]
fn json_rpc_result(id: &Value, result: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

#[must_use]
fn json_rpc_error(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into()
        }
    })
}

#[must_use]
fn handle_initialize(id: &Value, params: &Value) -> Value {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    let version = requested
        .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
        .unwrap_or("2024-11-05");

    json_rpc_result(
        id,
        &json!({
            "protocolVersion": version,
            "capabilities": {
                "tools": { "listChanged": false },
                "resources": { "subscribe": true, "listChanged": false },
                "prompts": { "listChanged": false }
            },
            "serverInfo": {
                "name": "tokemon",
                "version": env!("CARGO_PKG_VERSION")
            },
            "instructions": "Query local LLM token usage, USD costs, active burn rates, session breakdowns, configured budgets, and detected providers via read-only tools and live tokemon:// resources."
        }),
    )
}

#[must_use]
fn read_only_tool(name: &str, description: &str, input_schema: &Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    })
}

#[must_use]
fn usage_tool_specs() -> [Value; 4] {
    [
        read_only_tool(
            "get_usage_today",
            "Get today's token usage, USD cost, cache hit %, top models, and active burn rate",
            &json!({
                "type": "object",
                "properties": {
                    "provider": { "type": "string", "description": "Filter by provider ID (e.g. claude-code, codex)" }
                }
            }),
        ),
        read_only_tool(
            "get_usage_period",
            "Get token usage and cost summaries for a date range and period granularity",
            &json!({
                "type": "object",
                "properties": {
                    "since": { "type": "string", "description": "Start date (YYYY-MM-DD)" },
                    "until": { "type": "string", "description": "End date (YYYY-MM-DD)" },
                    "period": { "type": "string", "enum": ["daily", "weekly", "monthly"], "description": "Aggregation period (default: daily)" },
                    "provider": { "type": "string", "description": "Filter by provider ID" }
                }
            }),
        ),
        read_only_tool(
            "get_budget_status",
            "Get current spend vs configured daily, weekly, and monthly budget limits",
            &json!({
                "type": "object",
                "properties": {
                    "provider": { "type": "string", "description": "Filter by provider ID" }
                }
            }),
        ),
        read_only_tool(
            "get_session_cost",
            "Get token usage and USD cost for a specific session (by full ID or non-empty prefix)",
            &json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Non-empty session ID or prefix" },
                    "since": { "type": "string", "description": "Optional start date (YYYY-MM-DD)" },
                    "until": { "type": "string", "description": "Optional end date (YYYY-MM-DD)" },
                    "provider": { "type": "string", "description": "Filter by provider ID" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Max matched sessions (default: 20)" }
                },
                "required": ["session_id"]
            }),
        ),
    ]
}

#[must_use]
fn analysis_tool_specs() -> [Value; 4] {
    [
        read_only_tool(
            "get_burn_rate",
            "Get gap-trimmed active-time burn rate ($/hr, tokens/min) and today's active pace",
            &json!({
                "type": "object",
                "properties": {
                    "provider": { "type": "string", "description": "Filter by provider ID" },
                    "window_minutes": { "type": "integer", "minimum": 1, "maximum": 1440, "description": "Rolling window in minutes (default: 60)" }
                }
            }),
        ),
        read_only_tool(
            "list_sessions",
            "List recorded sessions sorted by cost, recency, or total tokens",
            &json!({
                "type": "object",
                "properties": {
                    "since": { "type": "string", "description": "Start date (YYYY-MM-DD)" },
                    "until": { "type": "string", "description": "End date (YYYY-MM-DD)" },
                    "provider": { "type": "string", "description": "Filter by provider ID" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Max sessions to return (default: 20)" },
                    "sort": { "type": "string", "enum": ["cost", "recent", "tokens"], "description": "Sort order (default: cost)" }
                }
            }),
        ),
        read_only_tool(
            "get_model_breakdown",
            "Get cost, tokens, requests, cache hit %, and thinking tokens grouped by model or client",
            &json!({
                "type": "object",
                "properties": {
                    "since": { "type": "string", "description": "Start date (YYYY-MM-DD)" },
                    "until": { "type": "string", "description": "End date (YYYY-MM-DD)" },
                    "provider": { "type": "string", "description": "Filter by provider ID" },
                    "group_by": { "type": "string", "enum": ["model", "model-client", "client"], "description": "Grouping mode (default: model-client)" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Max rows to return (default: 25)" }
                }
            }),
        ),
        read_only_tool(
            "get_providers",
            "List all registered local providers, detection status, log directories, and file counts",
            &json!({
                "type": "object",
                "properties": {}
            }),
        ),
    ]
}

#[must_use]
fn handle_tools_list(id: &Value) -> Value {
    let mut tools = Vec::with_capacity(8);
    tools.extend(usage_tool_specs());
    tools.extend(analysis_tool_specs());
    json_rpc_result(id, &json!({ "tools": tools }))
}

#[must_use]
fn handle_resources_list(id: &Value) -> Value {
    let resources: Vec<Value> = KNOWN_RESOURCES
        .iter()
        .map(|(uri, name, desc)| {
            json!({
                "uri": uri,
                "name": name,
                "description": desc,
                "mimeType": "application/json"
            })
        })
        .collect();
    json_rpc_result(id, &json!({ "resources": resources }))
}

#[must_use]
fn handle_prompts_list(id: &Value) -> Value {
    json_rpc_result(
        id,
        &json!({
            "prompts": [
                {
                    "name": "cost_summary",
                    "description": "Summarize token usage, spend, velocity, and top cost drivers",
                    "arguments": [
                        {
                            "name": "period",
                            "description": "Time scope: today (default), week, or month",
                            "required": false
                        },
                        {
                            "name": "provider",
                            "description": "Optional provider ID filter",
                            "required": false
                        }
                    ]
                },
                {
                    "name": "budget_check",
                    "description": "Assess current spend against daily, weekly, and monthly budget limits",
                    "arguments": [
                        {
                            "name": "provider",
                            "description": "Optional provider ID filter",
                            "required": false
                        }
                    ]
                }
            ]
        }),
    )
}

// ── Argument Validation & Pure Payload Builders ────────────────────────────

fn parse_opt_date(args: &Value, key: &str) -> Result<Option<NaiveDate>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => text
            .parse::<NaiveDate>()
            .map(Some)
            .map_err(|_| format!("Invalid date format for '{key}': {text}")),
        Some(_) => Err(format!(
            "Invalid type for '{key}': expected YYYY-MM-DD string"
        )),
    }
}

fn parse_date_range(args: &Value) -> Result<(Option<NaiveDate>, Option<NaiveDate>), String> {
    let since = parse_opt_date(args, "since")?;
    let until = parse_opt_date(args, "until")?;
    if let (Some(start), Some(end)) = (since, until) {
        if start > end {
            return Err(format!(
                "Invalid date range: 'since' ({start}) is after 'until' ({end})"
            ));
        }
    }
    Ok((since, until))
}

fn parse_period_arg(args: &Value) -> Result<&'static str, String> {
    match args.get("period") {
        None | Some(Value::Null) => Ok("daily"),
        Some(Value::String(period)) => match period.as_str() {
            "daily" => Ok("daily"),
            "weekly" => Ok("weekly"),
            "monthly" => Ok("monthly"),
            other => Err(format!(
                "Invalid period '{other}': expected 'daily', 'weekly', or 'monthly'"
            )),
        },
        Some(_) => Err("Invalid type for 'period': expected string".to_string()),
    }
}

fn parse_opt_provider(args: &Value) -> Result<Option<Vec<String>>, String> {
    match args.get("provider") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(name)) => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                Err("'provider' must not be empty".to_string())
            } else {
                Ok(Some(vec![trimmed.to_string()]))
            }
        }
        Some(_) => Err("Invalid type for 'provider': expected string".to_string()),
    }
}

fn parse_limit(args: &Value, default: usize) -> Result<usize, String> {
    match args.get("limit") {
        None | Some(Value::Null) => Ok(default),
        Some(val) => {
            let Some(n) = val.as_u64() else {
                return Err("'limit' must be a positive integer".to_string());
            };
            if n == 0 {
                return Err("'limit' must be at least 1".to_string());
            }
            Ok(usize::try_from(n).unwrap_or(MAX_LIMIT).clamp(1, MAX_LIMIT))
        }
    }
}

fn parse_window_minutes(args: &Value) -> Result<i64, String> {
    match args.get("window_minutes") {
        None | Some(Value::Null) => Ok(DEFAULT_BURN_WINDOW_MINS),
        Some(val) => {
            let Some(n) = val.as_i64() else {
                return Err("'window_minutes' must be an integer between 1 and 1440".to_string());
            };
            if !(1..=MAX_BURN_WINDOW_MINS).contains(&n) {
                return Err(format!(
                    "'window_minutes' ({n}) must be between 1 and {MAX_BURN_WINDOW_MINS}"
                ));
            }
            Ok(n)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionSort {
    Cost,
    Recent,
    Tokens,
}

fn parse_session_sort(args: &Value) -> Result<SessionSort, String> {
    match args.get("sort") {
        None | Some(Value::Null) => Ok(SessionSort::Cost),
        Some(Value::String(sort)) => match sort.as_str() {
            "cost" => Ok(SessionSort::Cost),
            "recent" => Ok(SessionSort::Recent),
            "tokens" => Ok(SessionSort::Tokens),
            other => Err(format!(
                "Invalid sort '{other}': expected 'cost', 'recent', or 'tokens'"
            )),
        },
        Some(_) => Err("Invalid type for 'sort': expected string".to_string()),
    }
}

fn parse_group_by(args: &Value) -> Result<GroupBy, String> {
    match args.get("group_by") {
        None | Some(Value::Null) => Ok(GroupBy::ModelClient),
        Some(Value::String(mode)) => match mode.as_str() {
            "model" => Ok(GroupBy::Model),
            "model-client" => Ok(GroupBy::ModelClient),
            "client" => Ok(GroupBy::Client),
            other => Err(format!(
                "Invalid group_by '{other}': expected 'model', 'model-client', or 'client'"
            )),
        },
        Some(_) => Err("Invalid type for 'group_by': expected string".to_string()),
    }
}

#[must_use]
fn round_usd(cost: f64) -> f64 {
    (cost * 10_000.0).round() / 10_000.0
}

#[must_use]
fn round_pct(pct: f64) -> f64 {
    (pct * 10.0).round() / 10.0
}

#[must_use]
fn burn_rate_to_json(rate: &BurnRate) -> Value {
    json!({
        "active": rate.is_active(),
        "cost_per_hour": round_usd(rate.cost_per_hour),
        "tokens_per_min": rate.tokens_per_min.round(),
        "window_tokens": rate.window_tokens,
        "window_cost": round_usd(rate.window_cost),
        "active_secs": rate.active_secs,
        "formatted": pacemaker::format_burn_rate(rate),
    })
}

#[must_use]
fn build_usage_today_json(
    entries: &[Record],
    today: NaiveDate,
    tz: TimezoneMode,
    pricing_available: bool,
) -> Value {
    let today_refs: Vec<&Record> = entries
        .iter()
        .filter(|rec| timestamp::date_for(rec.timestamp, tz) == today)
        .collect();

    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;
    let mut cache_read_tokens = 0u64;
    let mut cache_write_tokens = 0u64;
    let mut thinking_tokens = 0u64;
    let mut total_tokens = 0u64;
    let mut total_cost = 0.0f64;
    let mut providers_seen = BTreeSet::new();

    for rec in &today_refs {
        input_tokens += rec.input_tokens;
        output_tokens += rec.output_tokens;
        cache_read_tokens += rec.cache_read_tokens;
        cache_write_tokens += rec
            .cache_creation_tokens
            .saturating_add(rec.cache_creation_1h_tokens);
        thinking_tokens += rec.thinking_tokens;
        total_tokens += rec.total_tokens();
        total_cost += rec.cost_usd.unwrap_or(0.0);
        providers_seen.insert(rec.provider.to_string());
    }

    let daily_summaries = rollup::aggregate_daily_refs_in(&today_refs, tz);
    let models = build_model_rows(
        &daily_summaries,
        GroupBy::ModelClient,
        DEFAULT_BREAKDOWN_LIMIT,
    );
    let burn_rate = pacemaker::compute_burn_rate(entries);
    let hit_pct = cache_hit_pct(input_tokens, cache_read_tokens, cache_write_tokens).map(round_pct);
    let providers_found: Vec<String> = providers_seen.into_iter().collect();

    json!({
        "date": today.to_string(),
        "requests": today_refs.len(),
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "cache_read_tokens": cache_read_tokens,
        "cache_write_tokens": cache_write_tokens,
        "thinking_tokens": thinking_tokens,
        "total_tokens": total_tokens,
        "cache_hit_pct": hit_pct,
        "cost_usd": round_usd(total_cost),
        "providers_found": providers_found,
        "models": models,
        "burn_rate": burn_rate_to_json(&burn_rate),
        "pricing_available": pricing_available,
    })
}

#[must_use]
fn build_budget_status_json(
    entries: &[Record],
    budget: &BudgetConfig,
    tz: TimezoneMode,
    pricing_available: bool,
) -> Value {
    let status = pacemaker::evaluate_in(entries, budget, tz);
    let to_json = |bp: &pacemaker::BudgetPeriod| {
        let pct = if bp.limit > 0.0 {
            (bp.spent / bp.limit * 100.0).round()
        } else {
            0.0
        };
        let remaining = round_usd((bp.limit - bp.spent).max(0.0));
        json!({
            "spent": round_usd(bp.spent),
            "limit": bp.limit,
            "remaining": remaining,
            "percent": pct,
            "over_budget": bp.limit > 0.0 && bp.spent >= bp.limit,
            "projected_spend": bp.projected_spend.map(round_usd),
            "pace_status": bp.pace_status,
        })
    };
    let tz_label = match tz {
        TimezoneMode::Utc => "utc",
        TimezoneMode::Local => "local",
        TimezoneMode::Iana(iana) => iana.name(),
    };
    json!({
        "daily": status.daily.as_ref().map(to_json),
        "weekly": status.weekly.as_ref().map(to_json),
        "monthly": status.monthly.as_ref().map(to_json),
        "workdays_only": status.workdays_only,
        "timezone": tz_label,
        "pricing_available": pricing_available,
    })
}

#[must_use]
fn build_burn_rate_json(
    entries: &[Record],
    window_minutes: i64,
    tz: TimezoneMode,
    pricing_available: bool,
) -> Value {
    let live = pacemaker::compute_burn_rate_at(
        entries,
        Utc::now(),
        chrono::Duration::minutes(window_minutes),
    );
    let today_pace = pacemaker::compute_today_active_pace(entries, tz);

    json!({
        "window_minutes": window_minutes,
        "active": live.is_active(),
        "cost_per_hour": round_usd(live.cost_per_hour),
        "tokens_per_min": live.tokens_per_min.round(),
        "window_tokens": live.window_tokens,
        "window_cost": round_usd(live.window_cost),
        "active_secs": live.active_secs,
        "formatted": pacemaker::format_burn_rate(&live),
        "today_active_pace": burn_rate_to_json(&today_pace),
        "pricing_available": pricing_available,
    })
}

#[must_use]
fn build_list_sessions_json(
    entries: &[Record],
    tz: TimezoneMode,
    sort: SessionSort,
    limit: usize,
    pricing_available: bool,
) -> Value {
    let mut sessions = rollup::aggregate_by_session_in(entries, tz);
    match sort {
        SessionSort::Cost => {}
        SessionSort::Recent => sessions.sort_by(|a, b| {
            b.date
                .cmp(&a.date)
                .then_with(|| b.cost.total_cmp(&a.cost))
                .then_with(|| a.session_id.cmp(&b.session_id))
        }),
        SessionSort::Tokens => sessions.sort_by(|a, b| {
            b.total_tokens
                .cmp(&a.total_tokens)
                .then_with(|| b.cost.total_cmp(&a.cost))
                .then_with(|| a.session_id.cmp(&b.session_id))
        }),
    }

    let total_matching_sessions = sessions.len();
    let total_cost: f64 = sessions.iter().map(|s| s.cost).sum();
    let total_tokens: u64 = sessions.iter().map(|s| s.total_tokens).sum();
    sessions.truncate(limit);

    let session_json: Vec<Value> = sessions.iter().map(session_summary_to_json).collect();

    json!({
        "generated_at": Utc::now(),
        "total_matching_sessions": total_matching_sessions,
        "total_cost": round_usd(total_cost),
        "total_tokens": total_tokens,
        "pricing_available": pricing_available,
        "sessions": session_json,
    })
}

#[must_use]
fn session_summary_to_json(summary: &SessionSummary) -> Value {
    let hit_pct = cache_hit_pct(
        summary.input_tokens,
        summary.cache_read_tokens,
        summary.cache_creation_tokens,
    )
    .map(round_pct);
    json!({
        "session_id": summary.session_id,
        "date": summary.date,
        "client": summary.client,
        "dominant_model": summary.dominant_model,
        "input_tokens": summary.input_tokens,
        "output_tokens": summary.output_tokens,
        "cache_read_tokens": summary.cache_read_tokens,
        "cache_creation_tokens": summary.cache_creation_tokens,
        "thinking_tokens": summary.thinking_tokens,
        "total_tokens": summary.total_tokens,
        "cache_hit_pct": hit_pct,
        "cost": round_usd(summary.cost),
    })
}

#[must_use]
fn build_model_rows(
    summaries: &[crate::types::PeriodSummary],
    group_by: GroupBy,
    limit: usize,
) -> Vec<Value> {
    let mut rows: Vec<ModelUsage> = rollup::aggregate_summaries_to_models(summaries, group_by);
    rows.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| b.total_tokens().cmp(&a.total_tokens()))
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.provider.cmp(&b.provider))
    });
    rows.truncate(limit);

    rows.into_iter()
        .map(|mu| {
            let total = mu.total_tokens();
            let hit_pct = cache_hit_pct(
                mu.input_tokens,
                mu.cache_read_tokens,
                mu.cache_creation_tokens,
            )
            .map(round_pct);
            let display_name = if mu.model.is_empty() {
                String::new()
            } else {
                display::display_model(&mu.model)
            };
            let api_provider = if mu.model.is_empty() {
                ""
            } else {
                display::infer_api_provider(mu.effective_raw_model())
            };
            let client = if mu.provider.is_empty() {
                String::new()
            } else {
                display::display_client(&mu.provider).into_owned()
            };
            json!({
                "model": mu.model,
                "display_model": display_name,
                "api_provider": api_provider,
                "client": client,
                "requests": mu.request_count,
                "input_tokens": mu.input_tokens,
                "output_tokens": mu.output_tokens,
                "cache_read_tokens": mu.cache_read_tokens,
                "cache_write_tokens": mu.cache_creation_tokens,
                "thinking_tokens": mu.thinking_tokens,
                "total_tokens": total,
                "cache_hit_pct": hit_pct,
                "cost_usd": round_usd(mu.cost_usd),
            })
        })
        .collect()
}

#[must_use]
fn build_model_breakdown_json(
    entries: &[Record],
    tz: TimezoneMode,
    group_by: GroupBy,
    limit: usize,
    pricing_available: bool,
) -> Value {
    let summaries = rollup::aggregate_daily_in(entries, tz);
    let total_cost: f64 = summaries.iter().map(|s| s.total_cost).sum();
    let total_tokens: u64 = entries.iter().map(Record::total_tokens).sum();
    let all_models = rollup::aggregate_summaries_to_models(&summaries, group_by);
    let total_models = all_models.len();
    let models = build_model_rows(&summaries, group_by, limit);

    json!({
        "group_by": group_by.label(),
        "total_models": total_models,
        "total_cost": round_usd(total_cost),
        "total_tokens": total_tokens,
        "pricing_available": pricing_available,
        "models": models,
    })
}

fn file_modified_time(path: &std::path::Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use chrono::{Duration, TimeZone};
    use clap::Parser;

    use super::*;

    fn test_server(watch_enabled: bool) -> McpServer {
        let cli = Cli::try_parse_from(["tokemon", "mcp", "--offline", "--no-cost"])
            .expect("parse test cli");
        McpServer::with_writer(
            &cli,
            &Config::default(),
            watch_enabled,
            5,
            Box::new(Vec::<u8>::new()),
        )
    }

    fn sample_record(
        ts: chrono::DateTime<Utc>,
        model: &str,
        session: Option<&str>,
        cost: f64,
    ) -> Record {
        Record {
            timestamp: ts,
            provider: Cow::Borrowed("claude-code"),
            model: Some(model.to_string()),
            input_tokens: 1000,
            output_tokens: 500,
            cache_read_tokens: 2000,
            cache_creation_tokens: 500,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 100,
            cost_usd: Some(cost),
            message_id: None,
            request_id: None,
            session_id: session.map(str::to_string),
        }
    }

    #[test]
    fn json_rpc_protocol_handles_parse_invalid_notification_and_ping() {
        let mut server = test_server(false);

        let parse_err = server.handle_line("{not valid").expect("parse error reply");
        assert_eq!(parse_err["error"]["code"], -32700);
        assert_eq!(parse_err["id"], Value::Null);

        let non_obj = server.handle_line("[1, 2]").expect("invalid request reply");
        assert_eq!(non_obj["error"]["code"], -32600);

        let missing_method = server
            .handle_line(r#"{"jsonrpc":"2.0","id":7}"#)
            .expect("missing method reply");
        assert_eq!(missing_method["error"]["code"], -32600);
        assert_eq!(missing_method["id"], 7);

        // Notifications (no "id") must never receive a response, even unknown ones
        assert_eq!(
            server.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#),
            None
        );
        assert_eq!(
            server.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
            None
        );

        let ping = server
            .handle_line(r#"{"jsonrpc":"2.0","id":11,"method":"ping"}"#)
            .expect("ping reply");
        assert_eq!(ping["id"], 11);
        assert_eq!(ping["result"], json!({}));

        let missing_method_resp = server
            .handle_line(r#"{"jsonrpc":"2.0","id":12,"method":"unknown/op"}"#)
            .expect("method not found");
        assert_eq!(missing_method_resp["error"]["code"], -32601);
    }

    #[test]
    fn initialize_negotiates_version_and_tools_list_includes_annotations() {
        let mut server = test_server(false);

        let v25 = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            )
            .expect("init reply");
        assert_eq!(v25["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(
            v25["result"]["capabilities"]["resources"]["subscribe"],
            true
        );

        let fallback = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#,
            )
            .expect("init fallback");
        assert_eq!(fallback["result"]["protocolVersion"], "2024-11-05");

        let tools = server
            .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#)
            .expect("tools list");
        let arr = tools["result"]["tools"].as_array().expect("tools array");
        assert_eq!(arr.len(), 8);
        for tool in arr {
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
            assert_eq!(tool["annotations"]["destructiveHint"], false);
        }
    }

    #[test]
    fn resources_and_prompts_list_subscribe_and_validate_uris() {
        let mut server = test_server(false);

        let res_list = server
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"resources/list"}"#)
            .expect("resources list");
        assert_eq!(res_list["result"]["resources"].as_array().unwrap().len(), 6);

        let bad_uri = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"tokemon://nope"}}"#,
            )
            .expect("bad uri");
        assert_eq!(bad_uri["error"]["code"], -32602);

        let bad_sub = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":3,"method":"resources/subscribe","params":{"uri":"tokemon://nope"}}"#,
            )
            .expect("bad sub");
        assert_eq!(bad_sub["error"]["code"], -32602);

        let sub = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":4,"method":"resources/subscribe","params":{"uri":"tokemon://usage/today"}}"#,
            )
            .expect("sub ok");
        assert_eq!(sub["result"], json!({}));
        assert!(server
            .subscriptions
            .lock()
            .unwrap()
            .contains(RESOURCE_USAGE_TODAY));

        let unsub = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":5,"method":"resources/unsubscribe","params":{"uri":"tokemon://usage/today"}}"#,
            )
            .expect("unsub ok");
        assert_eq!(unsub["result"], json!({}));
        assert!(server.subscriptions.lock().unwrap().is_empty());

        let prompts = server
            .handle_line(r#"{"jsonrpc":"2.0","id":6,"method":"prompts/list"}"#)
            .expect("prompts list");
        assert_eq!(prompts["result"]["prompts"].as_array().unwrap().len(), 2);

        let bad_prompt = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":7,"method":"prompts/get","params":{"name":"missing"}}"#,
            )
            .expect("unknown prompt");
        assert_eq!(bad_prompt["error"]["code"], -32602);
    }

    #[test]
    fn tools_call_rejects_invalid_arguments_explicitly() {
        let mut server = test_server(false);

        let empty_sess = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_session_cost","arguments":{"session_id":"   "}}}"#,
            )
            .expect("empty session error");
        assert_eq!(empty_sess["result"]["isError"], true);

        let bad_period = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_usage_period","arguments":{"period":"yearly"}}}"#,
            )
            .expect("invalid period error");
        assert_eq!(bad_period["result"]["isError"], true);

        let reversed_dates = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_usage_period","arguments":{"since":"2026-05-10","until":"2026-05-01"}}}"#,
            )
            .expect("reversed dates error");
        assert_eq!(reversed_dates["result"]["isError"], true);

        let bad_sort = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_sessions","arguments":{"sort":"alphabetical"}}}"#,
            )
            .expect("bad sort error");
        assert_eq!(bad_sort["result"]["isError"], true);

        let bad_group = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_model_breakdown","arguments":{"group_by":"year"}}}"#,
            )
            .expect("bad group_by error");
        assert_eq!(bad_group["result"]["isError"], true);

        let bad_window = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"get_burn_rate","arguments":{"window_minutes":9999}}}"#,
            )
            .expect("bad window_minutes error");
        assert_eq!(bad_window["result"]["isError"], true);
    }

    #[test]
    fn payload_builders_compute_metrics_and_preserve_subcent_precision() {
        let now = Utc::now();
        let today = timestamp::today_in(TimezoneMode::Utc);
        let ts_today = Utc
            .from_utc_datetime(&today.and_hms_opt(12, 0, 0).unwrap())
            .min(now);
        let records = vec![
            sample_record(ts_today, "claude-sonnet-4-6", Some("sess-alpha"), 0.0042),
            sample_record(
                ts_today - Duration::minutes(3),
                "claude-opus-4-6",
                Some("sess-beta"),
                2.50,
            ),
        ];

        let today_json = build_usage_today_json(&records, today, TimezoneMode::Utc, true);
        assert_eq!(today_json["cost_usd"], 2.5042);
        assert_eq!(today_json["requests"], 2);
        assert_eq!(today_json["total_tokens"], 8200);
        assert_eq!(today_json["pricing_available"], true);
        assert_eq!(today_json["models"].as_array().unwrap().len(), 2);

        let budget_cfg = BudgetConfig {
            daily: Some(10.0),
            weekly: Some(50.0),
            monthly: None,
            workdays_only: false,
        };
        let budget_json = build_budget_status_json(&records, &budget_cfg, TimezoneMode::Utc, true);
        assert_eq!(budget_json["daily"]["spent"], 2.5042);
        assert_eq!(budget_json["daily"]["remaining"], 7.4958);
        assert_eq!(budget_json["daily"]["over_budget"], false);
        assert!(budget_json["monthly"].is_null());

        // Exact 100% spend (spent == limit) must report over_budget: true
        let exact_budget_cfg = BudgetConfig {
            daily: Some(2.5042),
            weekly: None,
            monthly: None,
            workdays_only: false,
        };
        let exact_budget_json =
            build_budget_status_json(&records, &exact_budget_cfg, TimezoneMode::Utc, true);
        assert_eq!(exact_budget_json["daily"]["over_budget"], true);

        let sessions_json =
            build_list_sessions_json(&records, TimezoneMode::Utc, SessionSort::Cost, 10, true);
        assert_eq!(sessions_json["total_matching_sessions"], 2);
        assert_eq!(sessions_json["sessions"][0]["session_id"], "sess-beta");

        let breakdown_json =
            build_model_breakdown_json(&records, TimezoneMode::Utc, GroupBy::Model, 10, true);
        assert_eq!(breakdown_json["total_models"], 2);
        assert_eq!(breakdown_json["models"][0]["model"], "claude-opus-4-6");
    }

    #[test]
    fn format_client_config_covers_all_clients_and_rejects_unknown() {
        let generic = format_client_config("generic", "/usr/local/bin/tokemon", false).unwrap();
        let parsed: Value = serde_json::from_str(&generic).expect("valid JSON");
        assert_eq!(
            parsed["mcpServers"]["tokemon"]["command"],
            "/usr/local/bin/tokemon"
        );

        let desktop = format_client_config("claude-desktop", "/usr/bin/tokemon", true).unwrap();
        let desktop_json: Value = serde_json::from_str(&desktop).expect("valid JSON");
        assert_eq!(desktop_json["client"], "claude-desktop");

        let code = format_client_config("claude-code", "/opt/my bin/tokemon", false).unwrap();
        assert_eq!(code, "claude mcp add tokemon -- '/opt/my bin/tokemon' mcp");

        let codex = format_client_config("codex", "C:\\bin\\tokemon.exe", false).unwrap();
        assert!(codex.contains("[mcp_servers.tokemon]"));
        assert!(codex.contains("C:\\\\bin\\\\tokemon.exe"));

        assert!(format_client_config("unknown-client", "tokemon", false).is_err());
    }

    #[test]
    fn watcher_lifecycle_shuts_down_cleanly_on_drop() {
        let mut server = test_server(true);
        assert_eq!(
            server.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
            None
        );
        assert!(server.watcher.is_some());
        server.shutdown_watcher();
        assert!(server.watcher.is_none());
    }
}
