use std::cmp::Ordering;
use std::fmt::{self, Write as _};
use std::fs::{self, OpenOptions};
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const DEFAULT_API_BASE: &str = "https://api.github.com/repos/mm65x/tokemon";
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMethod {
    Homebrew,
    DevBuild,
    Direct,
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
    release_url: String,
}

#[derive(Debug, Serialize)]
struct UpdateInstallReport {
    current_version: String,
    target_version: String,
    updated: bool,
    status: &'static str,
    release_url: String,
}

/// Detect whether `exe_path` is managed by Homebrew, inside a Cargo target
/// directory, or a directly replaced binary.
#[must_use]
pub fn detect_install_method(exe_path: &Path) -> InstallMethod {
    let normalized = exe_path.to_string_lossy().replace('\\', "/");
    if normalized.contains("/Cellar/")
        || normalized.contains("/homebrew/")
        || normalized.contains("/linuxbrew/")
    {
        return InstallMethod::Homebrew;
    }

    let parts: Vec<&str> = normalized.split('/').collect();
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
        InstallMethod::DevBuild
    } else {
        InstallMethod::Direct
    }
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
    let current_exe = std::env::current_exe()
        .context("failed to determine current executable path")?
        .canonicalize()
        .context("failed to resolve current executable path")?;
    run_with_api_base(opts, DEFAULT_API_BASE, &current_exe)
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
    if opts.offline {
        bail!(
            "Cannot check for updates while offline mode is enabled (disable offline in config or omit --offline)."
        );
    }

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
        return print_check_result(&current, &target_ver, &release.html_url, opts.json);
    }

    enforce_install_guard(target_exe, opts.force)?;

    if !opts.force && requested.is_none() && target_ver <= current {
        return print_up_to_date(
            &current,
            &target_ver,
            &release.html_url,
            opts.json,
            "tokemon {ver} is already up to date.",
        );
    }
    if !opts.force && target_ver == current {
        return print_up_to_date(
            &current,
            &target_ver,
            &release.html_url,
            opts.json,
            "tokemon {ver} is already installed. Pass --force to reinstall.",
        );
    }

    let target_triple = current_target().with_context(|| {
        format!(
            "Pre-built binaries are not available for {}-{}. Install via `cargo install tokemon --force`.",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let asset_name = asset_name_for_target(target_triple);
    let (archive_asset, checksum_asset) =
        resolve_release_assets(&release, &asset_name, opts.allow_unverified)?;

    // Verify target directory is writable before downloading megabytes.
    cleanup_old_windows_backup(target_exe);
    let mut staged_guard = create_staging_file(target_exe)?;

    if !opts.json {
        println!("Downloading {asset_name} ({})...", release.tag_name);
    }
    let archive_bytes = fetch_bytes(
        &agent,
        &archive_asset.browser_download_url,
        MAX_ARCHIVE_BYTES,
    )
    .with_context(|| format!("failed to download {asset_name}"))?;

    verify_release_checksum(
        &agent,
        checksum_asset,
        &release.tag_name,
        &asset_name,
        &archive_bytes,
    )?;

    let is_zip = target_triple.contains("windows");
    install_staged_binary(
        &archive_bytes,
        is_zip,
        &target_ver,
        target_exe,
        &mut staged_guard,
    )?;

    print_install_result(&current, &target_ver, &release.html_url, opts.json)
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
    as_json: bool,
) -> anyhow::Result<()> {
    let update_available = latest > current;
    if as_json {
        let report = CheckReport {
            current_version: current.to_string(),
            latest_version: latest.to_string(),
            update_available,
            release_url: release_url.to_string(),
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if update_available {
        println!(
            "Update available: {current} -> {latest} (run `tokemon update` to install)\n{release_url}"
        );
    } else {
        println!("tokemon {current} is up to date.");
    }
    Ok(())
}

fn print_up_to_date(
    current: &SemVer,
    target_ver: &SemVer,
    release_url: &str,
    as_json: bool,
    template: &str,
) -> anyhow::Result<()> {
    if as_json {
        let report = UpdateInstallReport {
            current_version: current.to_string(),
            target_version: target_ver.to_string(),
            updated: false,
            status: "up_to_date",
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
    as_json: bool,
) -> anyhow::Result<()> {
    if as_json {
        let report = UpdateInstallReport {
            current_version: current.to_string(),
            target_version: target_ver.to_string(),
            updated: true,
            status: "updated",
            release_url: release_url.to_string(),
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("Updated tokemon {current} -> {target_ver}");
    }
    Ok(())
}

fn enforce_install_guard(target_exe: &Path, force: bool) -> anyhow::Result<()> {
    if force {
        return Ok(());
    }
    match detect_install_method(target_exe) {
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
        InstallMethod::Direct => Ok(()),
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
    use std::io::{BufRead, BufReader, Write as _};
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
            InstallMethod::Direct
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
}
