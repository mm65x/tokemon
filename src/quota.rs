//! Subscription quota snapshots (rolling 5-hour and weekly limits).
//!
//! Quota is *not* token spend: it is the share of a plan's rate-limit window
//! that is still available. Two sources are supported, both through sanctioned
//! paths that never touch credentials:
//!
//! * **Codex** writes a `rate_limits` snapshot into its own session logs on
//!   every request, so the latest snapshot can be read locally and offline.
//! * **Antigravity** exposes its quota through its official CLI
//!   (`agy login --status` and `agy usage --json`), which uses its own sign-in.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long to wait for the `agy` CLI before giving up.
const AGY_TIMEOUT: Duration = Duration::from_secs(20);

/// Which rolling window a quota bucket measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaWindow {
    FiveHour,
    Weekly,
    Other,
}

impl QuotaWindow {
    /// Short label for compact displays.
    #[must_use]
    pub const fn short(self) -> &'static str {
        match self {
            Self::FiveHour => "5h",
            Self::Weekly => "week",
            Self::Other => "win",
        }
    }

    /// Sort key placing shortest rolling window first (`5h` -> `week` -> `other`).
    const fn sort_rank(self) -> u8 {
        match self {
            Self::FiveHour => 0,
            Self::Weekly => 1,
            Self::Other => 2,
        }
    }

    fn from_minutes(minutes: u64) -> Self {
        match minutes {
            300 => Self::FiveHour,
            10_080 => Self::Weekly,
            _ => Self::Other,
        }
    }

    fn from_agy(window: &str) -> Self {
        match window.trim().to_ascii_lowercase().as_str() {
            "5h" | "five_hour" | "5-hour" => Self::FiveHour,
            "weekly" | "week" | "7d" => Self::Weekly,
            _ => Self::Other,
        }
    }
}

/// One limit window and how much of it is left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaBucket {
    pub window: QuotaWindow,
    /// Fraction of the window still available when observed (`0.0..=1.0`).
    pub remaining_fraction: f64,
    /// When the window resets, if known.
    pub reset_at: Option<DateTime<Utc>>,
}

/// A bucket evaluated at a point in time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BucketView {
    /// Remaining fraction to display (`1.0` once the window has reset).
    pub remaining_fraction: f64,
    /// The observed window has already reset, so the stored figure is stale.
    pub reset_since_observed: bool,
    /// Time until the next reset (`None` when unknown or already reset).
    pub resets_in: Option<chrono::Duration>,
}

impl QuotaBucket {
    /// Evaluate this bucket at `now`, handling windows that reset after the
    /// snapshot was taken.
    #[must_use]
    pub fn view_at(&self, now: DateTime<Utc>) -> BucketView {
        let remaining = self.remaining_fraction.clamp(0.0, 1.0);
        match self.reset_at {
            Some(reset) if reset <= now => BucketView {
                remaining_fraction: 1.0,
                reset_since_observed: true,
                resets_in: None,
            },
            Some(reset) => BucketView {
                remaining_fraction: remaining,
                reset_since_observed: false,
                resets_in: Some(reset - now),
            },
            None => BucketView {
                remaining_fraction: remaining,
                reset_since_observed: false,
                resets_in: None,
            },
        }
    }
}

/// A set of models that share the same limits (for example "Gemini Models").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaGroup {
    pub name: String,
    pub buckets: Vec<QuotaBucket>,
}

/// Everything known about one subscription at a point in time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    /// Stable identifier, e.g. `codex` or `antigravity`.
    pub source: String,
    /// Display name, e.g. `Codex`.
    pub display_name: String,
    pub groups: Vec<QuotaGroup>,
    /// When the underlying data was observed.
    pub observed_at: DateTime<Utc>,
}

/// Result of collecting quota from every detected subscription.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QuotaReport {
    pub snapshots: Vec<QuotaSnapshot>,
    /// Non-fatal problems (missing CLI, timeout, unparsable output).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

impl QuotaReport {
    /// Whether any quota snapshot or actionable provider status/error was collected.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn has_content(&self) -> bool {
        !self.snapshots.is_empty() || !self.errors.is_empty()
    }

    /// Return the provider whose error message indicates interactive sign-in is required.
    #[must_use]
    pub fn login_needed_provider(&self) -> Option<QuotaAuthProvider> {
        for err in &self.errors {
            if err.contains("sign-in required") {
                if err.starts_with("Antigravity:") {
                    return Some(QuotaAuthProvider::Antigravity);
                }
                if err.starts_with("Codex:") {
                    return Some(QuotaAuthProvider::Codex);
                }
            }
        }
        None
    }
}

/// Supported subscription quota provider for auth inspection and CLI sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaAuthProvider {
    Antigravity,
    Codex,
}

impl QuotaAuthProvider {
    /// Canonical lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Codex => "codex",
        }
    }

    /// Human-readable display label.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Antigravity => "Antigravity",
            Self::Codex => "Codex",
        }
    }

    /// Official CLI binary name used for interactive login.
    #[must_use]
    pub const fn cli_binary(self) -> &'static str {
        match self {
            Self::Antigravity => "agy",
            Self::Codex => "codex",
        }
    }
}

impl std::fmt::Display for QuotaAuthProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for QuotaAuthProvider {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "antigravity" | "agy" => Ok(Self::Antigravity),
            "codex" | "openai" => Ok(Self::Codex),
            other => Err(format!(
                "Unknown quota provider '{other}'. Expected `antigravity` (`agy`) or `codex`"
            )),
        }
    }
}

/// High-level authentication / detection state for a subscription quota source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaAuthState {
    /// Signed in via provider CLI.
    SignedIn,
    /// Provider CLI is installed, but interactive sign-in is required.
    SignInRequired,
    /// Quota is available directly from local session logs without CLI login.
    LocalLogsActive,
    /// Neither provider CLI nor local session quota logs were detected.
    NotDetected,
}

/// Status of one subscription quota source's CLI and authentication state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaAuthStatus {
    pub provider: QuotaAuthProvider,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_path: Option<String>,
    pub state: QuotaAuthState,
    pub supports_cli_login: bool,
    pub detail: String,
}

/// Format a remaining duration compactly, e.g. `4h39m`, `6d23h`, `12m`.
#[must_use]
pub fn format_reset_in(delta: chrono::Duration) -> String {
    let mins = delta.num_minutes().max(0);
    let (days, hours, minutes) = (mins / 1440, (mins % 1440) / 60, mins % 60);
    if days > 0 {
        format!("{days}d{hours}h")
    } else if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else {
        format!("{minutes}m")
    }
}

// ── Codex ────────────────────────────────────────────────────────────────

/// Parse one `rate_limits` JSON object into a quota group.
fn codex_group_from_rate_limits(limits: &Value) -> Option<QuotaGroup> {
    let mut buckets = Vec::new();
    for key in ["primary", "secondary"] {
        let Some(win) = limits.get(key).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used) = win.get("used_percent").and_then(Value::as_f64) else {
            continue;
        };
        let minutes = win
            .get("window_minutes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let reset_at = win
            .get("resets_at")
            .and_then(Value::as_i64)
            .and_then(|secs| Utc.timestamp_opt(secs, 0).single());
        buckets.push(QuotaBucket {
            window: QuotaWindow::from_minutes(minutes),
            remaining_fraction: (1.0 - used / 100.0).clamp(0.0, 1.0),
            reset_at,
        });
    }
    if buckets.is_empty() {
        return None;
    }
    sort_buckets(&mut buckets);
    let name = limits
        .get("limit_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("Codex")
        .to_string();
    Some(QuotaGroup { name, buckets })
}

/// Return the latest `(timestamp, rate_limits)` pair recorded in one log file.
fn last_rate_limits_in_file(path: &Path) -> Option<(DateTime<Utc>, Value)> {
    let file = std::fs::File::open(path).ok()?;
    let reader = BufReader::with_capacity(64 * 1024, file);
    let mut best: Option<(DateTime<Utc>, Value)> = None;
    for line in reader.lines().map_while(Result::ok) {
        if !line.contains("\"rate_limits\"") {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(limits) = value
            .pointer("/payload/rate_limits")
            .filter(|v| v.is_object())
            // Some limit pools report no windows at all; they must not hide a
            // real snapshot recorded earlier.
            .filter(|v| {
                ["primary", "secondary"]
                    .iter()
                    .any(|k| v.get(*k).is_some_and(Value::is_object))
            })
        else {
            continue;
        };
        let ts = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc));
        let Some(ts) = ts else { continue };
        if best.as_ref().is_none_or(|(prev, _)| ts >= *prev) {
            best = Some((ts, limits.clone()));
        }
    }
    best
}

/// Read the newest Codex quota snapshot from its session logs.
#[must_use]
pub fn codex_snapshot(codex_home: &Path) -> Option<QuotaSnapshot> {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> =
        crate::source::discover::walk_by_ext(&codex_home.join("sessions"), "jsonl", 4)
            .into_iter()
            .filter_map(|p| {
                let modified = std::fs::metadata(&p).ok()?.modified().ok()?;
                Some((modified, p))
            })
            .collect();
    files.sort_by_key(|entry| std::cmp::Reverse(entry.0));

    // Only the newest few files can hold the latest snapshot.
    let mut best: Option<(DateTime<Utc>, Value)> = None;
    for (_, path) in files.into_iter().take(3) {
        if let Some((ts, limits)) = last_rate_limits_in_file(&path) {
            if best.as_ref().is_none_or(|(prev, _)| ts >= *prev) {
                best = Some((ts, limits));
            }
        }
    }
    let (observed_at, limits) = best?;
    let group = codex_group_from_rate_limits(&limits)?;
    Some(QuotaSnapshot {
        source: "codex".to_string(),
        display_name: "Codex".to_string(),
        groups: vec![group],
        observed_at,
    })
}

// ── Antigravity ──────────────────────────────────────────────────────────

/// Parse the JSON printed by `agy -p "/usage" --output-format json`.
///
/// # Errors
/// Returns an error when the output is not the expected structure.
pub fn parse_agy_usage(output: &str, observed_at: DateTime<Utc>) -> Result<QuotaSnapshot, String> {
    let value = output
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .or_else(|| serde_json::from_str::<Value>(output.trim()).ok())
        .ok_or_else(|| "agy usage returned no JSON".to_string())?;
    if let Some(status) = value.get("status").and_then(Value::as_str) {
        if !status.eq_ignore_ascii_case("success") {
            return Err(format!("agy usage reported status {status}"));
        }
    }
    let groups = value
        .pointer("/command/data/groups")
        .and_then(Value::as_array)
        .ok_or_else(|| "agy usage JSON has no quota groups".to_string())?;

    let mut out = Vec::new();
    for group in groups {
        let name = group
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Models")
            .to_string();
        let buckets: Vec<QuotaBucket> =
            group
                .get("buckets")
                .and_then(Value::as_array)
                .map_or_else(Vec::new, |arr| {
                    arr.iter()
                        .filter_map(|b| {
                            let remaining = b.get("remaining_fraction").and_then(Value::as_f64)?;
                            let window = QuotaWindow::from_agy(
                                b.get("window").and_then(Value::as_str).unwrap_or(""),
                            );
                            let reset_at = b
                                .get("reset_time")
                                .and_then(Value::as_str)
                                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                                .map(|d| d.with_timezone(&Utc));
                            Some(QuotaBucket {
                                window,
                                remaining_fraction: remaining.clamp(0.0, 1.0),
                                reset_at,
                            })
                        })
                        .collect()
                });
        if !buckets.is_empty() {
            let mut buckets = buckets;
            sort_buckets(&mut buckets);
            out.push(QuotaGroup { name, buckets });
        }
    }
    if out.is_empty() {
        return Err("agy usage JSON contained no quota buckets".to_string());
    }
    Ok(QuotaSnapshot {
        source: "antigravity".to_string(),
        display_name: "Antigravity".to_string(),
        groups: out,
        observed_at,
    })
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// Check `agy login --status` so we never trigger an interactive browser login flow.
fn agy_login_status(agy: &Path) -> (bool, String) {
    let Ok(mut child) = Command::new(agy)
        .args(["login", "--status"])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return (false, "failed to launch `agy login --status`".to_string());
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut text = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_string(&mut text);
                }
                if text.trim().is_empty() {
                    if let Some(mut err) = child.stderr.take() {
                        let _ = err.read_to_string(&mut text);
                    }
                }
                let first_line = text.lines().next().unwrap_or("").trim().to_string();
                let detail = if first_line.is_empty() {
                    if status.success() {
                        "Signed in".to_string()
                    } else {
                        AGY_SIGN_IN_MESSAGE.to_string()
                    }
                } else {
                    first_line
                };
                return (status.success(), detail);
            }
            Ok(None) => {}
            Err(e) => return (false, format!("agy wait failed: {e}")),
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return (false, "`agy login --status` timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn agy_is_signed_in(agy: &Path) -> bool {
    agy_login_status(agy).0
}

/// Ask the installed `agy` CLI for the current Antigravity quota.
///
/// # Errors
/// Returns a message when the CLI is missing, signed out, times out, or fails.
pub fn fetch_antigravity() -> Result<QuotaSnapshot, String> {
    let agy = find_in_path("agy").ok_or_else(|| "agy CLI not found on PATH".to_string())?;
    if !agy_is_signed_in(&agy) {
        return Err(AGY_SIGN_IN_MESSAGE.to_string());
    }
    let mut child = Command::new(agy)
        .args(["usage", "--json"])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to run agy: {e}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "agy stdout unavailable".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "agy stderr unavailable".to_string())?;
    let spawn_reader = |mut stream: Box<dyn Read + Send>, buf: Arc<Mutex<Vec<u8>>>| {
        std::thread::spawn(move || {
            let mut chunk = [0_u8; 4096];
            while let Ok(n) = stream.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Ok(mut guard) = buf.lock() {
                    guard.extend_from_slice(&chunk[..n]);
                }
            }
        })
    };
    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stdout_reader = spawn_reader(Box::new(stdout), Arc::clone(&stdout_buf));
    let stderr_reader = spawn_reader(Box::new(stderr), Arc::clone(&stderr_buf));
    let snapshot = |buf: &Arc<Mutex<Vec<u8>>>| {
        buf.lock().map_or_else(
            |_| String::new(),
            |g| String::from_utf8_lossy(&g).into_owned(),
        )
    };

    let deadline = Instant::now() + AGY_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(e) => return Err(format!("agy wait failed: {e}")),
        }
        // An expired session makes `agy` wait for an interactive login; never block on it.
        if needs_sign_in(&snapshot(&stderr_buf)) || needs_sign_in(&snapshot(&stdout_buf)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AGY_SIGN_IN_MESSAGE.to_string());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("agy usage timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = stdout_reader.join();
    let _ = stderr_reader.join();
    let output = snapshot(&stdout_buf);
    let err_output = snapshot(&stderr_buf);
    if needs_sign_in(&err_output) || needs_sign_in(&output) {
        return Err(AGY_SIGN_IN_MESSAGE.to_string());
    }
    parse_agy_usage(&output, Utc::now())
}

const AGY_SIGN_IN_MESSAGE: &str = "sign-in required (run `tokemon quota login` or `:login`)";

/// Whether `agy` output is an interactive login prompt instead of usage data.
fn needs_sign_in(output: &str) -> bool {
    output.contains("Authentication required")
}

// ── Auth Status & Interactive Login ──────────────────────────────────────

/// Inspect CLI installation and authentication status for supported quota providers.
#[must_use]
pub fn auth_statuses() -> Vec<QuotaAuthStatus> {
    let has_codex_logs = codex_snapshot(&codex_home_dir()).is_some();
    let codex_cli = if is_sandboxed() {
        None
    } else {
        find_in_path(QuotaAuthProvider::Codex.cli_binary())
    };
    let (codex_state, codex_detail) = match (has_codex_logs, codex_cli.is_some()) {
        (true, _) => (
            QuotaAuthState::LocalLogsActive,
            format!(
                "Quota active from local session logs ({})",
                codex_home_dir().join("sessions").display()
            ),
        ),
        (false, true) => (
            QuotaAuthState::SignInRequired,
            "No local session quota logs yet; run `tokemon quota login codex` or start a Codex session".to_string(),
        ),
        (false, false) => (
            QuotaAuthState::NotDetected,
            "No ~/.codex/sessions logs or `codex` CLI detected".to_string(),
        ),
    };
    let codex_status = QuotaAuthStatus {
        provider: QuotaAuthProvider::Codex,
        display_name: QuotaAuthProvider::Codex.display_name().to_string(),
        cli_path: codex_cli.as_ref().map(|p| p.display().to_string()),
        state: codex_state,
        supports_cli_login: codex_cli.is_some(),
        detail: codex_detail,
    };

    let agy_cli = if is_sandboxed() {
        None
    } else {
        find_in_path(QuotaAuthProvider::Antigravity.cli_binary())
    };
    let agy_status = if let Some(ref agy) = agy_cli {
        let (signed_in, detail) = agy_login_status(agy);
        QuotaAuthStatus {
            provider: QuotaAuthProvider::Antigravity,
            display_name: QuotaAuthProvider::Antigravity.display_name().to_string(),
            cli_path: Some(agy.display().to_string()),
            state: if signed_in {
                QuotaAuthState::SignedIn
            } else {
                QuotaAuthState::SignInRequired
            },
            supports_cli_login: true,
            detail,
        }
    } else {
        QuotaAuthStatus {
            provider: QuotaAuthProvider::Antigravity,
            display_name: QuotaAuthProvider::Antigravity.display_name().to_string(),
            cli_path: None,
            state: QuotaAuthState::NotDetected,
            supports_cli_login: false,
            detail: "`agy` CLI not found on PATH".to_string(),
        }
    };

    vec![codex_status, agy_status]
}

/// Format [`QuotaAuthStatus`] entries as human-readable terminal text.
#[must_use]
pub fn format_auth_statuses(statuses: &[QuotaAuthStatus]) -> String {
    let mut out = String::new();
    for s in statuses {
        let badge = match s.state {
            QuotaAuthState::SignedIn => "signed in",
            QuotaAuthState::SignInRequired => "sign-in required",
            QuotaAuthState::LocalLogsActive => "active (local logs)",
            QuotaAuthState::NotDetected => "not detected",
        };
        let _ = writeln!(out, "{:<13} [{badge}]  {}", s.display_name, s.detail);
    }
    out
}

/// Choose which provider `tokemon quota login` should target when omitted on the CLI.
///
/// # Errors
/// Returns a descriptive error when no installed subscription CLI supports interactive login.
pub fn select_login_target(
    statuses: &[QuotaAuthStatus],
    explicit: Option<QuotaAuthProvider>,
) -> Result<QuotaAuthProvider, String> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    if let Some(needs_auth) = statuses
        .iter()
        .find(|s| s.supports_cli_login && s.state == QuotaAuthState::SignInRequired)
    {
        return Ok(needs_auth.provider);
    }
    if let Some(installed) = statuses.iter().find(|s| s.supports_cli_login) {
        return Ok(installed.provider);
    }
    Err(
        "No supported subscription CLI found on PATH (install `agy` for Antigravity; Codex quota is read automatically from ~/.codex/sessions)".to_string(),
    )
}

/// Delegate interactive login directly to the official provider CLI (`agy login` or `codex login`),
/// inheriting the user's terminal without intercepting or storing credentials.
///
/// # Errors
/// Returns an error when sandboxed, when the provider CLI is not installed, or when login fails.
pub fn run_login(explicit: Option<QuotaAuthProvider>, no_browser: bool) -> anyhow::Result<()> {
    if is_sandboxed() {
        anyhow::bail!("`tokemon quota login` is disabled when TOKEMON_HOME sandbox is active");
    }
    let statuses = auth_statuses();
    let target = select_login_target(&statuses, explicit).map_err(anyhow::Error::msg)?;
    match target {
        QuotaAuthProvider::Antigravity => {
            let agy = find_in_path("agy")
                .ok_or_else(|| anyhow::anyhow!("`agy` CLI not found on PATH"))?;
            let mut args = vec!["login"];
            if no_browser {
                args.push("--no-browser");
            }
            println!("Launching `agy {}`...", args.join(" "));
            let status = Command::new(agy)
                .args(&args)
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .status()?;
            if !status.success() {
                anyhow::bail!("`agy login` exited with {status}");
            }
            println!("Antigravity sign-in complete.");
            Ok(())
        }
        QuotaAuthProvider::Codex => {
            if let Some(codex) = find_in_path("codex") {
                println!("Launching `codex login`...");
                let status = Command::new(codex)
                    .arg("login")
                    .stdin(Stdio::inherit())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit())
                    .status()?;
                if !status.success() {
                    anyhow::bail!("`codex login` exited with {status}");
                }
                println!("Codex sign-in complete.");
                Ok(())
            } else if codex_snapshot(&codex_home_dir()).is_some() {
                println!(
                    "Codex quota is already active from local session logs ({}); no separate CLI login is needed.",
                    codex_home_dir().join("sessions").display()
                );
                Ok(())
            } else {
                anyhow::bail!(
                    "`codex` CLI not found on PATH and no ~/.codex/sessions logs detected"
                );
            }
        }
    }
}

// ── Collection ───────────────────────────────────────────────────────────

/// Options for [`collect`].
#[derive(Debug, Clone, Copy)]
pub struct CollectOptions {
    /// Query the `agy` CLI (network). Disabled when offline.
    pub include_antigravity: bool,
}

/// Home directory of Codex, honoring `CODEX_HOME`.
#[must_use]
pub fn codex_home_dir() -> PathBuf {
    crate::source::codex::codex_home_dir()
}

/// Whether the process runs in an isolated sandbox (`TOKEMON_HOME` set).
#[must_use]
pub fn is_sandboxed() -> bool {
    std::env::var_os("TOKEMON_HOME").is_some()
}

/// Collect quota from every detected subscription.
#[must_use]
pub fn collect(opts: CollectOptions) -> QuotaReport {
    let mut report = QuotaReport::default();
    if let Some(snap) = codex_snapshot(&codex_home_dir()) {
        report.snapshots.push(snap);
    }
    // Sandboxed runs never shell out to a user's real CLI.
    if opts.include_antigravity && !is_sandboxed() && find_in_path("agy").is_some() {
        match fetch_antigravity() {
            Ok(snap) => report.snapshots.push(snap),
            Err(err) => report.errors.push(format!("Antigravity: {err}")),
        }
    }
    report
}

/// Deterministic demo data for `--sample`.
#[must_use]
pub fn sample_report(now: DateTime<Utc>) -> QuotaReport {
    let bucket = |window, remaining, mins: i64| QuotaBucket {
        window,
        remaining_fraction: remaining,
        reset_at: Some(now + chrono::Duration::minutes(mins)),
    };
    QuotaReport {
        snapshots: vec![
            QuotaSnapshot {
                source: "codex".to_string(),
                display_name: "Codex".to_string(),
                groups: vec![QuotaGroup {
                    name: "Codex".to_string(),
                    buckets: vec![
                        bucket(QuotaWindow::FiveHour, 0.48, 140),
                        bucket(QuotaWindow::Weekly, 0.72, 5_400),
                    ],
                }],
                observed_at: now,
            },
            QuotaSnapshot {
                source: "antigravity".to_string(),
                display_name: "Antigravity".to_string(),
                groups: vec![
                    QuotaGroup {
                        name: "Gemini Models".to_string(),
                        buckets: vec![
                            bucket(QuotaWindow::FiveHour, 0.94, 280),
                            bucket(QuotaWindow::Weekly, 0.99, 10_000),
                        ],
                    },
                    QuotaGroup {
                        name: "Claude and GPT models".to_string(),
                        buckets: vec![
                            bucket(QuotaWindow::FiveHour, 0.54, 285),
                            bucket(QuotaWindow::Weekly, 0.49, 8_200),
                        ],
                    },
                ],
                observed_at: now,
            },
        ],
        errors: Vec::new(),
    }
}

/// One display row: a bucket together with its provider and group label.
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaRow {
    pub provider: String,
    pub label: String,
    pub window: QuotaWindow,
    pub view: BucketView,
}

fn sort_buckets(buckets: &mut [QuotaBucket]) {
    buckets.sort_by_key(|b| (b.window.sort_rank(), b.reset_at));
}

/// Flatten a report into display rows (one per bucket), ordered shortest window first within each group.
#[must_use]
pub fn rows(report: &QuotaReport, now: DateTime<Utc>) -> Vec<QuotaRow> {
    let mut out = Vec::new();
    for snap in &report.snapshots {
        let multi_group = snap.groups.len() > 1;
        for group in &snap.groups {
            let owner = if multi_group {
                group.name.clone()
            } else {
                snap.display_name.clone()
            };
            let mut buckets: Vec<&QuotaBucket> = group.buckets.iter().collect();
            buckets.sort_by_key(|b| (b.window.sort_rank(), b.reset_at));
            for bucket in buckets {
                out.push(QuotaRow {
                    provider: snap.display_name.clone(),
                    label: owner.clone(),
                    window: bucket.window,
                    view: bucket.view_at(now),
                });
            }
        }
    }
    out
}

/// Render a human-readable text report.
#[must_use]
pub fn format_text(report: &QuotaReport, now: DateTime<Utc>) -> String {
    if report.snapshots.is_empty() {
        let mut s = String::from(
            "No subscription quota detected.\n\
             Codex quota comes from ~/.codex session logs; Antigravity needs the `agy` CLI signed in.\n",
        );
        for e in &report.errors {
            let _ = writeln!(s, "  ! {e}");
        }
        return s;
    }
    let mut s = String::new();
    for snap in &report.snapshots {
        let _ = writeln!(s, "{}", snap.display_name);
        for group in &snap.groups {
            if snap.groups.len() > 1 {
                let _ = writeln!(s, "  {}", group.name);
            }
            let mut buckets: Vec<&QuotaBucket> = group.buckets.iter().collect();
            buckets.sort_by_key(|b| (b.window.sort_rank(), b.reset_at));
            for bucket in buckets {
                let v = bucket.view_at(now);
                let reset = match (v.resets_in, v.reset_since_observed) {
                    (Some(d), _) => format!("resets in {}", format_reset_in(d)),
                    (None, true) => "window reset since last seen".to_string(),
                    (None, false) => "reset time unknown".to_string(),
                };
                let _ = writeln!(
                    s,
                    "    {:<5} {:>3.0}% left   {reset}",
                    bucket.window.short(),
                    v.remaining_fraction * 100.0
                );
            }
        }
    }
    for e in &report.errors {
        let _ = writeln!(s, "! {e}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn parses_agy_usage_json_groups_and_windows() {
        let json = r#"{"status":"SUCCESS","response":"x","command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
              {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.98,"reset_time":"2026-12-26T22:04:33Z"},
              {"id":"gemini-5h","window":"5h","remaining_fraction":0.94,"reset_time":"2026-12-20T03:14:56Z"}]},
            {"name":"Claude and GPT models","buckets":[
              {"id":"3p-5h","window":"5h","remaining_fraction":0.54,"reset_time":"2026-12-20T03:20:07Z"}]}]}}}"#;
        let snap = parse_agy_usage(json, ts("2026-12-19T22:00:00Z")).unwrap();
        assert_eq!(snap.source, "antigravity");
        assert_eq!(snap.groups.len(), 2);
        // Normalized shortest window first even when the raw JSON lists weekly before 5h.
        assert_eq!(snap.groups[0].buckets[0].window, QuotaWindow::FiveHour);
        assert_eq!(snap.groups[0].buckets[1].window, QuotaWindow::Weekly);
        assert!((snap.groups[1].buckets[0].remaining_fraction - 0.54).abs() < 1e-9);

        // Trailing noise lines before the JSON line are tolerated.
        let noisy = format!("warming up\n{}", json.replace('\n', ""));
        assert!(parse_agy_usage(&noisy, Utc::now()).is_ok());
        assert!(parse_agy_usage("not json", Utc::now()).is_err());
        assert!(parse_agy_usage(r#"{"status":"ERROR"}"#, Utc::now()).is_err());
        assert!(parse_agy_usage(r#"{"status":"SUCCESS"}"#, Utc::now()).is_err());
    }

    #[test]
    fn codex_rate_limits_map_to_five_hour_and_weekly_buckets() {
        let limits: Value = serde_json::from_str(
            r#"{"limit_id":"codex","limit_name":null,
                "primary":{"used_percent":52.0,"window_minutes":300,"resets_at":1797199832},
                "secondary":{"used_percent":28.0,"window_minutes":10080,"resets_at":1797684925}}"#,
        )
        .unwrap();
        let group = codex_group_from_rate_limits(&limits).unwrap();
        assert_eq!(group.name, "Codex");
        assert_eq!(group.buckets[0].window, QuotaWindow::FiveHour);
        assert!((group.buckets[0].remaining_fraction - 0.48).abs() < 1e-9);
        assert_eq!(group.buckets[1].window, QuotaWindow::Weekly);
        assert!((group.buckets[1].remaining_fraction - 0.72).abs() < 1e-9);
        assert!(group.buckets[0].reset_at.is_some());
        assert!(codex_group_from_rate_limits(&serde_json::json!({})).is_none());
    }

    #[test]
    fn codex_snapshot_reads_the_latest_line_across_session_files() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions/2026/12/19");
        std::fs::create_dir_all(&sessions).unwrap();
        let line = |t: &str, used: f64| {
            format!(
                r#"{{"timestamp":"{t}","type":"event_msg","payload":{{"type":"token_count","rate_limits":{{"primary":{{"used_percent":{used},"window_minutes":300,"resets_at":1797199832}}}}}}}}"#
            )
        };
        std::fs::write(
            sessions.join("a.jsonl"),
            format!(
                "{}\nnoise\n{}\n{}\n",
                line("2026-12-19T10:00:00Z", 10.0),
                line("2026-12-19T11:00:00Z", 30.0),
                // A later line for a limit pool without any windows must not hide the snapshot.
                r#"{"timestamp":"2026-12-19T12:00:00Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"premium","primary":null,"secondary":null}}}"#
            ),
        )
        .unwrap();
        let snap = codex_snapshot(dir.path()).expect("snapshot");
        assert_eq!(snap.observed_at, ts("2026-12-19T11:00:00Z"));
        assert!((snap.groups[0].buckets[0].remaining_fraction - 0.70).abs() < 1e-9);
        assert!(codex_snapshot(&dir.path().join("missing")).is_none());
    }

    #[test]
    fn detects_the_agy_interactive_login_prompt() {
        assert!(needs_sign_in(
            "Authentication required. Please visit the URL to log in:\n  https://example.invalid"
        ));
        assert!(!needs_sign_in(r#"{"status":"SUCCESS"}"#));
    }

    #[test]
    fn buckets_report_resets_that_happened_after_observation() {
        let bucket = QuotaBucket {
            window: QuotaWindow::FiveHour,
            remaining_fraction: 0.2,
            reset_at: Some(ts("2026-12-19T12:00:00Z")),
        };
        let before = bucket.view_at(ts("2026-12-19T10:30:00Z"));
        assert!(!before.reset_since_observed);
        assert!((before.remaining_fraction - 0.2).abs() < 1e-9);
        assert_eq!(before.resets_in.unwrap().num_minutes(), 90);

        let after = bucket.view_at(ts("2026-12-19T12:00:01Z"));
        assert!(after.reset_since_observed);
        assert!((after.remaining_fraction - 1.0).abs() < 1e-9);
        assert!(after.resets_in.is_none());
    }

    #[test]
    fn formats_reset_durations_and_text_report() {
        assert_eq!(format_reset_in(chrono::Duration::minutes(12)), "12m");
        assert_eq!(format_reset_in(chrono::Duration::minutes(279)), "4h39m");
        assert_eq!(
            format_reset_in(chrono::Duration::minutes(6 * 1440 + 23 * 60)),
            "6d23h"
        );
        let now = ts("2026-12-19T22:00:00Z");
        let report = sample_report(now);
        let text = format_text(&report, now);
        assert!(text.contains("Codex"));
        assert!(text.contains("Gemini Models"));
        assert!(text.contains("48% left"));
        assert!(format_text(&QuotaReport::default(), now).contains("No subscription quota"));
        assert_eq!(rows(&report, now).len(), 6);
    }

    #[test]
    fn auth_provider_parsing_status_formatting_and_login_target_selection() {
        assert_eq!(
            "antigravity".parse::<QuotaAuthProvider>(),
            Ok(QuotaAuthProvider::Antigravity)
        );
        assert_eq!(
            "AGY".parse::<QuotaAuthProvider>(),
            Ok(QuotaAuthProvider::Antigravity)
        );
        assert_eq!(
            "codex".parse::<QuotaAuthProvider>(),
            Ok(QuotaAuthProvider::Codex)
        );
        assert_eq!(
            "openai".parse::<QuotaAuthProvider>(),
            Ok(QuotaAuthProvider::Codex)
        );
        assert!("unknown".parse::<QuotaAuthProvider>().is_err());

        let empty = QuotaReport::default();
        assert!(!empty.has_content());
        assert_eq!(empty.login_needed_provider(), None);

        let err_only = QuotaReport {
            snapshots: Vec::new(),
            errors: vec![format!("Antigravity: {AGY_SIGN_IN_MESSAGE}")],
        };
        assert!(err_only.has_content());
        assert_eq!(
            err_only.login_needed_provider(),
            Some(QuotaAuthProvider::Antigravity)
        );

        let statuses = vec![
            QuotaAuthStatus {
                provider: QuotaAuthProvider::Codex,
                display_name: "Codex".to_string(),
                cli_path: None,
                state: QuotaAuthState::LocalLogsActive,
                supports_cli_login: false,
                detail: "Quota active from local session logs".to_string(),
            },
            QuotaAuthStatus {
                provider: QuotaAuthProvider::Antigravity,
                display_name: "Antigravity".to_string(),
                cli_path: Some("/usr/local/bin/agy".to_string()),
                state: QuotaAuthState::SignInRequired,
                supports_cli_login: true,
                detail: AGY_SIGN_IN_MESSAGE.to_string(),
            },
        ];
        assert_eq!(
            select_login_target(&statuses, None),
            Ok(QuotaAuthProvider::Antigravity)
        );
        assert_eq!(
            select_login_target(&statuses, Some(QuotaAuthProvider::Codex)),
            Ok(QuotaAuthProvider::Codex)
        );
        let rendered = format_auth_statuses(&statuses);
        assert!(rendered.contains("Codex"));
        assert!(rendered.contains("[active (local logs)]"));
        assert!(rendered.contains("Antigravity"));
        assert!(rendered.contains("[sign-in required]"));

        let none_installed = vec![statuses[0].clone()];
        assert!(select_login_target(&none_installed, None).is_err());
    }
}
