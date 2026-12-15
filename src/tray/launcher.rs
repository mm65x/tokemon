//! Cross-platform helpers for launching `tokemon top`, copying to the OS clipboard,
//! and installing/removing login autostart entries on Linux (XDG) and Windows (Startup).

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::paths;

/// Resolve the path to the current `tokemon` executable (falling back to `"tokemon"`).
#[must_use]
pub fn current_executable_str() -> String {
    env::current_exe()
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
        .unwrap_or_else(|| "tokemon".to_string())
}

/// Launch `tokemon top` in the user's preferred terminal emulator.
pub fn open_dashboard() -> std::io::Result<()> {
    let exe = current_executable_str();
    open_dashboard_with_exe(&exe)
}

#[cfg(target_os = "linux")]
fn open_dashboard_with_exe(exe: &str) -> std::io::Result<()> {
    // Check explicit $TERMINAL first
    if let Ok(term) = env::var("TERMINAL") {
        let term = term.trim();
        if !term.is_empty() && Command::new(term).args(["-e", exe, "top"]).spawn().is_ok() {
            return Ok(());
        }
    }

    let candidates: &[(&str, &[&str])] = &[
        ("x-terminal-emulator", &["-e"]),
        ("ghostty", &["-e"]),
        ("kitty", &["-e"]),
        ("alacritty", &["-e"]),
        ("wezterm", &["start", "--"]),
        ("foot", &["-e"]),
        ("gnome-terminal", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["-e"]),
        ("xterm", &["-e"]),
    ];

    for (bin, prefix) in candidates {
        let mut cmd = Command::new(bin);
        cmd.args(*prefix).arg(exe).arg("top");
        if cmd.spawn().is_ok() {
            return Ok(());
        }
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "No supported terminal emulator found (set $TERMINAL to configure one)",
    ))
}

#[cfg(target_os = "windows")]
fn open_dashboard_with_exe(exe: &str) -> std::io::Result<()> {
    // Prefer Windows Terminal (`wt.exe`) if installed; fall back to `cmd /c start`.
    if Command::new("wt.exe").args([exe, "top"]).spawn().is_ok() {
        return Ok(());
    }
    Command::new("cmd.exe")
        .args(["/C", "start", "", exe, "top"])
        .spawn()
        .map(|_| ())
}

#[cfg(target_os = "macos")]
fn open_dashboard_with_exe(exe: &str) -> std::io::Result<()> {
    let script = format!(
        "tell application \"Terminal\" to do script \"{} top\"",
        exe.replace('\\', "\\\\").replace('"', "\\\"")
    );
    Command::new("osascript")
        .args(["-e", &script])
        .spawn()
        .map(|_| ())
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
fn open_dashboard_with_exe(exe: &str) -> std::io::Result<()> {
    Command::new(exe).arg("top").spawn().map(|_| ())
}

/// Copy `text` to the system clipboard using standard OS utilities.
pub fn copy_to_clipboard(text: &str) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let candidates: &[(&str, &[&str])] = &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ];
        for (bin, args) in candidates {
            if pipe_to_command(bin, args, text).is_ok() {
                return Ok(());
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "No clipboard utility found (install wl-copy, xclip, or xsel)",
        ))
    }
    #[cfg(target_os = "windows")]
    {
        pipe_to_command("clip.exe", &[], text)
    }
    #[cfg(target_os = "macos")]
    {
        pipe_to_command("pbcopy", &[], text)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = text;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Clipboard copy is not supported on this platform",
        ))
    }
}

fn pipe_to_command(bin: &str, args: &[&str], text: &str) -> std::io::Result<()> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes())?;
    }
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("{bin} exited with {status}")))
    }
}

/// Platform-specific login autostart descriptor path.
#[must_use]
pub fn autostart_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        windows_autostart_path(&windows_startup_dir())
    }
    #[cfg(not(target_os = "windows"))]
    {
        linux_autostart_path(&linux_autostart_dir())
    }
}

#[cfg(not(target_os = "windows"))]
fn linux_autostart_dir() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("autostart");
        }
    }
    paths::home_dir().join(".config").join("autostart")
}

#[cfg(target_os = "windows")]
fn windows_startup_dir() -> PathBuf {
    if let Ok(appdata) = env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Startup");
        }
    }
    paths::home_dir()
        .join("AppData")
        .join("Roaming")
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Startup")
}

#[must_use]
pub fn linux_autostart_path(autostart_dir: &Path) -> PathBuf {
    autostart_dir.join("tokemon-tray.desktop")
}

#[must_use]
pub fn windows_autostart_path(startup_dir: &Path) -> PathBuf {
    startup_dir.join("tokemon-tray.vbs")
}

/// Generate a standard XDG Desktop Entry file for Linux login autostart.
#[must_use]
pub fn render_linux_desktop_entry(exe_path: &str) -> String {
    let escaped = exe_path.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name=Tokemon Tray\n\
         Comment=Live LLM token and cost monitor in the system tray\n\
         Exec=\"{escaped}\" tray\n\
         Icon=utilities-system-monitor\n\
         Terminal=false\n\
         Categories=Utility;Development;\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

/// Generate a silent Windows VBScript launcher for the Startup folder so `tokemon.exe tray`
/// starts without flashing a console window on login.
#[must_use]
pub fn render_windows_startup_vbs(exe_path: &str) -> String {
    let escaped = exe_path.replace('"', "\"\"");
    format!(
        "Set WshShell = CreateObject(\"WScript.Shell\")\r\n\
         WshShell.Run \"\"\"{escaped}\"\" tray --detach\", 0, False\r\n"
    )
}

/// Return whether the login autostart entry is currently installed.
#[must_use]
pub fn is_autostart_enabled() -> bool {
    autostart_path().exists()
}

/// Install the login autostart entry for the current OS and return the written path.
pub fn install_autostart() -> std::io::Result<PathBuf> {
    let exe = current_executable_str();
    let path = autostart_path();
    install_autostart_at(&path, &exe, cfg!(target_os = "windows"))?;
    Ok(path)
}

pub fn install_autostart_at(path: &Path, exe: &str, is_windows: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let content = if is_windows {
        render_windows_startup_vbs(exe)
    } else {
        render_linux_desktop_entry(exe)
    };
    fs::write(path, content)
}

/// Remove the login autostart entry if present. Returns `true` if a file was removed.
pub fn uninstall_autostart() -> std::io::Result<bool> {
    let path = autostart_path();
    uninstall_autostart_at(&path)
}

pub fn uninstall_autostart_at(path: &Path) -> std::io::Result<bool> {
    if path.exists() {
        fs::remove_file(path)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_and_windows_autostart_files_install_and_uninstall_cleanly() {
        let tmp = tempfile::tempdir().unwrap();

        let linux_file = linux_autostart_path(tmp.path());
        install_autostart_at(&linux_file, "/usr/local/bin/tokemon", false).unwrap();
        let desktop = fs::read_to_string(&linux_file).unwrap();
        assert!(desktop.contains("[Desktop Entry]"));
        assert!(desktop.contains("Exec=\"/usr/local/bin/tokemon\" tray"));
        assert!(desktop.contains("Terminal=false"));
        assert!(uninstall_autostart_at(&linux_file).unwrap());
        assert!(!linux_file.exists());
        assert!(!uninstall_autostart_at(&linux_file).unwrap());

        let win_file = windows_autostart_path(tmp.path());
        install_autostart_at(&win_file, r"C:\Program Files\Tokemon\tokemon.exe", true).unwrap();
        let vbs = fs::read_to_string(&win_file).unwrap();
        assert!(vbs.contains("WScript.Shell"));
        assert!(vbs.contains("tray --detach"));
        assert!(vbs.contains(", 0, False"));
        assert!(uninstall_autostart_at(&win_file).unwrap());
        assert!(!win_file.exists());
    }
}
