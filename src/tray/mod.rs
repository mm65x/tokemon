//! Cross-platform Taskbar / System Tray subsystem (`tokemon tray`).
//!
//! - **Linux**: Native D-Bus `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu`
//!   + `org.freedesktop.Notifications` + `--waybar` JSON output + XDG autostart.
//! - **Windows**: Native Win32 Notification Area tray icon (`Shell_NotifyIconW`)
//!   + cascading context menu + `NIF_INFO` budget balloon alerts + Startup autostart.
//! - **macOS**: Launches the native SwiftUI `TokemonMenuBar` app or prints live status.

// Platform tray drivers are conditionally compiled per OS while shared protocol,
// icon, and menu code stays compiled everywhere for cross-platform unit tests.
#![allow(dead_code)]

pub mod dbus;
pub mod icon;
pub mod launcher;
pub mod model;
pub mod sni;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use chrono::Utc;

use crate::cli::Cli;
use crate::config::Config;
use crate::cost;
use crate::pipeline;
use crate::source::SourceSet;
use crate::timestamp;
use crate::tray::model::{
    build_snapshot_at, format_copy_summary, format_tooltip_rich, format_waybar_json, BudgetAlert,
    BudgetAlertTracker, TrayIconStyle, TrayMenuAction, TrayMenuModel, TrayMetric, TrayPreferences,
    TrayScope, TraySnapshot,
};

/// CLI options for `tokemon tray`.
#[derive(Debug, Clone)]
pub struct TrayOptions {
    pub scope: Option<TrayScope>,
    pub metric: Option<TrayMetric>,
    pub style: Option<TrayIconStyle>,
    pub interval: Option<u64>,
    pub no_notifications: bool,
    pub once: bool,
    pub waybar: bool,
    pub install_autostart: bool,
    pub uninstall_autostart: bool,
    pub detach: bool,
}

/// Shared runtime state held by the Linux / Windows / macOS tray drivers.
pub struct TrayRuntime {
    pub config: Config,
    pub prefs: TrayPreferences,
    pub snapshot: TraySnapshot,
    pipeline_opts: pipeline::PipelineOptions,
    registry: SourceSet,
    pricing: Option<cost::PricingEngine>,
    alert_tracker: BudgetAlertTracker,
    autostart_enabled: bool,
}

impl TrayRuntime {
    pub fn new(cli: &Cli, config: &Config, opts: &TrayOptions) -> Self {
        let mut prefs = TrayPreferences::load();
        if let Some(scope) = opts.scope {
            prefs.scope = scope;
        }
        if let Some(metric) = opts.metric {
            prefs.metric = metric;
        }
        if let Some(style) = opts.style {
            prefs.icon_style = style;
        }
        if let Some(interval) = opts.interval {
            prefs.refresh_interval_secs = interval.clamp(5, 3600);
        }
        if opts.no_notifications {
            prefs.notifications_enabled = false;
        }

        let pipeline_opts = pipeline::PipelineOptions::from_cli_config(cli, config);
        let registry = SourceSet::new();
        let pricing = if pipeline_opts.no_cost {
            None
        } else {
            cost::PricingEngine::load(pipeline_opts.offline).ok()
        };
        let autostart_enabled = launcher::is_autostart_enabled();

        let snapshot = load_snapshot(&pipeline_opts, &registry, pricing.as_ref(), config, &prefs);

        Self {
            config: config.clone(),
            prefs,
            snapshot,
            pipeline_opts,
            registry,
            pricing,
            alert_tracker: BudgetAlertTracker::default(),
            autostart_enabled,
        }
    }

    /// Reload usage records from local logs / SQLite cache and rebuild [`TraySnapshot`].
    pub fn refresh(&mut self) {
        self.autostart_enabled = launcher::is_autostart_enabled();
        self.snapshot = load_snapshot(
            &self.pipeline_opts,
            &self.registry,
            self.pricing.as_ref(),
            &self.config,
            &self.prefs,
        );
    }

    #[must_use]
    pub fn build_menu(&self) -> TrayMenuModel {
        TrayMenuModel::build(&self.snapshot, &self.prefs, self.autostart_enabled)
    }

    #[must_use]
    pub fn check_budget_alert(&mut self) -> Option<BudgetAlert> {
        if !self.prefs.notifications_enabled {
            return None;
        }
        let today = timestamp::today_in(self.config.timezone);
        self.alert_tracker.check(&self.snapshot, today)
    }

    /// Apply an interactive menu action. Returns `true` if tray visuals/menu should update.
    pub fn apply_action(&mut self, action: &TrayMenuAction) -> bool {
        match action {
            TrayMenuAction::SetScope(scope) => {
                if self.prefs.scope == *scope {
                    return false;
                }
                self.prefs.scope = *scope;
                let _ = self.prefs.save();
                self.refresh();
                true
            }
            TrayMenuAction::SetMetric(metric) => {
                if self.prefs.metric == *metric {
                    return false;
                }
                self.prefs.metric = *metric;
                let _ = self.prefs.save();
                self.refresh();
                true
            }
            TrayMenuAction::SetIconStyle(style) => {
                if self.prefs.icon_style == *style {
                    return false;
                }
                self.prefs.icon_style = *style;
                let _ = self.prefs.save();
                true
            }
            TrayMenuAction::ToggleProvider(id) => {
                if !self.prefs.disabled_providers.remove(id) {
                    self.prefs.disabled_providers.insert(id.clone());
                }
                let _ = self.prefs.save();
                self.refresh();
                true
            }
            TrayMenuAction::EnableAllProviders => {
                if self.prefs.disabled_providers.is_empty() {
                    return false;
                }
                self.prefs.disabled_providers.clear();
                let _ = self.prefs.save();
                self.refresh();
                true
            }
            TrayMenuAction::OpenDashboard => {
                if let Err(err) = launcher::open_dashboard() {
                    eprintln!("[tokemon] Failed to open dashboard: {err}");
                }
                false
            }
            TrayMenuAction::CopySummary => {
                let summary = format_copy_summary(&self.snapshot);
                if let Err(err) = launcher::copy_to_clipboard(&summary) {
                    eprintln!("[tokemon] Failed to copy summary: {err}");
                }
                false
            }
            TrayMenuAction::RefreshNow => {
                self.refresh();
                true
            }
            TrayMenuAction::ToggleNotifications => {
                self.prefs.notifications_enabled = !self.prefs.notifications_enabled;
                let _ = self.prefs.save();
                true
            }
            TrayMenuAction::ToggleAutostart => {
                if self.autostart_enabled {
                    match launcher::uninstall_autostart() {
                        Ok(_) => self.autostart_enabled = false,
                        Err(err) => eprintln!("[tokemon] Failed to disable autostart: {err}"),
                    }
                } else {
                    match launcher::install_autostart() {
                        Ok(_) => self.autostart_enabled = true,
                        Err(err) => eprintln!("[tokemon] Failed to enable autostart: {err}"),
                    }
                }
                true
            }
            TrayMenuAction::Quit => false,
        }
    }
}

fn load_snapshot(
    base_opts: &pipeline::PipelineOptions,
    registry: &SourceSet,
    pricing: Option<&cost::PricingEngine>,
    config: &Config,
    prefs: &TrayPreferences,
) -> TraySnapshot {
    let mut opts = base_opts.clone();
    // Pad by -1 day so local-timezone boundaries and midnight-crossing 60m burn rates are intact.
    let today = timestamp::today_in(config.timezone);
    opts.since = prefs.scope.since_date(today).and_then(|d| d.pred_opt());
    opts.until = None;

    match pipeline::load_with_registry_discovered(registry, &opts, pricing, None) {
        Ok(loaded) => build_snapshot_at(
            &loaded.entries,
            config,
            prefs,
            loaded.pricing_available,
            Utc::now(),
        ),
        Err(err) => {
            eprintln!("[tokemon] Tray data refresh failed: {err}");
            build_snapshot_at(&[], config, prefs, false, Utc::now())
        }
    }
}

/// Entry point for `tokemon tray`.
pub fn run(cli: &Cli, config: &Config, opts: &TrayOptions) -> anyhow::Result<()> {
    if opts.install_autostart {
        let path = launcher::install_autostart()?;
        println!("Installed login autostart entry at {}", path.display());
        return Ok(());
    }
    if opts.uninstall_autostart {
        let removed = launcher::uninstall_autostart()?;
        if removed {
            println!("Removed login autostart entry.");
        } else {
            println!("No login autostart entry found.");
        }
        return Ok(());
    }

    let mut runtime = TrayRuntime::new(cli, config, opts);

    if opts.waybar {
        println!("{}", format_waybar_json(&runtime.snapshot));
        return Ok(());
    }

    if opts.once {
        println!("{}", format_tooltip_rich(&runtime.snapshot));
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        linux::run(&mut runtime)
    }
    #[cfg(target_os = "windows")]
    {
        windows::run(runtime, opts.detach)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = &mut runtime;
        macos::run(&runtime)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        println!("{}", format_tooltip_rich(&runtime.snapshot));
        Ok(())
    }
}
