use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::fmt::{self, Write as _};
use std::fs::{self, OpenOptions};
use std::io::{self, IsTerminal as _, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const DEFAULT_API_BASE: &str = "https://api.github.com/repos/mm65x/tokemon";
const REPO_GIT_URL: &str = "https://github.com/mm65x/tokemon.git";
const HOMEBREW_FORMULA: &str = "mm65x/tap/tokemon";
const UPDATE_CHECK_CACHE_FILENAME: &str = "update_check.json";
const UPDATE_CHECK_TTL_SECS: u64 = 6 * 3600;
const CHECKSUMS_FILENAME: &str = "SHA256SUMS.txt";
const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_BINARY_BYTES: u64 = 128 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: u64 = 1024 * 1024;

/// Options controlling `tokemon update`.
#[derive(Debug, Clone)]
pub struct UpdateOptions {
    pub check: bool,
    pub version: Option<String>,
    pub prerelease: bool,
    pub force: bool,
    pub allow_unverified: bool,
    pub json: bool,
    pub offline: bool,
}

/// Detection result for how the current `tokemon` executable was installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallMethod {
    Homebrew,
    Cargo,
    DevBuild,
    Direct,
}

/// Cached or freshly fetched latest-release status relative to the running binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub install_method: InstallMethod,
    pub release_url: String,
}

/// Result of executing an in-app update from the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    Updated {
        from: String,
        to: String,
        method: InstallMethod,
    },
    UpToDate {
        version: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedUpdateCheck {
    checked_at_unix: u64,
    latest_version: String,
    release_url: String,
}

impl InstallMethod {
    /// Stable lowercase identifier for serialized JSON update reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Homebrew => "homebrew",
            Self::Cargo => "cargo",
            Self::DevBuild => "dev_build",
            Self::Direct => "direct",
        }
    }
}

/// Parsed semantic version with optional dot-separated pre-release tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

fn parse_semver_u64(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if part.len() > 1 && part.starts_with('0') {
        return None;
    }
    part.parse::<u64>().ok()
}

fn is_valid_prerelease(pre: &str) -> bool {
    if pre.is_empty() {
        return false;
    }
    for seg in pre.split('.') {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return false;
        }
        if seg.bytes().all(|b| b.is_ascii_digit()) && seg.len() > 1 && seg.starts_with('0') {
            return false;
        }
    }
    true
}

impl SemVer {
    /// Parse strict SemVer `"X.Y.Z"`, `"vX.Y.Z"`, or `"X.Y.Z-pre.1"` (ignoring `+build`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let without_v = trimmed.strip_prefix('v').unwrap_or(trimmed);
        let without_build = match without_v.split_once('+') {
            Some((before, build)) if !build.is_empty() => before,
            Some(_) => return None,
            None => without_v,
        };
        let (core, pre) = match without_build.split_once('-') {
            Some((c, p)) => {
                if !is_valid_prerelease(p) {
                    return None;
                }
                (c, Some(p.to_string()))
            }
            None => (without_build, None),
        };

        let mut parts = core.split('.');
        let major = parse_semver_u64(parts.next()?)?;
        let minor = parse_semver_u64(parts.next()?)?;
        let patch = parse_semver_u64(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }

        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(ref pre) = self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| compare_prerelease(self.pre.as_deref(), other.pre.as_deref()))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(left: Option<&str>, right: Option<&str>) -> Ordering {
    match (left, right) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let mut it_a = a.split('.');
            let mut it_b = b.split('.');
            loop {
                match (it_a.next(), it_b.next()) {
                    (None, None) => return Ordering::Equal,
                    (None, Some(_)) => return Ordering::Less,
                    (Some(_), None) => return Ordering::Greater,
                    (Some(sa), Some(sb)) => {
                        let ord = match (parse_semver_u64(sa), parse_semver_u64(sb)) {
                            (Some(na), Some(nb)) => na.cmp(&nb),
                            (Some(_), None) => Ordering::Less,
                            (None, Some(_)) => Ordering::Greater,
                            (None, None) => sa.cmp(sb),
                        };
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    html_url: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Serialize)]
struct CheckReport {
    current_version: String,
    latest_version: String,
    update_available: bool,
    install_method: &'static str,
    release_url: String,
}

#[derive(Debug, Serialize)]
struct UpdateInstallReport {
    current_version: String,
    target_version: String,
    updated: bool,
    status: &'static str,
    install_method: &'static str,
    release_url: String,
}

struct CargoExecConfig<'a> {
    cargo_bin: &'a OsStr,
    cargo_home: Option<&'a Path>,
}

struct WindowsBackupGuard {
    target_exe: PathBuf,
    backup_path: Option<PathBuf>,
}

impl WindowsBackupGuard {
    #[cfg_attr(not(windows), allow(clippy::unnecessary_wraps))]
    fn prepare(target_exe: &Path) -> anyhow::Result<Self> {
        #[cfg(windows)]
        {
            cleanup_old_windows_backup(target_exe);
            if target_exe.exists() {
                let backup = windows_backup_path(target_exe);
                fs::rename(target_exe, &backup).with_context(|| {
                    format!(
                        "failed to move existing {} to backup before cargo update",
                        target_exe.display()
                    )
                })?;
                return Ok(Self {
                    target_exe: target_exe.to_path_buf(),
                    backup_path: Some(backup),
                });
            }
        }

        Ok(Self {
            target_exe: target_exe.to_path_buf(),
            backup_path: None,
        })
    }

    fn commit(&mut self) {
        self.backup_path = None;
    }

    fn restore(&mut self) {
        if let Some(backup) = self.backup_path.take() {
            if !self.target_exe.exists() && backup.exists() {
                let _ = fs::rename(backup, &self.target_exe);
            }
        }
    }
}

impl Drop for WindowsBackupGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn normalize_path_str(path: &Path) -> String {
    let mut s = path.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s
}

fn paths_equivalent(a: &Path, b: &Path) -> bool {
    if a == b || normalize_path_str(a) == normalize_path_str(b) {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn default_cargo_home_env() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn has_cargo_install_record(root: &Path) -> bool {
    let crates2_path = root.join(".crates2.json");
    if let Ok(contents) = fs::read_to_string(crates2_path) {
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&contents) {
            if let Some(installs) = json.get("installs").and_then(serde_json::Value::as_object) {
                let matched = installs.iter().any(|(key, entry)| {
                    key.starts_with("tokemon ")
                        || entry
                            .get("bins")
                            .and_then(serde_json::Value::as_array)
                            .is_some_and(|bins| {
                                bins.iter().any(|b| {
                                    b.as_str().is_some_and(|name| {
                                        matches!(name, "tokemon" | "tokemon.exe")
                                    })
                                })
                            })
                });
                if matched {
                    return true;
                }
            }
        }
    }

    let crates_toml_path = root.join(".crates.toml");
    if let Ok(contents) = fs::read_to_string(crates_toml_path) {
        if contents
            .lines()
            .any(|line| line.trim_start().starts_with("\"tokemon "))
        {
            return true;
        }
    }

    false
}

/// Detect whether `exe_path` is managed by Homebrew, inside a Cargo install
/// or target directory, or a directly replaced binary.
#[must_use]
pub fn detect_install_method(exe_path: &Path) -> InstallMethod {
    let normalized = exe_path.to_string_lossy().replace('\\', "/");
    if normalized.contains("/Cellar/")
        || normalized.contains("/homebrew/")
        || normalized.contains("/linuxbrew/")
    {
        return InstallMethod::Homebrew;
    }

    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    let is_target_build = parts
        .windows(3)
        .any(|w| w[0] == "target" && matches!(w[1], "debug" | "release") && !w[2].is_empty())
        || parts.windows(4).any(|w| {
            w[0] == "target"
                && !w[1].is_empty()
                && matches!(w[2], "debug" | "release")
                && !w[3].is_empty()
        });
    if is_target_build {
        return InstallMethod::DevBuild;
    }

    if parts.len() >= 3
        && parts[parts.len() - 3] == ".cargo"
        && parts[parts.len() - 2] == "bin"
        && !parts[parts.len() - 1].is_empty()
    {
        return InstallMethod::Cargo;
    }

    InstallMethod::Direct
}

fn detect_install_method_with_env(exe_path: &Path, cargo_home: Option<&Path>) -> InstallMethod {
    let base = detect_install_method(exe_path);
    if base != InstallMethod::Direct {
        return base;
    }

    if let Some(parent) = exe_path.parent() {
        if let Some(home) = cargo_home {
            if paths_equivalent(parent, &home.join("bin")) {
                return InstallMethod::Cargo;
            }
        }

        if parent.file_name() == Some(OsStr::new("bin")) {
            if let Some(root) = parent.parent() {
                if has_cargo_install_record(root) {
                    return InstallMethod::Cargo;
                }
            }
        }
    }

    InstallMethod::Direct
}

fn resolve_cargo_install_root(target_exe: &Path, cargo_home: Option<&Path>) -> Option<PathBuf> {
    let bin_dir = target_exe.parent()?;
    if bin_dir.file_name() != Some(OsStr::new("bin")) {
        return None;
    }
    let root = bin_dir.parent()?;
    let default_home = cargo_home
        .map(Path::to_path_buf)
        .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().join(".cargo")));
    if let Some(default) = default_home {
        if paths_equivalent(root, &default) {
            return None;
        }
    }
    Some(root.to_path_buf())
}

/// Build the `cargo` argument list used to update a Cargo-installed `tokemon`.
#[must_use]
pub fn build_cargo_install_args(
    target_ver: &SemVer,
    tag_name: &str,
    install_root: Option<&Path>,
) -> Vec<OsString> {
    build_cargo_install_args_with_lock(target_ver, tag_name, install_root, true)
}

fn build_cargo_install_args_with_lock(
    target_ver: &SemVer,
    tag_name: &str,
    install_root: Option<&Path>,
    locked: bool,
) -> Vec<OsString> {
    let mut args = vec![OsString::from("install")];
    if target_ver.pre.is_some() {
        args.push(OsString::from("--git"));
        args.push(OsString::from(REPO_GIT_URL));
        args.push(OsString::from("--tag"));
        args.push(OsString::from(tag_name));
        args.push(OsString::from("tokemon"));
    } else {
        args.push(OsString::from("tokemon"));
        args.push(OsString::from("--version"));
        args.push(OsString::from(format!("={target_ver}")));
    }
    if locked {
        args.push(OsString::from("--locked"));
    }
    args.push(OsString::from("--force"));
    if let Some(root) = install_root {
        args.push(OsString::from("--root"));
        args.push(root.as_os_str().to_os_string());
    }
    args
}

/// Whether a failed `cargo install --locked` error should be retried without `--locked`
/// (e.g. when a transitive crate in the published `Cargo.lock` was later yanked).
fn should_retry_without_locked(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("--locked") || lower.contains("yanked") || lower.contains("lock file")
}

/// Map the current OS/architecture to a published release target triple.
#[must_use]
pub fn current_target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-gnu"),
        ("windows", "x86_64") => Some("x86_64-pc-windows-msvc"),
        _ => None,
    }
}

/// Archive filename published for `target`.
#[must_use]
pub fn asset_name_for_target(target: &str) -> String {
    if target.contains("windows") {
        format!("tokemon-{target}.zip")
    } else {
        format!("tokemon-{target}.tar.gz")
    }
}

/// Parse `<sha256>  <filename>` or `<sha256> *<filename>` from `SHA256SUMS.txt`.
#[must_use]
pub fn parse_sha256sums(contents: &str, filename: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut fields = trimmed.split_whitespace();
        let Some(hash) = fields.next() else {
            continue;
        };
        let Some(entry_name) = fields.next() else {
            continue;
        };
        let clean_name = entry_name.trim_start_matches('*');
        if clean_name == filename && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Compute lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Compare `bytes` digest against `expected_hex` (case-insensitive).
#[must_use]
pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> bool {
    let actual = sha256_hex(bytes);
    actual.eq_ignore_ascii_case(expected_hex.trim())
}

/// Check for or apply an update to the currently running `tokemon` binary.
pub fn run(opts: &UpdateOptions) -> anyhow::Result<()> {
    let current_exe = resolve_current_exe()?;
    run_with_api_base(opts, DEFAULT_API_BASE, &current_exe)
}

/// Check GitHub Releases (using a 6-hour disk cache unless `force_refresh` is true).
///
/// Always compares any cached or fetched latest tag against the compiled running
/// package version (`CARGO_PKG_VERSION`) so an updated binary never shows a stale banner.
pub fn check_for_update_cached(
    offline: bool,
    force_refresh: bool,
) -> anyhow::Result<UpdateCheckInfo> {
    let exe = resolve_current_exe_best_effort();
    let cargo_home = default_cargo_home_env();
    let cache_path = default_update_cache_path();
    check_for_update_with_api(
        DEFAULT_API_BASE,
        &cache_path,
        &exe,
        cargo_home.as_deref(),
        env!("CARGO_PKG_VERSION"),
        offline,
        force_refresh,
        current_unix_secs(),
    )
}

/// Execute an in-app update for `tokemon top` (after suspending the TUI).
pub fn run_for_tui(opts: &UpdateOptions) -> anyhow::Result<UpdateOutcome> {
    let current_exe = resolve_current_exe()?;
    let cargo_home = default_cargo_home_env();
    let cargo_exec = CargoExecConfig {
        cargo_bin: OsStr::new("cargo"),
        cargo_home: cargo_home.as_deref(),
    };
    let cache_path = default_update_cache_path();
    run_for_tui_with_backend(
        opts,
        DEFAULT_API_BASE,
        &current_exe,
        &cargo_exec,
        OsStr::new("brew"),
        &cache_path,
        env!("CARGO_PKG_VERSION"),
    )
}

fn resolve_current_exe() -> anyhow::Result<PathBuf> {
    std::env::current_exe()
        .context("failed to determine current executable path")?
        .canonicalize()
        .context("failed to resolve current executable path")
}

fn resolve_current_exe_best_effort() -> PathBuf {
    match resolve_current_exe() {
        Ok(p) => p,
        Err(_) => std::env::current_exe().unwrap_or_else(|_| PathBuf::from("tokemon")),
    }
}

fn default_update_cache_path() -> PathBuf {
    crate::paths::cache_dir().join(UPDATE_CHECK_CACHE_FILENAME)
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn read_update_cache(cache_path: &Path) -> Option<CachedUpdateCheck> {
    let raw = fs::read_to_string(cache_path).ok()?;
    serde_json::from_str::<CachedUpdateCheck>(&raw).ok()
}

fn write_update_cache(
    cache_path: &Path,
    checked_at_unix: u64,
    version: &SemVer,
    release_url: &str,
) {
    let payload = CachedUpdateCheck {
        checked_at_unix,
        latest_version: version.to_string(),
        release_url: release_url.to_string(),
    };
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        let _ = crate::paths::write_file_atomic_private(cache_path, &bytes, true);
    }
}

#[allow(clippy::too_many_arguments)]
fn check_for_update_with_api(
    api_base: &str,
    cache_path: &Path,
    target_exe: &Path,
    cargo_home: Option<&Path>,
    current_version_str: &str,
    offline: bool,
    force_refresh: bool,
    now_unix: u64,
) -> anyhow::Result<UpdateCheckInfo> {
    if offline && force_refresh {
        bail!(
            "Cannot check for updates while offline mode is enabled (disable offline in config or omit --offline)."
        );
    }

    let current = SemVer::parse(current_version_str)
        .with_context(|| format!("failed to parse current version '{current_version_str}'"))?;
    let install_method = detect_install_method_with_env(target_exe, cargo_home);

    let cached = if force_refresh {
        None
    } else {
        read_update_cache(cache_path)
    };
    if let Some(entry) = cached {
        let age = now_unix.saturating_sub(entry.checked_at_unix);
        if age < UPDATE_CHECK_TTL_SECS || offline {
            if let Some(latest) = SemVer::parse(&entry.latest_version) {
                return Ok(UpdateCheckInfo {
                    current_version: current.to_string(),
                    latest_version: latest.to_string(),
                    update_available: latest > current,
                    install_method,
                    release_url: entry.release_url,
                });
            }
        }
    }

    if offline {
        return Ok(UpdateCheckInfo {
            current_version: current.to_string(),
            latest_version: current.to_string(),
            update_available: false,
            install_method,
            release_url: String::new(),
        });
    }

    let agent = if force_refresh {
        build_http_agent()
    } else {
        build_short_http_agent()
    };
    let release = fetch_target_release(&agent, api_base, None, false, true)?;
    let latest = SemVer::parse(&release.tag_name).with_context(|| {
        format!(
            "Release tag '{}' is not a valid semantic version",
            release.tag_name
        )
    })?;
    if !release.draft {
        write_update_cache(cache_path, now_unix, &latest, &release.html_url);
    }
    Ok(UpdateCheckInfo {
        current_version: current.to_string(),
        latest_version: latest.to_string(),
        update_available: latest > current,
        install_method,
        release_url: release.html_url,
    })
}

fn run_for_tui_with_backend(
    opts: &UpdateOptions,
    api_base: &str,
    target_exe: &Path,
    cargo_exec: &CargoExecConfig<'_>,
    brew_bin: &OsStr,
    cache_path: &Path,
    current_version_str: &str,
) -> anyhow::Result<UpdateOutcome> {
    if opts.offline {
        bail!(
            "Cannot check for updates while offline mode is enabled (disable offline in config or omit --offline)."
        );
    }

    let install_method = detect_install_method_with_env(target_exe, cargo_exec.cargo_home);
    let current = SemVer::parse(current_version_str)
        .with_context(|| format!("failed to parse current version '{current_version_str}'"))?;
    let requested = opts
        .version
        .as_deref()
        .map(|raw| {
            SemVer::parse(raw)
                .with_context(|| format!("Invalid version '{raw}'. Expected X.Y.Z or vX.Y.Z"))
        })
        .transpose()?;

    let agent = build_http_agent();
    println!("Checking for updates (current: v{current})...");
    let _ = io::stdout().flush();
    let release =
        fetch_target_release(&agent, api_base, requested.as_ref(), opts.prerelease, true)?;
    let target_ver = SemVer::parse(&release.tag_name).with_context(|| {
        format!(
            "Release tag '{}' is not a valid semantic version",
            release.tag_name
        )
    })?;

    if !opts.prerelease && requested.is_none() && !release.draft {
        write_update_cache(
            cache_path,
            current_unix_secs(),
            &target_ver,
            &release.html_url,
        );
    }

    if !opts.force && requested.is_none() && target_ver <= current {
        println!("tokemon v{current} is already up to date.");
        return Ok(UpdateOutcome::UpToDate {
            version: current.to_string(),
        });
    }
    if !opts.force && target_ver == current {
        println!("tokemon v{current} is already installed. Pass --force to reinstall.");
        return Ok(UpdateOutcome::UpToDate {
            version: current.to_string(),
        });
    }

    if install_method == InstallMethod::Homebrew && !opts.force {
        if requested.is_some() || opts.prerelease {
            bail!(
                "tokemon appears to be managed by Homebrew ({}). Installing a pinned tag requires --force, or run `brew upgrade {HOMEBREW_FORMULA}`.",
                target_exe.display()
            );
        }
        run_homebrew_update(brew_bin, target_exe, &release.html_url)?;
        return Ok(UpdateOutcome::Updated {
            from: current.to_string(),
            to: target_ver.to_string(),
            method: InstallMethod::Homebrew,
        });
    }

    enforce_install_guard(install_method, target_exe, opts.force)?;

    if install_method == InstallMethod::Cargo {
        run_cargo_update(cargo_exec, &target_ver, &release, target_exe, false)?;
    } else {
        install_direct_release(&agent, &release, &target_ver, target_exe, opts)?;
    }

    println!("Updated tokemon v{current} -> v{target_ver}");
    Ok(UpdateOutcome::Updated {
        from: current.to_string(),
        to: target_ver.to_string(),
        method: install_method,
    })
}

fn run_homebrew_update(
    brew_bin: &OsStr,
    target_exe: &Path,
    release_url: &str,
) -> anyhow::Result<()> {
    let brew_display = brew_bin.to_string_lossy();
    println!("Updating via Homebrew: {brew_display} upgrade {HOMEBREW_FORMULA}");
    let _ = io::stdout().flush();

    let mut command = Command::new(brew_bin);
    command
        .args(["upgrade", HOMEBREW_FORMULA])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => bail!(
            "`{brew_display} upgrade {HOMEBREW_FORMULA}` failed with status {status}"
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => bail!(
            "'brew' was not found on PATH (detected Homebrew installation at {}). Run `brew upgrade {HOMEBREW_FORMULA}` manually or download from {release_url}.",
            target_exe.display()
        ),
        Err(err) => {
            Err(err).with_context(|| format!("failed to run `{brew_display} upgrade {HOMEBREW_FORMULA}`"))
        }
    }
}

fn cleanup_old_windows_backup(target_exe: &Path) {
    if cfg!(windows) {
        let backup = windows_backup_path(target_exe);
        if backup.exists() {
            let _ = fs::remove_file(backup);
        }
    }
}

fn windows_backup_path(target_exe: &Path) -> PathBuf {
    let mut s = target_exe.as_os_str().to_os_string();
    s.push(".old");
    PathBuf::from(s)
}

fn run_with_api_base(
    opts: &UpdateOptions,
    api_base: &str,
    target_exe: &Path,
) -> anyhow::Result<()> {
    let cargo_home = default_cargo_home_env();
    let cargo_exec = CargoExecConfig {
        cargo_bin: OsStr::new("cargo"),
        cargo_home: cargo_home.as_deref(),
    };
    run_with_backend(opts, api_base, target_exe, &cargo_exec)
}

fn run_with_backend(
    opts: &UpdateOptions,
    api_base: &str,
    target_exe: &Path,
    cargo_exec: &CargoExecConfig<'_>,
) -> anyhow::Result<()> {
    if opts.offline {
        bail!(
            "Cannot check for updates while offline mode is enabled (disable offline in config or omit --offline)."
        );
    }

    let install_method = detect_install_method_with_env(target_exe, cargo_exec.cargo_home);

    let current = SemVer::parse(env!("CARGO_PKG_VERSION"))
        .context("failed to parse compiled package version")?;
    let requested = opts
        .version
        .as_deref()
        .map(|raw| {
            SemVer::parse(raw)
                .with_context(|| format!("Invalid version '{raw}'. Expected X.Y.Z or vX.Y.Z"))
        })
        .transpose()?;

    let agent = build_http_agent();
    if !opts.json {
        println!("Checking for updates (current: v{current})...");
        let _ = io::stdout().flush();
    }
    let release = fetch_target_release(
        &agent,
        api_base,
        requested.as_ref(),
        opts.prerelease,
        opts.json,
    )?;
    let target_ver = SemVer::parse(&release.tag_name).with_context(|| {
        format!(
            "Release tag '{}' is not a valid semantic version",
            release.tag_name
        )
    })?;

    if opts.check {
        return print_check_result(
            &current,
            &target_ver,
            &release.html_url,
            install_method,
            opts.json,
        );
    }

    enforce_install_guard(install_method, target_exe, opts.force)?;

    if !opts.force && requested.is_none() && target_ver <= current {
        return print_up_to_date(
            &current,
            &target_ver,
            &release.html_url,
            install_method,
            opts.json,
            "tokemon {ver} is already up to date.",
        );
    }
    if !opts.force && target_ver == current {
        return print_up_to_date(
            &current,
            &target_ver,
            &release.html_url,
            install_method,
            opts.json,
            "tokemon {ver} is already installed. Pass --force to reinstall.",
        );
    }

    if install_method == InstallMethod::Cargo {
        run_cargo_update(cargo_exec, &target_ver, &release, target_exe, opts.json)?;
    } else {
        install_direct_release(&agent, &release, &target_ver, target_exe, opts)?;
    }

    print_install_result(
        &current,
        &target_ver,
        &release.html_url,
        install_method,
        opts.json,
    )
}

fn install_direct_release(
    agent: &ureq::Agent,
    release: &GitHubRelease,
    target_ver: &SemVer,
    target_exe: &Path,
    opts: &UpdateOptions,
) -> anyhow::Result<()> {
    let target_triple = current_target().with_context(|| {
        format!(
            "Pre-built binaries are not available for {}-{}. Install via `cargo install tokemon --force`.",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let asset_name = asset_name_for_target(target_triple);
    let (archive_asset, checksum_asset) =
        resolve_release_assets(release, &asset_name, opts.allow_unverified)?;

    // Verify target directory is writable before downloading megabytes.
    cleanup_old_windows_backup(target_exe);
    let mut staged_guard = create_staging_file(target_exe)?;

    if !opts.json {
        println!("Downloading {asset_name} ({})...", release.tag_name);
        let _ = io::stdout().flush();
    }
    let archive_bytes = fetch_bytes(
        agent,
        &archive_asset.browser_download_url,
        MAX_ARCHIVE_BYTES,
    )
    .with_context(|| format!("failed to download {asset_name}"))?;

    if !opts.json && checksum_asset.is_some() {
        println!("Verifying SHA-256 checksum...");
        let _ = io::stdout().flush();
    }
    verify_release_checksum(
        agent,
        checksum_asset,
        &release.tag_name,
        &asset_name,
        &archive_bytes,
    )?;

    if !opts.json {
        println!("Installing tokemon v{target_ver}...");
        let _ = io::stdout().flush();
    }
    let is_zip = target_triple.contains("windows");
    install_staged_binary(
        &archive_bytes,
        is_zip,
        target_ver,
        target_exe,
        &mut staged_guard,
    )
}

fn format_cargo_invocation(cargo_bin: &OsStr, args: &[OsString]) -> String {
    let mut cmd = cargo_bin.to_string_lossy().into_owned();
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&arg.to_string_lossy());
    }
    cmd
}

fn configure_streaming_cargo_command(command: &mut Command, stderr_is_tty: bool) {
    command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if stderr_is_tty {
        if std::env::var_os("CARGO_TERM_PROGRESS_WHEN").is_none() {
            command.env("CARGO_TERM_PROGRESS_WHEN", "always");
        }
        if std::env::var_os("CARGO_TERM_COLOR").is_none() && std::env::var_os("NO_COLOR").is_none()
        {
            command.env("CARGO_TERM_COLOR", "always");
        }
    }
}

fn run_cargo_once(
    cargo_bin: &OsStr,
    args: &[OsString],
    as_json: bool,
) -> io::Result<std::process::Output> {
    let mut command = Command::new(cargo_bin);
    command.args(args);
    if as_json {
        command.output()
    } else {
        configure_streaming_cargo_command(&mut command, io::stderr().is_terminal());
        command.status().map(|status| std::process::Output {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }
}

fn run_cargo_update(
    exec: &CargoExecConfig<'_>,
    target_ver: &SemVer,
    release: &GitHubRelease,
    target_exe: &Path,
    as_json: bool,
) -> anyhow::Result<()> {
    let install_root = resolve_cargo_install_root(target_exe, exec.cargo_home);
    let args = build_cargo_install_args(target_ver, &release.tag_name, install_root.as_deref());
    let cmd_display = format_cargo_invocation(exec.cargo_bin, &args);

    if !as_json {
        println!("Updating via cargo: {cmd_display}");
        let _ = io::stdout().flush();
    }

    let mut backup_guard = WindowsBackupGuard::prepare(target_exe)?;
    let (final_display, result) = match run_cargo_once(exec.cargo_bin, &args, as_json) {
        Ok(output) if !output.status.success() => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            let retry = if as_json {
                should_retry_without_locked(detail)
            } else {
                true
            };
            if retry {
                let unlocked_args = build_cargo_install_args_with_lock(
                    target_ver,
                    &release.tag_name,
                    install_root.as_deref(),
                    false,
                );
                let unlocked_display = format_cargo_invocation(exec.cargo_bin, &unlocked_args);
                if !as_json {
                    eprintln!(
                        "\n`cargo install --locked` failed; retrying without `--locked`: {unlocked_display}"
                    );
                    let _ = io::stderr().flush();
                }
                (
                    unlocked_display,
                    run_cargo_once(exec.cargo_bin, &unlocked_args, as_json),
                )
            } else {
                (cmd_display, Ok(output))
            }
        }
        other => (cmd_display, other),
    };

    match result {
        Ok(output) if output.status.success() => {
            backup_guard.commit();
            Ok(())
        }
        Ok(output) => {
            backup_guard.restore();
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            if detail.is_empty() {
                bail!("`{final_display}` failed with status {}", output.status);
            }
            bail!(
                "`{final_display}` failed with status {}:\n{detail}",
                output.status
            );
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            backup_guard.restore();
            bail!(
                "'cargo' was not found on PATH (detected Cargo installation at {}). Install Rust/Cargo or download a release binary from {}.",
                target_exe.display(),
                release.html_url
            );
        }
        Err(err) => {
            backup_guard.restore();
            Err(err).with_context(|| format!("failed to run `{final_display}`"))
        }
    }
}

fn resolve_release_assets<'a>(
    release: &'a GitHubRelease,
    asset_name: &str,
    allow_unverified: bool,
) -> anyhow::Result<(&'a GitHubAsset, Option<&'a GitHubAsset>)> {
    let archive_asset = release
        .assets
        .iter()
        .find(|a| a.name == asset_name)
        .with_context(|| {
            format!(
                "Release {} does not contain asset '{asset_name}'",
                release.tag_name
            )
        })?;

    // Checksums are required by default; verify asset presence BEFORE downloading
    // the archive so users fail fast instead of waiting for a wasted download.
    let checksum_asset = release.assets.iter().find(|a| a.name == CHECKSUMS_FILENAME);
    if checksum_asset.is_none() && !allow_unverified {
        bail!(
            "Release {} does not publish {CHECKSUMS_FILENAME}. Re-run with --allow-unverified to skip checksum verification.",
            release.tag_name
        );
    }

    Ok((archive_asset, checksum_asset))
}

fn build_http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .build()
}

fn build_short_http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(4))
        .timeout_read(Duration::from_secs(8))
        .build()
}

fn api_get_json<T: serde::de::DeserializeOwned>(
    agent: &ureq::Agent,
    api_base: &str,
    url: &str,
) -> anyhow::Result<T> {
    let mut req = agent
        .get(url)
        .set("User-Agent", concat!("tokemon/", env!("CARGO_PKG_VERSION")))
        .set("Accept", "application/vnd.github+json");

    let mut has_token = false;
    if url.starts_with(api_base) {
        if let Ok(token) = std::env::var("GITHUB_TOKEN") {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                has_token = true;
                req = req.set("Authorization", &format!("Bearer {trimmed}"));
            }
        }
    }

    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(401, _)) => {
            bail!("GitHub API authentication failed (HTTP 401). Check or unset your GITHUB_TOKEN.");
        }
        Err(ureq::Error::Status(404, _)) => {
            bail!("Release not found at {url}");
        }
        Err(ureq::Error::Status(status @ (403 | 429), r)) => {
            let remaining = r.header("X-RateLimit-Remaining").unwrap_or("unknown");
            if has_token {
                bail!(
                    "GitHub API request failed (HTTP {status}, remaining quota: {remaining}). Verify GITHUB_TOKEN permissions or wait for quota reset."
                );
            }
            bail!(
                "GitHub API request failed (HTTP {status}, remaining quota: {remaining}). Set GITHUB_TOKEN to increase limits."
            );
        }
        Err(e) => bail!("Failed to query release API ({url}): {e}"),
    };

    resp.into_json::<T>()
        .with_context(|| format!("failed to decode JSON response from {url}"))
}

fn fetch_target_release(
    agent: &ureq::Agent,
    api_base: &str,
    requested: Option<&SemVer>,
    prerelease: bool,
    suppress_warnings: bool,
) -> anyhow::Result<GitHubRelease> {
    if let Some(ver) = requested {
        let url = format!("{api_base}/releases/tags/v{ver}");
        let rel: GitHubRelease = api_get_json(agent, api_base, &url)?;
        if rel.draft {
            bail!(
                "Release {} is marked as draft and cannot be installed.",
                rel.tag_name
            );
        }
        return Ok(rel);
    }
    if prerelease {
        let url = format!("{api_base}/releases?per_page=100");
        let releases: Vec<GitHubRelease> = api_get_json(agent, api_base, &url)?;
        let selected = releases
            .into_iter()
            .filter(|r| !r.draft)
            .filter_map(|r| SemVer::parse(&r.tag_name).map(|v| (v, r)))
            .max_by(|(va, _), (vb, _)| va.cmp(vb))
            .map(|(_, r)| r);
        return selected.context("no published releases found");
    }
    let url = format!("{api_base}/releases/latest");
    let rel: GitHubRelease = api_get_json(agent, api_base, &url)?;
    if rel.draft {
        bail!(
            "Release {} is marked as draft and cannot be installed.",
            rel.tag_name
        );
    }
    if rel.prerelease && !suppress_warnings {
        eprintln!(
            "[tokemon] Note: latest GitHub release {} is marked as pre-release",
            rel.tag_name
        );
    }
    Ok(rel)
}

fn fetch_bytes(agent: &ureq::Agent, url: &str, max_bytes: u64) -> anyhow::Result<Vec<u8>> {
    let resp = agent
        .get(url)
        .set("User-Agent", concat!("tokemon/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| anyhow::anyhow!("HTTP download failed for {url}: {e}"))?;

    let mut out = Vec::new();
    resp.into_reader()
        .take(max_bytes + 1)
        .read_to_end(&mut out)
        .with_context(|| format!("failed reading response body from {url}"))?;
    if out.len() as u64 > max_bytes {
        bail!("downloaded payload from {url} exceeds {max_bytes} byte limit");
    }
    Ok(out)
}

fn verify_release_checksum(
    agent: &ureq::Agent,
    checksum_asset: Option<&GitHubAsset>,
    tag_name: &str,
    asset_name: &str,
    archive_bytes: &[u8],
) -> anyhow::Result<()> {
    let Some(asset) = checksum_asset else {
        eprintln!(
            "[tokemon] Warning: {CHECKSUMS_FILENAME} not published for {tag_name}; proceeding without checksum check"
        );
        return Ok(());
    };

    let sum_bytes = fetch_bytes(agent, &asset.browser_download_url, MAX_CHECKSUM_BYTES)
        .with_context(|| format!("failed to download {CHECKSUMS_FILENAME}"))?;
    let sum_text = String::from_utf8(sum_bytes)
        .with_context(|| format!("{CHECKSUMS_FILENAME} is not valid UTF-8"))?;
    let expected = parse_sha256sums(&sum_text, asset_name).with_context(|| {
        format!("{CHECKSUMS_FILENAME} does not contain an entry for {asset_name}")
    })?;

    if !verify_sha256(archive_bytes, &expected) {
        let actual = sha256_hex(archive_bytes);
        bail!("SHA-256 mismatch for {asset_name}: expected {expected}, got {actual}");
    }
    Ok(())
}

fn print_check_result(
    current: &SemVer,
    latest: &SemVer,
    release_url: &str,
    install_method: InstallMethod,
    as_json: bool,
) -> anyhow::Result<()> {
    let update_available = latest > current;
    if as_json {
        let report = CheckReport {
            current_version: current.to_string(),
            latest_version: latest.to_string(),
            update_available,
            install_method: install_method.as_str(),
            release_url: release_url.to_string(),
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if update_available {
        match install_method {
            InstallMethod::Cargo => {
                println!(
                    "Update available: {current} -> {latest} (run `tokemon update` to update via cargo)\n{release_url}"
                );
            }
            InstallMethod::Homebrew => {
                println!(
                    "Update available: {current} -> {latest} (run `brew upgrade mm65x/tap/tokemon`)\n{release_url}"
                );
            }
            InstallMethod::DevBuild | InstallMethod::Direct => {
                println!(
                    "Update available: {current} -> {latest} (run `tokemon update` to install)\n{release_url}"
                );
            }
        }
    } else {
        println!("tokemon {current} is up to date.");
    }
    Ok(())
}

fn print_up_to_date(
    current: &SemVer,
    target_ver: &SemVer,
    release_url: &str,
    install_method: InstallMethod,
    as_json: bool,
    template: &str,
) -> anyhow::Result<()> {
    if as_json {
        let report = UpdateInstallReport {
            current_version: current.to_string(),
            target_version: target_ver.to_string(),
            updated: false,
            status: "up_to_date",
            install_method: install_method.as_str(),
            release_url: release_url.to_string(),
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", template.replace("{ver}", &current.to_string()));
    }
    Ok(())
}

fn print_install_result(
    current: &SemVer,
    target_ver: &SemVer,
    release_url: &str,
    install_method: InstallMethod,
    as_json: bool,
) -> anyhow::Result<()> {
    if as_json {
        let report = UpdateInstallReport {
            current_version: current.to_string(),
            target_version: target_ver.to_string(),
            updated: true,
            status: "updated",
            install_method: install_method.as_str(),
            release_url: release_url.to_string(),
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if install_method == InstallMethod::Cargo {
        println!("Updated tokemon {current} -> {target_ver} (via cargo)");
    } else {
        println!("Updated tokemon {current} -> {target_ver}");
    }
    Ok(())
}

fn enforce_install_guard(
    install_method: InstallMethod,
    target_exe: &Path,
    force: bool,
) -> anyhow::Result<()> {
    if force {
        return Ok(());
    }
    match install_method {
        InstallMethod::Homebrew => {
            bail!(
                "tokemon appears to be managed by Homebrew ({}). Run `brew upgrade mm65x/tap/tokemon` or pass --force to overwrite.",
                target_exe.display()
            );
        }
        InstallMethod::DevBuild => {
            bail!(
                "Refusing to overwrite local Cargo build binary ({}). Pass --force to override.",
                target_exe.display()
            );
        }
        InstallMethod::Cargo | InstallMethod::Direct => Ok(()),
    }
}

struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn create_staging_file(target_exe: &Path) -> anyhow::Result<TempFileGuard> {
    let parent = target_exe.parent().with_context(|| {
        format!(
            "target executable path {} has no parent directory",
            target_exe.display()
        )
    })?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    let suffix = if cfg!(windows) { ".exe.tmp" } else { ".tmp" };
    let staged_path = parent.join(format!(".tokemon-update-{pid}-{nanos}{suffix}"));

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged_path)
        .with_context(|| {
            format!(
                "cannot write staging binary in {}; check directory permissions",
                parent.display()
            )
        })?;
    Ok(TempFileGuard::new(staged_path))
}

fn install_staged_binary(
    archive_bytes: &[u8],
    is_zip: bool,
    target_ver: &SemVer,
    target_exe: &Path,
    staged_guard: &mut TempFileGuard,
) -> anyhow::Result<()> {
    let staged_path = staged_guard.path();
    extract_binary(archive_bytes, is_zip, staged_path)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staged_path, fs::Permissions::from_mode(0o755)).with_context(|| {
            format!(
                "failed to set executable permissions on {}",
                staged_path.display()
            )
        })?;
    }

    verify_staged_binary(staged_path, target_ver)?;
    swap_binary(staged_path, target_exe)?;
    staged_guard.disarm();
    Ok(())
}

fn version_matches_target(reported_line: &str, target: &SemVer) -> anyhow::Result<()> {
    let trimmed = reported_line.trim();
    let Some(ver_token) = trimmed
        .strip_prefix("tokemon ")
        .and_then(|s| s.split_whitespace().next())
    else {
        bail!("downloaded binary reported unexpected --version output '{trimmed}'");
    };
    let Some(reported) = SemVer::parse(ver_token) else {
        bail!("downloaded binary reported invalid version '{trimmed}'");
    };
    let matches = reported == *target
        || (target.pre.is_some()
            && reported.pre.is_none()
            && (reported.major, reported.minor, reported.patch)
                == (target.major, target.minor, target.patch));
    if !matches {
        bail!("downloaded binary reported version '{reported}' (expected '{target}')");
    }
    Ok(())
}

fn verify_staged_binary(staged_path: &Path, target_ver: &SemVer) -> anyhow::Result<()> {
    let out = Command::new(staged_path)
        .arg("--version")
        .output()
        .with_context(|| {
            format!(
                "downloaded binary failed to execute ({})",
                staged_path.display()
            )
        })?;
    if !out.status.success() {
        bail!(
            "downloaded binary returned non-zero status on --version ({})",
            out.status
        );
    }
    let version_line = String::from_utf8_lossy(&out.stdout);
    version_matches_target(&version_line, target_ver)
}

#[cfg(unix)]
fn swap_binary(staged_path: &Path, target_exe: &Path) -> anyhow::Result<()> {
    fs::rename(staged_path, target_exe).with_context(|| {
        format!(
            "failed to replace {} with {}",
            target_exe.display(),
            staged_path.display()
        )
    })
}

#[cfg(windows)]
fn swap_binary(staged_path: &Path, target_exe: &Path) -> anyhow::Result<()> {
    let backup = windows_backup_path(target_exe);
    if backup.exists() {
        fs::remove_file(&backup)
            .with_context(|| format!("failed removing previous backup {}", backup.display()))?;
    }
    let had_existing = target_exe.exists();
    if had_existing {
        fs::rename(target_exe, &backup).with_context(|| {
            format!("failed to move existing {} to backup", target_exe.display())
        })?;
    }
    // Brief retry loop in case antivirus holds staged_path momentarily after --version.
    let mut last_err = None;
    for attempt in 0..5 {
        match fs::rename(staged_path, target_exe) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
    if had_existing {
        let _ = fs::rename(&backup, target_exe);
    }
    Err(last_err.expect("retry loop ran at least once")).with_context(|| {
        format!(
            "failed to replace {} with {}",
            target_exe.display(),
            staged_path.display()
        )
    })
}

fn is_safe_single_binary_path(path: &Path, expected_name: &str) -> bool {
    let mut normal_components = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(s) => normal_components.push(s),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    normal_components.len() == 1 && normal_components[0].to_str() == Some(expected_name)
}

/// Extract the `tokemon` executable bytes from an archive into `dest`.
pub fn extract_binary(archive_bytes: &[u8], is_zip: bool, dest: &Path) -> anyhow::Result<()> {
    extract_binary_with_limit(archive_bytes, is_zip, dest, MAX_BINARY_BYTES)
}

fn extract_binary_with_limit(
    archive_bytes: &[u8],
    is_zip: bool,
    dest: &Path,
    max_bytes: u64,
) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        if is_zip {
            bail!("ZIP archives are not supported on Unix targets");
        }
        extract_tar_gz_binary_with_limit(archive_bytes, dest, max_bytes)
    }
    #[cfg(windows)]
    {
        if !is_zip {
            bail!("tar.gz archives are not supported on Windows targets");
        }
        extract_zip_binary_with_limit(archive_bytes, dest, max_bytes)
    }
}

#[cfg(unix)]
fn extract_tar_gz_binary_with_limit(
    archive_bytes: &[u8],
    dest: &Path,
    max_bytes: u64,
) -> anyhow::Result<()> {
    let decoder = flate2::read::GzDecoder::new(io::Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(decoder);

    for entry_res in archive.entries()? {
        let entry = entry_res?;
        let path = entry.path()?.into_owned();
        if path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            bail!("archive contains unsafe path: {}", path.display());
        }
        if !entry.header().entry_type().is_file() {
            continue;
        }
        if is_safe_single_binary_path(&path, "tokemon") {
            let mut out = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(dest)
                .with_context(|| {
                    format!("failed writing extracted binary to {}", dest.display())
                })?;
            let mut limited = entry.take(max_bytes + 1);
            let written = io::copy(&mut limited, &mut out)?;
            if written == 0 {
                bail!("extracted binary in archive is empty");
            }
            if written > max_bytes {
                bail!("extracted binary exceeds {max_bytes} byte limit");
            }
            return Ok(());
        }
    }

    bail!("archive did not contain expected 'tokemon' binary")
}

#[cfg(windows)]
fn extract_zip_binary_with_limit(
    archive_bytes: &[u8],
    dest: &Path,
    max_bytes: u64,
) -> anyhow::Result<()> {
    let mut archive = zip::ZipArchive::new(io::Cursor::new(archive_bytes))
        .context("failed to read release ZIP archive")?;

    for idx in 0..archive.len() {
        let file = archive.by_index(idx)?;
        if !file.is_file() {
            continue;
        }
        let Some(safe_path) = file.enclosed_name() else {
            bail!("ZIP archive contains unsafe entry path");
        };
        if is_safe_single_binary_path(&safe_path, "tokemon.exe") {
            let mut out = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(dest)
                .with_context(|| {
                    format!("failed writing extracted binary to {}", dest.display())
                })?;
            let mut limited = file.take(max_bytes + 1);
            let written = io::copy(&mut limited, &mut out)?;
            if written == 0 {
                bail!("extracted binary in archive is empty");
            }
            if written > max_bytes {
                bail!("extracted binary exceeds {max_bytes} byte limit");
            }
            return Ok(());
        }
    }

    bail!("ZIP archive did not contain expected 'tokemon.exe' binary")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use tempfile::TempDir;

    #[test]
    fn semver_parse_and_ordering() {
        let stable_old = SemVer::parse("v0.4.0").unwrap();
        let stable_new = SemVer::parse("0.5.0").unwrap();
        let alpha_1 = SemVer::parse("0.5.0-1").unwrap();
        let alpha_2 = SemVer::parse("0.5.0-alpha.2").unwrap();
        let alpha_10 = SemVer::parse("0.5.0-alpha.10").unwrap();
        let with_build = SemVer::parse("v0.5.0+build123").unwrap();

        assert!(stable_old < stable_new);
        assert!(alpha_1 < alpha_2);
        assert!(alpha_2 < alpha_10);
        assert!(alpha_10 < stable_new);
        assert_eq!(stable_new, with_build);
        assert_eq!(stable_new.cmp(&with_build), Ordering::Equal);

        // Strict SemVer rejection of leading zeros, signs, empty segments, URL chars, empty build
        for bad in [
            "not-a-version",
            "1.2",
            "1.2.3-",
            "1.2.3+",
            "+1.2.3",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-alpha.01",
            "1.2.3-a..b",
            "1.2.3-a/b",
            "1.2.3-a?x=1",
        ] {
            assert!(SemVer::parse(bad).is_none(), "expected rejection for {bad}");
        }
    }

    #[test]
    fn prerelease_version_matching() {
        let pre_target = SemVer::parse("0.5.1-alpha.1").unwrap();
        assert!(version_matches_target("tokemon 0.5.1", &pre_target).is_ok());
        assert!(version_matches_target("tokemon 0.5.1-alpha.1", &pre_target).is_ok());
        assert!(version_matches_target("tokemon 0.5.1-beta.1", &pre_target).is_err());
        assert!(version_matches_target("tokemon 0.5.2", &pre_target).is_err());

        let stable_target = SemVer::parse("0.5.0").unwrap();
        assert!(version_matches_target("tokemon 0.5.0", &stable_target).is_ok());
        assert!(version_matches_target("tokemon 0.5.0-rc.1", &stable_target).is_err());
        assert!(version_matches_target("tokemon 0.5.1", &stable_target).is_err());
    }

    #[test]
    fn install_method_detection() {
        assert_eq!(
            detect_install_method(Path::new("/opt/homebrew/Cellar/tokemon/0.5.0/bin/tokemon")),
            InstallMethod::Homebrew
        );
        assert_eq!(
            detect_install_method(Path::new(
                "/home/linuxbrew/.linuxbrew/Cellar/tokemon/0.5.0/bin/tokemon"
            )),
            InstallMethod::Homebrew
        );
        assert_eq!(
            detect_install_method(Path::new("/Users/dev/tokemon/target/release/tokemon")),
            InstallMethod::DevBuild
        );
        assert_eq!(
            detect_install_method(Path::new(
                "/Users/dev/tokemon/target/aarch64-apple-darwin/release/tokemon"
            )),
            InstallMethod::DevBuild
        );
        assert_eq!(
            detect_install_method(Path::new(r"C:\repo\tokemon\target\debug\tokemon.exe")),
            InstallMethod::DevBuild
        );
        assert_eq!(
            detect_install_method(Path::new("/Users/dev/.cargo/bin/tokemon")),
            InstallMethod::Cargo
        );
        assert_eq!(
            detect_install_method(Path::new(r"C:\Users\dev\.cargo\bin\tokemon.exe")),
            InstallMethod::Cargo
        );
        assert_eq!(
            detect_install_method(Path::new("/usr/local/bin/tokemon")),
            InstallMethod::Direct
        );

        assert_eq!(
            detect_install_method_with_env(
                Path::new("/opt/custom-cargo/bin/tokemon"),
                Some(Path::new("/opt/custom-cargo")),
            ),
            InstallMethod::Cargo
        );

        let root_dir = TempDir::new().unwrap();
        let root_bin = root_dir.path().join("bin");
        fs::create_dir_all(&root_bin).unwrap();
        let root_exe = root_bin.join("tokemon");
        fs::write(&root_exe, b"bin").unwrap();

        fs::write(
            root_dir.path().join(".crates2.json"),
            r#"{"installs":{"tokemon 0.6.0 (registry+https://github.com/rust-lang/crates.io-index)":{"bins":["tokemon"]}}}"#,
        )
        .unwrap();
        assert_eq!(
            detect_install_method_with_env(&root_exe, None),
            InstallMethod::Cargo
        );

        fs::write(
            root_dir.path().join(".crates2.json"),
            r#"{"installs":{"other 1.0.0 (registry+https://github.com/rust-lang/crates.io-index)":{"bins":["other"]}}}"#,
        )
        .unwrap();
        assert_eq!(
            detect_install_method_with_env(&root_exe, None),
            InstallMethod::Direct
        );

        fs::remove_file(root_dir.path().join(".crates2.json")).unwrap();
        fs::write(
            root_dir.path().join(".crates.toml"),
            "[v1]\n\"tokemon 0.6.0 (registry+https://github.com/rust-lang/crates.io-index)\" = [\"tokemon\"]\n",
        )
        .unwrap();
        assert_eq!(
            detect_install_method_with_env(&root_exe, None),
            InstallMethod::Cargo
        );
    }

    #[test]
    fn cargo_install_args_for_stable_prerelease_and_custom_root() {
        let stable = SemVer::parse("0.7.0").unwrap();
        assert_eq!(
            build_cargo_install_args(&stable, "v0.7.0", None),
            vec![
                OsString::from("install"),
                OsString::from("tokemon"),
                OsString::from("--version"),
                OsString::from("=0.7.0"),
                OsString::from("--locked"),
                OsString::from("--force"),
            ]
        );

        let pre = SemVer::parse("0.7.1-alpha.1").unwrap();
        assert_eq!(
            build_cargo_install_args(&pre, "v0.7.1-alpha.1", None),
            vec![
                OsString::from("install"),
                OsString::from("--git"),
                OsString::from(REPO_GIT_URL),
                OsString::from("--tag"),
                OsString::from("v0.7.1-alpha.1"),
                OsString::from("tokemon"),
                OsString::from("--locked"),
                OsString::from("--force"),
            ]
        );

        assert_eq!(
            build_cargo_install_args(&stable, "v0.7.0", Some(Path::new("/opt/tools"))),
            vec![
                OsString::from("install"),
                OsString::from("tokemon"),
                OsString::from("--version"),
                OsString::from("=0.7.0"),
                OsString::from("--locked"),
                OsString::from("--force"),
                OsString::from("--root"),
                OsString::from("/opt/tools"),
            ]
        );
    }

    #[test]
    fn parse_and_verify_sha256sums() {
        let payload = b"hello tokemon";
        let digest = sha256_hex(payload);
        let sums = format!(
            "# release checksums\n{digest} *tokemon-aarch64-apple-darwin.tar.gz\n{}",
            "0".repeat(64) + "  other-file.tar.gz\n"
        );

        let found = parse_sha256sums(&sums, "tokemon-aarch64-apple-darwin.tar.gz").unwrap();
        assert_eq!(found, digest);
        assert!(verify_sha256(payload, &found.to_ascii_uppercase()));
        assert!(!verify_sha256(b"tampered", &found));
        assert!(parse_sha256sums(&sums, "missing.tar.gz").is_none());
    }

    #[cfg(unix)]
    fn build_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        {
            let mut builder = tar::Builder::new(&mut gz);
            for (name, bytes) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(bytes.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder.append_data(&mut header, *name, *bytes).unwrap();
            }
            builder.finish().unwrap();
        }
        gz.finish().unwrap()
    }

    #[cfg(windows)]
    fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default();
            for (name, bytes) in entries {
                writer.start_file(*name, options).unwrap();
                std::io::Write::write_all(&mut writer, bytes).unwrap();
            }
            writer.finish().unwrap();
        }
        buf.into_inner()
    }

    fn build_test_archive(entries: &[(&str, &[u8])]) -> (Vec<u8>, bool) {
        #[cfg(unix)]
        {
            (build_tar_gz(entries), false)
        }
        #[cfg(windows)]
        {
            (build_zip(entries), true)
        }
    }

    #[test]
    fn extract_binary_limits_and_rejects_unsafe_entries() {
        let bin_name = if cfg!(windows) {
            "tokemon.exe"
        } else {
            "tokemon"
        };
        let (valid_archive, is_zip) = build_test_archive(&[(bin_name, b"binary-bytes")]);
        let dir = TempDir::new().unwrap();
        let dest = dir.path().join("out-bin");
        extract_binary(&valid_archive, is_zip, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"binary-bytes");

        // Decompression bomb / oversized binary limit
        let oversize_err =
            extract_binary_with_limit(&valid_archive, is_zip, &dir.path().join("over"), 5)
                .unwrap_err();
        assert!(oversize_err.to_string().contains("byte limit"));

        // Empty binary rejected
        let (empty_archive, _) = build_test_archive(&[(bin_name, b"")]);
        assert!(extract_binary(&empty_archive, is_zip, &dir.path().join("empty")).is_err());

        // Missing expected binary or nested unrelated path rejected
        let (missing_archive, _) = build_test_archive(&[("README.md", b"docs")]);
        assert!(extract_binary(&missing_archive, is_zip, &dir.path().join("missing")).is_err());
        let nested_name = if cfg!(windows) {
            "nested/tokemon.exe"
        } else {
            "nested/tokemon"
        };
        let (nested_archive, _) = build_test_archive(&[(nested_name, b"binary-bytes")]);
        assert!(extract_binary(&nested_archive, is_zip, &dir.path().join("nested")).is_err());

        // Reject traversal entries and symlinks in Unix tar.gz
        #[cfg(unix)]
        {
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            {
                let mut builder = tar::Builder::new(&mut gz);
                let mut header = tar::Header::new_gnu();
                let payload = b"evil";
                header.set_size(payload.len() as u64);
                header.set_mode(0o755);
                let path_bytes = b"../evil\0";
                header.as_gnu_mut().unwrap().name[..path_bytes.len()].copy_from_slice(path_bytes);
                header.set_cksum();
                builder.append(&header, &payload[..]).unwrap();
                builder.finish().unwrap();
            }
            let traversal_gz = gz.finish().unwrap();
            assert!(extract_binary(&traversal_gz, false, &dir.path().join("trav")).is_err());

            let mut link_gz =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            {
                let mut builder = tar::Builder::new(&mut link_gz);
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                header.set_link_name("/etc/passwd").unwrap();
                header.set_cksum();
                builder
                    .append_data(&mut header, "tokemon", &[][..])
                    .unwrap();
                builder.finish().unwrap();
            }
            let sym_archive = link_gz.finish().unwrap();
            assert!(extract_binary(&sym_archive, false, &dir.path().join("sym")).is_err());
        }
    }

    fn spawn_mock_server<F>(
        build_routes: F,
        expected_reqs: usize,
    ) -> (String, std::thread::JoinHandle<()>)
    where
        F: FnOnce(&str) -> HashMap<String, (u16, String, Vec<u8>)>,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let routes = build_routes(&base_url);
        let handle = std::thread::spawn(move || {
            for _ in 0..expected_reqs {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    break;
                }
                loop {
                    let mut hdr = String::new();
                    if reader.read_line(&mut hdr).is_err() || hdr.trim().is_empty() {
                        break;
                    }
                }
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let (status, ctype, body) = routes.get(&path).cloned().unwrap_or_else(|| {
                    (
                        404,
                        "application/json".to_string(),
                        b"{\"message\":\"Not Found\"}".to_vec(),
                    )
                });
                let reason = match status {
                    200 => "OK",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    _ => "Not Found",
                };
                let header = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        (base_url, handle)
    }

    #[test]
    fn mock_server_paths_guards_and_self_replace() {
        let Some(target) = current_target() else {
            return;
        };
        let asset_name = asset_name_for_target(target);

        #[cfg(unix)]
        let script_bytes: &[u8] = b"#!/bin/sh\necho 'tokemon 99.0.0'\n";
        #[cfg(windows)]
        let script_bytes: &[u8] = b"placeholder";

        let (archive_bytes, _) = if cfg!(windows) {
            build_test_archive(&[("tokemon.exe", script_bytes)])
        } else {
            build_test_archive(&[("tokemon", script_bytes)])
        };
        let good_sha = sha256_hex(&archive_bytes);
        let bad_sha = "f".repeat(64);

        let dir = TempDir::new().unwrap();
        let target_exe = dir.path().join(if cfg!(windows) {
            "tokemon.exe"
        } else {
            "tokemon"
        });
        fs::write(&target_exe, b"old-binary").unwrap();

        let make_routes = |base: &str, sums_opt: Option<String>, draft: bool| {
            let mut assets = vec![serde_json::json!({
                "name": asset_name,
                "browser_download_url": format!("{base}/download/{asset_name}")
            })];
            if sums_opt.is_some() {
                assets.push(serde_json::json!({
                    "name": CHECKSUMS_FILENAME,
                    "browser_download_url": format!("{base}/download/{CHECKSUMS_FILENAME}")
                }));
            }
            let release_json = serde_json::json!({
                "tag_name": "v99.0.0",
                "prerelease": false,
                "draft": draft,
                "html_url": format!("{base}/releases/v99.0.0"),
                "assets": assets,
            })
            .to_string()
            .into_bytes();
            let mut m = HashMap::new();
            m.insert(
                "/releases/latest".to_string(),
                (200, "application/json".to_string(), release_json.clone()),
            );
            m.insert(
                "/releases/tags/v99.0.0".to_string(),
                (200, "application/json".to_string(), release_json),
            );
            m.insert(
                format!("/download/{asset_name}"),
                (
                    200,
                    "application/octet-stream".to_string(),
                    archive_bytes.clone(),
                ),
            );
            if let Some(sums) = sums_opt {
                m.insert(
                    format!("/download/{CHECKSUMS_FILENAME}"),
                    (200, "text/plain".to_string(), sums.into_bytes()),
                );
            }
            m
        };

        // 1. Check mode (--check)
        let (base_a, handle_a) = spawn_mock_server(
            |base| make_routes(base, Some(format!("{good_sha}  {asset_name}\n")), false),
            1,
        );
        let check_opts = UpdateOptions {
            check: true,
            version: None,
            prerelease: false,
            force: false,
            allow_unverified: false,
            json: true,
            offline: false,
        };
        run_with_api_base(&check_opts, &base_a, &target_exe).unwrap();
        handle_a.join().unwrap();
        assert_eq!(fs::read(&target_exe).unwrap(), b"old-binary");

        // 2. Fail fast when SHA256SUMS.txt is absent without --allow-unverified (only 1 API call, no archive download!)
        let (base_miss, handle_miss) = spawn_mock_server(|base| make_routes(base, None, false), 1);
        let install_opts = UpdateOptions {
            check: false,
            ..check_opts.clone()
        };
        let miss_err = run_with_api_base(&install_opts, &base_miss, &target_exe).unwrap_err();
        handle_miss.join().unwrap();
        assert!(miss_err.to_string().contains(CHECKSUMS_FILENAME));

        // 3. Reject draft release even when requested via --version
        let (base_draft, handle_draft) = spawn_mock_server(|base| make_routes(base, None, true), 1);
        let draft_opts = UpdateOptions {
            version: Some("99.0.0".to_string()),
            ..install_opts.clone()
        };
        let draft_err = run_with_api_base(&draft_opts, &base_draft, &target_exe).unwrap_err();
        handle_draft.join().unwrap();
        assert!(draft_err.to_string().contains("draft"));

        // 4. --prerelease selects highest non-draft SemVer release
        let (base_pre, handle_pre) = spawn_mock_server(
            |base| {
                let mut m = HashMap::new();
                let list = serde_json::json!([
                    {
                        "tag_name": "v99.9.0",
                        "prerelease": false,
                        "draft": true,
                        "html_url": format!("{base}/draft"),
                        "assets": []
                    },
                    {
                        "tag_name": "v99.0.0-alpha.2",
                        "prerelease": true,
                        "draft": false,
                        "html_url": format!("{base}/a2"),
                        "assets": []
                    },
                    {
                        "tag_name": "v99.0.0-alpha.10",
                        "prerelease": true,
                        "draft": false,
                        "html_url": format!("{base}/a10"),
                        "assets": []
                    }
                ])
                .to_string()
                .into_bytes();
                m.insert(
                    "/releases?per_page=100".to_string(),
                    (200, "application/json".to_string(), list),
                );
                m
            },
            1,
        );
        let pre_opts = UpdateOptions {
            check: true,
            prerelease: true,
            ..check_opts.clone()
        };
        run_with_api_base(&pre_opts, &base_pre, &target_exe).unwrap();
        handle_pre.join().unwrap();

        // 5. Checksum mismatch preserves existing binary
        let (base_b, handle_b) = spawn_mock_server(
            |base| make_routes(base, Some(format!("{bad_sha}  {asset_name}\n")), false),
            3,
        );
        let err = run_with_api_base(&install_opts, &base_b, &target_exe).unwrap_err();
        handle_b.join().unwrap();
        assert!(err.to_string().contains("SHA-256 mismatch"), "{err}");
        assert_eq!(fs::read(&target_exe).unwrap(), b"old-binary");

        // 6. HTTP 401/403 surface clear error diagnostics
        let (base_401, handle_401) = spawn_mock_server(
            |_| {
                let mut m = HashMap::new();
                m.insert(
                    "/releases/latest".to_string(),
                    (401, "application/json".to_string(), b"{}".to_vec()),
                );
                m
            },
            1,
        );
        let err_401 = run_with_api_base(&check_opts, &base_401, &target_exe).unwrap_err();
        handle_401.join().unwrap();
        assert!(err_401.to_string().contains("401"));

        // 7. Full Unix atomic replacement with executable verification and --allow-unverified option
        #[cfg(unix)]
        {
            let (base_c, handle_c) = spawn_mock_server(
                |base| make_routes(base, Some(format!("{good_sha}  {asset_name}\n")), false),
                3,
            );
            run_with_api_base(&install_opts, &base_c, &target_exe).unwrap();
            handle_c.join().unwrap();
            assert_eq!(fs::read(&target_exe).unwrap(), script_bytes);

            // Reset to dummy and verify --allow-unverified works when checksums file is absent
            fs::write(&target_exe, b"old-binary").unwrap();
            let (base_d, handle_d) = spawn_mock_server(|base| make_routes(base, None, false), 2);
            let unverified_opts = UpdateOptions {
                allow_unverified: true,
                json: false,
                ..install_opts
            };
            run_with_api_base(&unverified_opts, &base_d, &target_exe).unwrap();
            handle_d.join().unwrap();
            assert_eq!(fs::read(&target_exe).unwrap(), script_bytes);
        }
    }

    #[test]
    fn cargo_update_dispatch_and_error_handling() {
        let dir = TempDir::new().unwrap();
        let cargo_root = dir.path().join(".cargo");
        let bin_dir = cargo_root.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let target_exe = bin_dir.join(if cfg!(windows) {
            "tokemon.exe"
        } else {
            "tokemon"
        });
        fs::write(&target_exe, b"existing-cargo-binary").unwrap();

        let opts = UpdateOptions {
            check: false,
            version: None,
            prerelease: false,
            force: false,
            allow_unverified: false,
            json: true,
            offline: false,
        };

        // Empty assets confirms the Cargo update path does not need GitHub tarballs/SHA256SUMS.
        let make_release = |base: &str, tag: &str, pre: bool| {
            serde_json::json!({
                "tag_name": tag,
                "prerelease": pre,
                "draft": false,
                "html_url": format!("{base}/releases/{tag}"),
                "assets": [],
            })
            .to_string()
            .into_bytes()
        };

        // 1. Missing `cargo` binary yields a clear contextual error and preserves/restores target_exe.
        let (base_missing, handle_missing) = spawn_mock_server(
            move |base| {
                let mut m = HashMap::new();
                m.insert(
                    "/releases/latest".to_string(),
                    (
                        200,
                        "application/json".to_string(),
                        make_release(base, "v99.0.0", false),
                    ),
                );
                m
            },
            1,
        );
        let missing_exec = CargoExecConfig {
            cargo_bin: OsStr::new("tokemon-nonexistent-cargo-bin"),
            cargo_home: None,
        };
        let missing_err =
            run_with_backend(&opts, &base_missing, &target_exe, &missing_exec).unwrap_err();
        handle_missing.join().unwrap();
        assert!(
            missing_err.to_string().contains("not found on PATH"),
            "{missing_err}"
        );
        assert!(target_exe.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let log_path = dir.path().join("cargo-args.log");
            let ok_cargo = dir.path().join("fake-cargo-ok");
            let ok_script = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n",
                log_path.display()
            );
            fs::write(&ok_cargo, ok_script).unwrap();
            fs::set_permissions(&ok_cargo, fs::Permissions::from_mode(0o755)).unwrap();

            // 2. Stable release invokes `cargo install tokemon --version =99.0.0 --locked --force --root <cargo_root>`.
            let (base_stable, handle_stable) = spawn_mock_server(
                move |base| {
                    let mut m = HashMap::new();
                    m.insert(
                        "/releases/latest".to_string(),
                        (
                            200,
                            "application/json".to_string(),
                            make_release(base, "v99.0.0", false),
                        ),
                    );
                    m
                },
                1,
            );
            let ok_exec = CargoExecConfig {
                cargo_bin: ok_cargo.as_os_str(),
                cargo_home: None,
            };
            run_with_backend(&opts, &base_stable, &target_exe, &ok_exec).unwrap();
            handle_stable.join().unwrap();
            let logged_stable: Vec<String> = fs::read_to_string(&log_path)
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect();
            assert_eq!(
                logged_stable,
                vec![
                    "install",
                    "tokemon",
                    "--version",
                    "=99.0.0",
                    "--locked",
                    "--force",
                    "--root",
                    &cargo_root.to_string_lossy(),
                ]
            );

            // 3. Pre-release invokes `cargo install --git ... --tag v99.0.0-alpha.2 tokemon --locked --force --root <cargo_root>`.
            let (base_pre, handle_pre) = spawn_mock_server(
                move |base| {
                    let mut m = HashMap::new();
                    let list = serde_json::json!([
                        {
                            "tag_name": "v99.0.0-alpha.2",
                            "prerelease": true,
                            "draft": false,
                            "html_url": format!("{base}/releases/v99.0.0-alpha.2"),
                            "assets": [],
                        }
                    ])
                    .to_string()
                    .into_bytes();
                    m.insert(
                        "/releases?per_page=100".to_string(),
                        (200, "application/json".to_string(), list),
                    );
                    m
                },
                1,
            );
            let pre_opts = UpdateOptions {
                prerelease: true,
                ..opts.clone()
            };
            run_with_backend(&pre_opts, &base_pre, &target_exe, &ok_exec).unwrap();
            handle_pre.join().unwrap();
            let logged_pre: Vec<String> = fs::read_to_string(&log_path)
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect();
            assert_eq!(
                logged_pre,
                vec![
                    "install",
                    "--git",
                    REPO_GIT_URL,
                    "--tag",
                    "v99.0.0-alpha.2",
                    "tokemon",
                    "--locked",
                    "--force",
                    "--root",
                    &cargo_root.to_string_lossy(),
                ]
            );

            // 4. Failing `cargo` subprocess surfaces stderr in JSON mode.
            let fail_cargo = dir.path().join("fake-cargo-fail");
            fs::write(
                &fail_cargo,
                "#!/bin/sh\necho 'simulated cargo failure' >&2\nexit 1\n",
            )
            .unwrap();
            fs::set_permissions(&fail_cargo, fs::Permissions::from_mode(0o755)).unwrap();
            let (base_fail, handle_fail) = spawn_mock_server(
                move |base| {
                    let mut m = HashMap::new();
                    m.insert(
                        "/releases/latest".to_string(),
                        (
                            200,
                            "application/json".to_string(),
                            make_release(base, "v99.0.0", false),
                        ),
                    );
                    m
                },
                1,
            );
            let fail_exec = CargoExecConfig {
                cargo_bin: fail_cargo.as_os_str(),
                cargo_home: None,
            };
            let fail_err =
                run_with_backend(&opts, &base_fail, &target_exe, &fail_exec).unwrap_err();
            handle_fail.join().unwrap();
            assert!(
                fail_err.to_string().contains("simulated cargo failure"),
                "{fail_err}"
            );

            // 4b. When `--locked` fails due to a yanked dependency, retry once without `--locked`.
            let retry_log = dir.path().join("cargo-retry.log");
            let retry_cargo = dir.path().join("fake-cargo-retry");
            let retry_script = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\ncase \" $* \" in\n  *\" --locked \"*) echo 'warning: package foo is yanked, consider running without --locked' >&2; exit 1 ;;\nesac\nexit 0\n",
                retry_log.display()
            );
            fs::write(&retry_cargo, retry_script).unwrap();
            fs::set_permissions(&retry_cargo, fs::Permissions::from_mode(0o755)).unwrap();
            let (base_retry, handle_retry) = spawn_mock_server(
                move |base| {
                    let mut m = HashMap::new();
                    m.insert(
                        "/releases/latest".to_string(),
                        (
                            200,
                            "application/json".to_string(),
                            make_release(base, "v99.0.0", false),
                        ),
                    );
                    m
                },
                1,
            );
            let retry_exec = CargoExecConfig {
                cargo_bin: retry_cargo.as_os_str(),
                cargo_home: None,
            };
            run_with_backend(&opts, &base_retry, &target_exe, &retry_exec).unwrap();
            handle_retry.join().unwrap();
            let retry_calls: Vec<String> = fs::read_to_string(&retry_log)
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect();
            assert_eq!(retry_calls.len(), 2, "{retry_calls:?}");
            assert!(retry_calls[0].contains("--locked"), "{retry_calls:?}");
            assert!(!retry_calls[1].contains("--locked"), "{retry_calls:?}");
            assert!(should_retry_without_locked(
                "package `pin-project-lite v0.2.16` in Cargo.lock is yanked"
            ));
            assert!(!should_retry_without_locked("simulated cargo failure"));

            // 5. Interactive (non-JSON) mode streams cargo output directly via inherited stdio.
            let (base_stream, handle_stream) = spawn_mock_server(
                move |base| {
                    let mut m = HashMap::new();
                    m.insert(
                        "/releases/latest".to_string(),
                        (
                            200,
                            "application/json".to_string(),
                            make_release(base, "v99.0.0", false),
                        ),
                    );
                    m
                },
                1,
            );
            let stream_opts = UpdateOptions {
                json: false,
                ..opts
            };
            run_with_backend(&stream_opts, &base_stream, &target_exe, &ok_exec).unwrap();
            handle_stream.join().unwrap();
        }
    }

    #[test]
    fn cached_update_check_respects_ttl_offline_and_version_bumps() {
        let dir = TempDir::new().unwrap();
        let cache_path = dir.path().join("update_check.json");
        let fake_exe = dir.path().join(".cargo/bin/tokemon");
        fs::create_dir_all(fake_exe.parent().unwrap()).unwrap();
        fs::write(&fake_exe, b"bin").unwrap();

        // 1. Fresh cache hit avoids any HTTP request and detects available update.
        write_update_cache(
            &cache_path,
            1_000,
            &SemVer::parse("1.2.0").unwrap(),
            "https://example.invalid/releases/tag/v1.2.0",
        );
        let fresh = check_for_update_with_api(
            "http://127.0.0.1:9",
            &cache_path,
            &fake_exe,
            None,
            "1.0.0",
            false,
            false,
            1_000 + 60,
        )
        .unwrap();
        assert!(fresh.update_available);
        assert_eq!(fresh.latest_version, "1.2.0");
        assert_eq!(fresh.install_method, InstallMethod::Cargo);

        // 2. Compiled binary already >= cached version never advertises stale update.
        let already_new = check_for_update_with_api(
            "http://127.0.0.1:9",
            &cache_path,
            &fake_exe,
            None,
            "1.2.0",
            false,
            false,
            1_000 + 60,
        )
        .unwrap();
        assert!(!already_new.update_available);

        // 3. Offline background check reuses stale cache without failing.
        let offline_stale = check_for_update_with_api(
            "http://127.0.0.1:9",
            &cache_path,
            &fake_exe,
            None,
            "1.0.0",
            true,
            false,
            1_000 + UPDATE_CHECK_TTL_SECS + 500,
        )
        .unwrap();
        assert!(offline_stale.update_available);
        assert_eq!(offline_stale.latest_version, "1.2.0");

        // 4. Explicit force refresh in offline mode fails with clear guidance.
        assert!(check_for_update_with_api(
            "http://127.0.0.1:9",
            &cache_path,
            &fake_exe,
            None,
            "1.0.0",
            true,
            true,
            1_000 + 60,
        )
        .is_err());

        // 5. Expired cache queries mock server and updates cache atomically.
        let (base, handle) = spawn_mock_server(
            |_base| {
                let body = serde_json::json!({
                    "tag_name": "v2.5.0",
                    "prerelease": false,
                    "draft": false,
                    "html_url": "https://example.invalid/releases/tag/v2.5.0",
                    "assets": []
                });
                let mut m = HashMap::new();
                m.insert(
                    "/releases/latest".to_string(),
                    (
                        200,
                        "application/json".to_string(),
                        serde_json::to_vec(&body).unwrap(),
                    ),
                );
                m
            },
            1,
        );
        let refreshed = check_for_update_with_api(
            &base,
            &cache_path,
            &fake_exe,
            None,
            "1.0.0",
            false,
            false,
            1_000 + UPDATE_CHECK_TTL_SECS + 1,
        )
        .unwrap();
        handle.join().unwrap();
        assert!(refreshed.update_available);
        assert_eq!(refreshed.latest_version, "2.5.0");
        let saved = read_update_cache(&cache_path).unwrap();
        assert_eq!(saved.latest_version, "2.5.0");
    }

    #[cfg(unix)]
    #[test]
    fn run_for_tui_supports_homebrew_cargo_and_up_to_date_outcomes() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let cache_path = dir.path().join("update_check.json");
        let brew_exe = dir.path().join("opt/homebrew/bin/tokemon");
        fs::create_dir_all(brew_exe.parent().unwrap()).unwrap();
        fs::write(&brew_exe, b"brew-bin").unwrap();

        let log_path = dir.path().join("brew.log");
        let fake_brew = dir.path().join("fake-brew");
        fs::write(
            &fake_brew,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n",
                log_path.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_brew, fs::Permissions::from_mode(0o755)).unwrap();

        let empty_cargo = CargoExecConfig {
            cargo_bin: OsStr::new("cargo"),
            cargo_home: None,
        };
        let opts = UpdateOptions {
            check: false,
            version: None,
            prerelease: false,
            force: false,
            allow_unverified: false,
            json: false,
            offline: false,
        };

        // 1. UpToDate outcome when installed version >= latest.
        let (base_cur, handle_cur) = spawn_mock_server(
            |_base| {
                let body = serde_json::json!({
                    "tag_name": "v1.0.0",
                    "prerelease": false,
                    "draft": false,
                    "html_url": "https://example.invalid/v1.0.0",
                    "assets": []
                });
                let mut m = HashMap::new();
                m.insert(
                    "/releases/latest".to_string(),
                    (
                        200,
                        "application/json".to_string(),
                        serde_json::to_vec(&body).unwrap(),
                    ),
                );
                m
            },
            1,
        );
        let outcome_up = run_for_tui_with_backend(
            &opts,
            &base_cur,
            &brew_exe,
            &empty_cargo,
            fake_brew.as_os_str(),
            &cache_path,
            "1.0.0",
        )
        .unwrap();
        handle_cur.join().unwrap();
        assert_eq!(
            outcome_up,
            UpdateOutcome::UpToDate {
                version: "1.0.0".to_string()
            }
        );

        // 2. Homebrew upgrade runs `brew upgrade mm65x/tap/tokemon` cleanly.
        let (base_new, handle_new) = spawn_mock_server(
            |_base| {
                let body = serde_json::json!({
                    "tag_name": "v1.3.0",
                    "prerelease": false,
                    "draft": false,
                    "html_url": "https://example.invalid/v1.3.0",
                    "assets": []
                });
                let mut m = HashMap::new();
                m.insert(
                    "/releases/latest".to_string(),
                    (
                        200,
                        "application/json".to_string(),
                        serde_json::to_vec(&body).unwrap(),
                    ),
                );
                m
            },
            1,
        );
        let outcome_brew = run_for_tui_with_backend(
            &opts,
            &base_new,
            &brew_exe,
            &empty_cargo,
            fake_brew.as_os_str(),
            &cache_path,
            "1.0.0",
        )
        .unwrap();
        handle_new.join().unwrap();
        assert_eq!(
            outcome_brew,
            UpdateOutcome::Updated {
                from: "1.0.0".to_string(),
                to: "1.3.0".to_string(),
                method: InstallMethod::Homebrew,
            }
        );
        let logged: Vec<String> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(logged, vec!["upgrade", HOMEBREW_FORMULA]);
    }
}
