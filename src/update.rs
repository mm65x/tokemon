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

impl SemVer {
    /// Parse `"X.Y.Z"`, `"vX.Y.Z"`, or `"X.Y.Z-pre.1"` (ignoring `+build` metadata).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let without_v = trimmed.strip_prefix('v').unwrap_or(trimmed);
        let without_build = without_v.split('+').next()?;
        let (core, pre) = match without_build.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
            Some((_, _)) => return None,
            None => (without_build, None),
        };

        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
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
                        let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                            (Ok(na), Ok(nb)) => na.cmp(&nb),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => sa.cmp(sb),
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

/// Detect whether `exe_path` is managed by Homebrew, inside a Cargo target
/// directory, or a directly replaced binary.
#[must_use]
pub fn detect_install_method(exe_path: &Path) -> InstallMethod {
    let normalized = exe_path.to_string_lossy().replace('\\', "/");
    if normalized.contains("/Cellar/")
        || normalized.contains("/homebrew/")
        || normalized.contains("/linuxbrew/")
    {
        InstallMethod::Homebrew
    } else if normalized.contains("/target/debug/") || normalized.contains("/target/release/") {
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
    cleanup_old_windows_backup(&current_exe);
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
        bail!("Cannot check for updates in --offline mode.");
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
        print_check_result(&current, &target_ver, &release.html_url, opts.json)?;
        return Ok(());
    }

    enforce_install_guard(target_exe, opts.force)?;

    if !opts.force && requested.is_none() && target_ver <= current {
        println!("tokemon {current} is already up to date.");
        return Ok(());
    }
    if !opts.force && target_ver == current {
        println!("tokemon {current} is already installed. Pass --force to reinstall.");
        return Ok(());
    }

    let target_triple = current_target().with_context(|| {
        format!(
            "Pre-built binaries are not available for {}-{}. Install via `cargo install tokemon --force`.",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let asset_name = asset_name_for_target(target_triple);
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

    println!("Downloading {asset_name} ({})...", release.tag_name);
    let archive_bytes = fetch_bytes(
        &agent,
        &archive_asset.browser_download_url,
        MAX_ARCHIVE_BYTES,
    )
    .with_context(|| format!("failed to download {asset_name}"))?;

    verify_release_checksum(
        &agent,
        &release,
        &asset_name,
        &archive_bytes,
        opts.allow_unverified,
    )?;

    let is_zip = target_triple.contains("windows");
    install_staged_binary(&archive_bytes, is_zip, &target_ver, target_exe)?;

    println!("Updated tokemon {current} -> {target_ver}");
    Ok(())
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

    if url.starts_with(api_base) {
        if let Ok(token) = std::env::var("GITHUB_TOKEN") {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                req = req.set("Authorization", &format!("Bearer {trimmed}"));
            }
        }
    }

    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) => {
            bail!("Release not found at {url}");
        }
        Err(ureq::Error::Status(status @ (403 | 429), r)) => {
            let remaining = r.header("X-RateLimit-Remaining").unwrap_or("unknown");
            bail!("GitHub API request failed (HTTP {status}, remaining quota: {remaining}). Set GITHUB_TOKEN to increase limits.");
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
        return api_get_json(agent, api_base, &url);
    }
    if prerelease {
        let url = format!("{api_base}/releases?per_page=10");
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
    release: &GitHubRelease,
    asset_name: &str,
    archive_bytes: &[u8],
    allow_unverified: bool,
) -> anyhow::Result<()> {
    let checksum_asset = release.assets.iter().find(|a| a.name == CHECKSUMS_FILENAME);
    let Some(asset) = checksum_asset else {
        if allow_unverified {
            eprintln!(
                "[tokemon] Warning: {CHECKSUMS_FILENAME} not published for {}; proceeding without checksum check",
                release.tag_name
            );
            return Ok(());
        }
        bail!(
            "Release {} does not publish {CHECKSUMS_FILENAME}. Re-run with --allow-unverified to skip checksum verification.",
            release.tag_name
        );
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

fn staging_path_beside(target_exe: &Path) -> anyhow::Result<PathBuf> {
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
    Ok(parent.join(format!(".tokemon-update-{pid}-{nanos}{suffix}")))
}

fn install_staged_binary(
    archive_bytes: &[u8],
    is_zip: bool,
    target_ver: &SemVer,
    target_exe: &Path,
) -> anyhow::Result<()> {
    let staged_path = staging_path_beside(target_exe)?;
    // Verify target directory is writable before extraction.
    {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged_path)
            .with_context(|| {
                format!(
                    "cannot write staging binary in {}; check directory permissions",
                    staged_path.parent().map_or_else(
                        || target_exe.display().to_string(),
                        |p| p.display().to_string()
                    )
                )
            })?;
    }
    let mut guard = TempFileGuard::new(staged_path.clone());

    extract_binary(archive_bytes, is_zip, &staged_path)?;
    set_executable_permissions(&staged_path)?;
    verify_staged_binary(&staged_path, target_ver)?;

    swap_binary(&staged_path, target_exe)?;
    guard.disarm();
    Ok(())
}

#[cfg(unix)]
fn set_executable_permissions(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("failed to set executable permissions on {}", path.display()))
}

#[cfg(not(unix))]
fn set_executable_permissions(_path: &Path) -> anyhow::Result<()> {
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
    let expected = format!("tokemon {target_ver}");
    if !version_line.trim().starts_with(&expected) {
        bail!(
            "downloaded binary reported unexpected version '{}' (expected '{expected}')",
            version_line.trim()
        );
    }
    Ok(())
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
        let _ = fs::remove_file(&backup);
    }
    let had_existing = target_exe.exists();
    if had_existing {
        fs::rename(target_exe, &backup).with_context(|| {
            format!("failed to move existing {} to backup", target_exe.display())
        })?;
    }
    if let Err(err) = fs::rename(staged_path, target_exe) {
        if had_existing {
            let _ = fs::rename(&backup, target_exe);
        }
        return Err(err).with_context(|| {
            format!(
                "failed to replace {} with {}",
                target_exe.display(),
                staged_path.display()
            )
        });
    }
    Ok(())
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
    #[cfg(unix)]
    {
        if is_zip {
            bail!("ZIP archives are not supported on Unix targets");
        }
        extract_tar_gz_binary(archive_bytes, dest)
    }
    #[cfg(windows)]
    {
        if !is_zip {
            bail!("tar.gz archives are not supported on Windows targets");
        }
        extract_zip_binary(archive_bytes, dest)
    }
}

#[cfg(unix)]
fn extract_tar_gz_binary(archive_bytes: &[u8], dest: &Path) -> anyhow::Result<()> {
    let decoder = flate2::read::GzDecoder::new(io::Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(decoder);

    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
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
            let written = io::copy(&mut entry, &mut out)?;
            if written == 0 {
                bail!("extracted binary in archive is empty");
            }
            return Ok(());
        }
    }

    bail!("archive did not contain expected 'tokemon' binary")
}

#[cfg(windows)]
fn extract_zip_binary(archive_bytes: &[u8], dest: &Path) -> anyhow::Result<()> {
    let mut archive = zip::ZipArchive::new(io::Cursor::new(archive_bytes))
        .context("failed to read release ZIP archive")?;

    for idx in 0..archive.len() {
        let mut file = archive.by_index(idx)?;
        if file.is_dir() {
            continue;
        }
        let Some(safe_path) = file.enclosed_name().map(Path::to_path_buf) else {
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
            let written = io::copy(&mut file, &mut out)?;
            if written == 0 {
                bail!("extracted binary in archive is empty");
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
        let alpha_2 = SemVer::parse("0.5.0-alpha.2").unwrap();
        let alpha_10 = SemVer::parse("0.5.0-alpha.10").unwrap();
        let with_build = SemVer::parse("v0.5.0+build123").unwrap();

        assert!(stable_old < stable_new);
        assert!(alpha_2 < alpha_10);
        assert!(alpha_10 < stable_new);
        assert_eq!(stable_new, with_build);

        assert!(SemVer::parse("not-a-version").is_none());
        assert!(SemVer::parse("1.2").is_none());
        assert!(SemVer::parse("1.2.3-").is_none());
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
                // Write raw bytes for traversal tests as well as normal entries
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
    fn extract_binary_and_rejects_traversal() {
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

        let (missing_archive, _) = build_test_archive(&[("README.md", b"docs")]);
        assert!(extract_binary(&missing_archive, is_zip, &dir.path().join("missing")).is_err());

        // Reject archives containing parent directory traversal entries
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
                let reason = if status == 200 { "OK" } else { "Not Found" };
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
    fn mock_server_check_and_checksum_mismatch_and_self_replace() {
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

        let make_routes = |base: &str,
                           sums_text: String|
         -> HashMap<String, (u16, String, Vec<u8>)> {
            let release_json = serde_json::json!({
                "tag_name": "v99.0.0",
                "prerelease": false,
                "draft": false,
                "html_url": format!("{base}/releases/v99.0.0"),
                "assets": [
                    { "name": asset_name, "browser_download_url": format!("{base}/download/{asset_name}") },
                    { "name": CHECKSUMS_FILENAME, "browser_download_url": format!("{base}/download/{CHECKSUMS_FILENAME}") }
                ]
            })
            .to_string()
            .into_bytes();
            let mut m = HashMap::new();
            m.insert(
                "/releases/latest".to_string(),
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
            m.insert(
                format!("/download/{CHECKSUMS_FILENAME}"),
                (200, "text/plain".to_string(), sums_text.into_bytes()),
            );
            m
        };

        // 1. Check mode (--check)
        let (base_a, handle_a) = spawn_mock_server(
            |base| make_routes(base, format!("{good_sha}  {asset_name}\n")),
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

        // 2. Checksum mismatch preserves existing file
        let (base_b, handle_b) = spawn_mock_server(
            |base| make_routes(base, format!("{bad_sha}  {asset_name}\n")),
            3,
        );
        let install_opts = UpdateOptions {
            check: false,
            ..check_opts
        };
        let err = run_with_api_base(&install_opts, &base_b, &target_exe).unwrap_err();
        handle_b.join().unwrap();
        assert!(err.to_string().contains("SHA-256 mismatch"), "{err}");
        assert_eq!(fs::read(&target_exe).unwrap(), b"old-binary");

        // 3. Full Unix atomic replacement with executable verification
        #[cfg(unix)]
        {
            let (base_c, handle_c) = spawn_mock_server(
                |base| make_routes(base, format!("{good_sha}  {asset_name}\n")),
                3,
            );
            run_with_api_base(&install_opts, &base_c, &target_exe).unwrap();
            handle_c.join().unwrap();
            assert_eq!(fs::read(&target_exe).unwrap(), script_bytes);
        }
    }
}
