use std::env;
use std::path::PathBuf;

/// VSCode-compatible editor forks that store extensions in globalStorage
const VSCODE_FORKS: &[&str] = &[
    "Code",
    "Code - Insiders",
    "Cursor",
    "Windsurf",
    "VSCodium",
    "Positron",
];

const ENV_HOME: &str = "TOKEMON_HOME";
const ENV_CACHE_DIR: &str = "TOKEMON_CACHE_DIR";
const ENV_CONFIG_DIR: &str = "TOKEMON_CONFIG_DIR";

#[must_use]
fn non_empty_path(value: Option<&str>) -> Option<PathBuf> {
    value.filter(|v| !v.is_empty()).map(PathBuf::from)
}

#[must_use]
fn resolve_home_dir(env_home: Option<&str>) -> PathBuf {
    if let Some(home) = non_empty_path(env_home) {
        return home;
    }

    directories::BaseDirs::new().map_or_else(
        || {
            eprintln!("[tokemon] Warning: could not determine home directory");
            PathBuf::from(".")
        },
        |d| d.home_dir().to_path_buf(),
    )
}

#[must_use]
fn resolve_cache_dir(env_cache_dir: Option<&str>, env_home: Option<&str>) -> PathBuf {
    if let Some(cache) = non_empty_path(env_cache_dir) {
        return cache;
    }
    if let Some(home) = non_empty_path(env_home) {
        return home.join(".cache/tokemon");
    }

    directories::ProjectDirs::from("", "", "tokemon").map_or_else(
        || home_dir().join(".cache/tokemon"),
        |d| d.cache_dir().to_path_buf(),
    )
}

#[must_use]
fn resolve_config_dir(env_config_dir: Option<&str>, env_home: Option<&str>) -> PathBuf {
    if let Some(config) = non_empty_path(env_config_dir) {
        return config;
    }
    if let Some(home) = non_empty_path(env_home) {
        return home.join(".config/tokemon");
    }

    directories::ProjectDirs::from("", "", "tokemon").map_or_else(
        || home_dir().join(".config/tokemon"),
        |d| d.config_dir().to_path_buf(),
    )
}

pub fn home_dir() -> PathBuf {
    let env_home = env::var(ENV_HOME).ok();
    resolve_home_dir(env_home.as_deref())
}

pub fn cache_dir() -> PathBuf {
    let env_cache = env::var(ENV_CACHE_DIR).ok();
    let env_home = env::var(ENV_HOME).ok();
    resolve_cache_dir(env_cache.as_deref(), env_home.as_deref())
}

pub fn config_dir() -> PathBuf {
    let env_config = env::var(ENV_CONFIG_DIR).ok();
    let env_home = env::var(ENV_HOME).ok();
    resolve_config_dir(env_config.as_deref(), env_home.as_deref())
}

/// Return `path` with `suffix` appended cleanly at the `OsString` level (e.g. `usage.db-wal`).
#[must_use]
pub(crate) fn sqlite_sidecar_path(path: &std::path::Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Atomically write `bytes` to `path` with `0600` Unix permissions on the target file.
///
/// When `harden_parent_dir` is `true`, creates parent directories with `0700` permissions
/// (for tokemon-owned config/cache directories). When `false`, creates missing parents
/// with default permissions without mutating existing parent directory permissions.
pub(crate) fn write_file_atomic_private(
    path: &std::path::Path,
    bytes: &[u8],
    harden_parent_dir: bool,
) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            if harden_parent_dir {
                ensure_private_dir(parent)?;
            } else {
                std::fs::create_dir_all(parent)?;
            }
        }
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tokemon.tmp");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    std::fs::write(&tmp_path, bytes)?;
    let _ = set_private_file_permissions(&tmp_path);

    match std::fs::rename(&tmp_path, path) {
        Ok(()) => Ok(()),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied
            ) && path.exists() =>
        {
            if let Err(rm_err) = std::fs::remove_file(path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(rm_err);
            }
            if let Err(rename_err) = std::fs::rename(&tmp_path, path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(rename_err);
            }
            Ok(())
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(err)
        }
    }
}

#[must_use]
pub(crate) fn app_support_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        home_dir().join("Library/Application Support")
    } else if cfg!(target_os = "linux") {
        home_dir().join(".config")
    } else if let Some(home) = non_empty_path(env::var(ENV_HOME).ok().as_deref()) {
        home.join("AppData/Roaming")
    } else {
        directories::BaseDirs::new().map_or_else(PathBuf::new, |d| d.data_dir().to_path_buf())
    }
}

/// Create `path` (and missing parents) and restrict permissions to `0700` on Unix.
pub fn ensure_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Restrict `path` permissions to owner-only read/write (`0600`) on Unix.
pub fn set_private_file_permissions(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Return the Cursor globalStorage SQLite database path (`state.vscdb`), whether or not it exists yet.
#[must_use]
pub fn cursor_global_storage_db() -> PathBuf {
    app_support_dir().join("Cursor/User/globalStorage/state.vscdb")
}

pub fn vscode_global_storage_dirs() -> Vec<PathBuf> {
    let base = app_support_dir();

    VSCODE_FORKS
        .iter()
        .map(|fork| base.join(fork).join("User/globalStorage"))
        .filter(|p| p.exists())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_home_dir_override_and_ignores_empty() {
        let custom = resolve_home_dir(Some("/tmp/tokemon-sandbox"));
        assert_eq!(custom, PathBuf::from("/tmp/tokemon-sandbox"));

        let fallback = resolve_home_dir(Some(""));
        assert_eq!(fallback, resolve_home_dir(None));
    }

    #[test]
    fn resolves_cache_dir_with_explicit_and_home_precedence() {
        let explicit = resolve_cache_dir(Some("/tmp/explicit-cache"), Some("/tmp/tokemon-sandbox"));
        assert_eq!(explicit, PathBuf::from("/tmp/explicit-cache"));

        let from_home = resolve_cache_dir(None, Some("/tmp/tokemon-sandbox"));
        assert_eq!(
            from_home,
            PathBuf::from("/tmp/tokemon-sandbox/.cache/tokemon")
        );

        let empty_explicit_uses_home = resolve_cache_dir(Some(""), Some("/tmp/tokemon-sandbox"));
        assert_eq!(
            empty_explicit_uses_home,
            PathBuf::from("/tmp/tokemon-sandbox/.cache/tokemon")
        );
    }

    #[test]
    fn resolves_config_dir_with_explicit_and_home_precedence() {
        let explicit =
            resolve_config_dir(Some("/tmp/explicit-config"), Some("/tmp/tokemon-sandbox"));
        assert_eq!(explicit, PathBuf::from("/tmp/explicit-config"));

        let from_home = resolve_config_dir(None, Some("/tmp/tokemon-sandbox"));
        assert_eq!(
            from_home,
            PathBuf::from("/tmp/tokemon-sandbox/.config/tokemon")
        );

        let empty_explicit_uses_home = resolve_config_dir(Some(""), Some("/tmp/tokemon-sandbox"));
        assert_eq!(
            empty_explicit_uses_home,
            PathBuf::from("/tmp/tokemon-sandbox/.config/tokemon")
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_and_file_permissions_enforce_owner_only_modes() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!("tokemon_perms_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let nested = root.join("sub");
        ensure_private_dir(&nested).unwrap();

        let dir_mode = std::fs::metadata(&nested).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);

        let secret_file = nested.join("secret.json");
        std::fs::write(&secret_file, b"{}").unwrap();
        set_private_file_permissions(&secret_file).unwrap();

        let file_mode = std::fs::metadata(&secret_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);

        let _ = std::fs::remove_dir_all(&root);
    }
}
