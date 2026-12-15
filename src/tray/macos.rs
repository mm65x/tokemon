//! macOS bridge for `tokemon tray`.
//!
//! On macOS, the native SwiftUI menu bar app lives in `macos/` (`TokemonMenuBar`).
//! This helper launches an installed `TokemonMenuBar` app/binary if present, or prints
//! clear setup instructions while `--once` and `--waybar` remain available directly.

use std::path::PathBuf;
use std::process::Command;

use crate::tray::model::format_tooltip_rich;
use crate::tray::TrayRuntime;

pub fn run(runtime: &TrayRuntime) -> anyhow::Result<()> {
    let app_candidates = [
        PathBuf::from("/Applications/TokemonMenuBar.app"),
        crate::paths::home_dir().join("Applications/TokemonMenuBar.app"),
    ];
    for app in app_candidates {
        if app.exists() {
            Command::new("open").arg(&app).spawn()?;
            println!("Launched {}", app.display());
            return Ok(());
        }
    }

    println!("{}", format_tooltip_rich(&runtime.snapshot));
    println!();
    println!(
        "Note: On macOS, use the native SwiftUI menu bar app (`swift run --package-path macos TokemonMenuBar`)."
    );
    println!(
        "The built-in `tokemon tray` daemon provides the native system tray on Linux and Windows."
    );
    Ok(())
}
