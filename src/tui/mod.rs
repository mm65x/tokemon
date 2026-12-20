mod app;
pub(crate) mod command;
pub(crate) mod diff;
mod event;
pub(crate) mod hit;
mod sample;
pub(crate) mod settings_state;
pub(crate) mod source_editor;
mod sparkline_data;
mod terminal;
mod theme;
mod views;
mod watcher;
mod widgets;

use std::io::{self, BufRead as _, Write as _};
use std::process::Stdio;
use std::time::Duration;

use ratatui::layout::Rect;

use crate::config::Config;
use crate::update::UpdateOutcome;
use app::{App, Scope};
use command::ExternalAction;
use event::{Event, EventHandler};

/// Default data poll interval (seconds).
const DEFAULT_TICK_SECS: u64 = 2;

/// Target frame rate for rendering.
const RENDER_FPS: u64 = 30;

/// Run the TUI dashboard.
///
/// This is the entry point called from `main.rs` when the user runs
/// `tokemon top`. It sets up the terminal, event loop, and runs until
/// the user quits.
///
/// # Errors
///
/// Returns an error if terminal initialisation fails.
pub fn run(
    config: &Config,
    initial_view: &str,
    tick_interval: u64,
    offline: bool,
    sample: bool,
) -> anyhow::Result<()> {
    let scope = parse_scope(initial_view);

    let tick_secs = if tick_interval == 0 {
        DEFAULT_TICK_SECS
    } else {
        tick_interval
    };

    // Build a single-threaded tokio runtime for the async event loop.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    runtime.block_on(async { run_async(config, scope, tick_secs, offline, false, sample).await })
}

/// Run the keyboard-driven configuration editor without requiring a dashboard session.
pub fn run_config(config: &Config, offline: bool) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    runtime.block_on(async {
        run_async(
            config,
            Scope::Today,
            DEFAULT_TICK_SECS,
            offline,
            true,
            false,
        )
        .await
    })
}

/// Run the guided editor for user-defined local sources.
pub fn run_source_config(config: &Config) -> anyhow::Result<()> {
    theme::set_theme(config.theme);
    source_editor::run()
}

async fn run_async(
    config: &Config,
    scope: Scope,
    tick_secs: u64,
    offline: bool,
    config_only: bool,
    sample: bool,
) -> anyhow::Result<()> {
    theme::set_theme(config.theme);
    crate::currency::set_active_from_config(
        Some(config.display_currency.as_str()),
        config.fx_rate,
        offline || config.offline,
    );
    let mut terminal = terminal::init()?;
    let mut terminal_area = Rect::from(terminal.size()?);
    let mut app = if sample {
        App::new_sample(config, scope)
    } else {
        App::new(config, scope, offline)
    };
    app.config_only = config_only;
    app.show_settings = config_only;
    app.terminal_area = terminal_area;
    app.sync_table_viewport(terminal_area);

    let mut events = EventHandler::new(Duration::from_secs(tick_secs));
    events.start();

    // Start the file watcher / background poller thread (disabled in sample mode).
    // It will send Event::DataChanged when changed source files hit the cache.
    if !sample {
        let event_tx = events.sender();
        watcher::start(event_tx, Duration::from_secs(tick_secs));
    }

    // Check for a newer release in the background using the 6h disk cache.
    if !sample && !config_only && !offline && !config.offline && config.check_updates {
        spawn_update_check(events.sender(), false, false);
    }

    // Poll subscription quota (Codex logs are local; Antigravity needs network).
    if !sample && !config_only {
        spawn_quota_poll(events.sender(), !(offline || config.offline));
    }

    // Render initial state immediately before waiting on events.
    terminal.draw(|frame| {
        let area = frame.area();
        terminal_area = area;
        app.terminal_area = area;
        views::dashboard::render(frame, &app);
    })?;
    app.sync_table_viewport(terminal_area);
    app.dirty = false;

    // Main loop
    let mut was_animating = app.has_active_highlights();
    loop {
        let next = if was_animating {
            match tokio::time::timeout(Duration::from_millis(1000 / RENDER_FPS), events.next())
                .await
            {
                Ok(Some(evt)) => Some(evt),
                Ok(None) => break,
                Err(_) => None,
            }
        } else {
            match events.next().await {
                Some(evt) => Some(evt),
                None => break,
            }
        };

        if let Some(first) = next {
            drain_pending_events(&mut events, &mut app, &mut terminal_area, first);
        }

        if app.should_quit {
            break;
        }

        if app.take_pending_update_check() {
            spawn_update_check(events.sender(), offline || app.config.offline, true);
        }

        if app.take_pending_quota_refresh() && !sample && !config_only {
            spawn_quota_refresh_once(events.sender(), !(offline || app.config.offline));
        }

        if let Some(action) = app.take_pending_external_action() {
            if handle_external_action(
                &mut app,
                &mut terminal,
                &mut events,
                &mut terminal_area,
                action,
            )? {
                return restart_current_binary();
            }
        }

        let is_animating = app.has_active_highlights();
        if was_animating && !is_animating {
            app.dirty = true;
        }
        was_animating = is_animating;

        // Only redraw when state changed or highlight animations are fading
        if app.dirty || is_animating {
            terminal.draw(|frame| {
                let area = frame.area();
                terminal_area = area;
                app.terminal_area = area;
                views::dashboard::render(frame, &app);
            })?;
            app.sync_table_viewport(terminal_area);
            app.dirty = false;
        }
    }

    events.stop();
    Ok(terminal.finish()?)
}

enum SuspendedUpdateAction {
    Restart,
    Updated { from: String, to: String },
    UpToDate(String),
    Failed(String),
}

fn drain_pending_events(
    events: &mut EventHandler,
    app: &mut App,
    terminal_area: &mut Rect,
    initial: Event,
) {
    let mut event = initial;
    loop {
        if let Event::Resize(width, height) = &event {
            *terminal_area = Rect::new(0, 0, *width, *height);
        }
        app.handle_event(&event, *terminal_area);

        if app.should_quit {
            break;
        }

        match events.try_next() {
            Ok(next_event) => event = next_event,
            Err(_) => break,
        }
    }
}

fn handle_external_action(
    app: &mut App,
    terminal: &mut terminal::TerminalSession,
    events: &mut EventHandler,
    terminal_area: &mut Rect,
    action: ExternalAction,
) -> anyhow::Result<bool> {
    match action {
        ExternalAction::Restart => {
            events.stop();
            terminal.suspend()?;
            Ok(true)
        }
        ExternalAction::RunUpdate(opts) => {
            events.stop();
            terminal.suspend()?;
            let outcome = run_suspended_update(&opts);
            if matches!(outcome, SuspendedUpdateAction::Restart) {
                return Ok(true);
            }
            terminal.resume()?;
            *terminal_area = Rect::from(terminal.size()?);
            app.terminal_area = *terminal_area;
            app.sync_table_viewport(*terminal_area);
            match outcome {
                SuspendedUpdateAction::Updated { from, to } => {
                    app.handle_update_applied(&from, &to);
                }
                SuspendedUpdateAction::UpToDate(ver) => {
                    app.handle_update_up_to_date(&ver);
                }
                SuspendedUpdateAction::Failed(err) => {
                    app.handle_update_failed(&err);
                }
                SuspendedUpdateAction::Restart => {}
            }
            events.start();
            Ok(false)
        }
        ExternalAction::RunCliSubcommand(args) => {
            events.stop();
            terminal.suspend()?;
            let res = run_suspended_cli_subcommand(&args);
            terminal.resume()?;
            *terminal_area = Rect::from(terminal.size()?);
            app.terminal_area = *terminal_area;
            app.sync_table_viewport(*terminal_area);
            let is_quota_cmd = args.first().map(String::as_str) == Some("quota");
            match res {
                Ok(sub) => {
                    app.mark_cli_subcommand_finished(&sub);
                    if is_quota_cmd && !app.sample_mode {
                        spawn_quota_refresh_once(events.sender(), !app.config.offline);
                    }
                }
                Err(err) => app.handle_update_failed(&err.to_string()),
            }
            events.start();
            Ok(false)
        }
    }
}

/// How often subscription quota is refreshed while the dashboard is open.
const QUOTA_POLL_INTERVAL: Duration = Duration::from_secs(30);

/// Guard against piling up overlapping `agy usage` calls during bursty file events.
static QUOTA_REFRESH_IN_FLIGHT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn collect_and_send_quota(
    tx: &tokio::sync::mpsc::UnboundedSender<Event>,
    include_antigravity: bool,
) -> bool {
    use std::sync::atomic::Ordering;
    if QUOTA_REFRESH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return true;
    }
    let report = crate::quota::collect(crate::quota::CollectOptions {
        include_antigravity,
    });
    QUOTA_REFRESH_IN_FLIGHT.store(false, Ordering::SeqCst);
    tx.send(Event::QuotaUpdated(report)).is_ok()
}

fn spawn_quota_poll(tx: tokio::sync::mpsc::UnboundedSender<Event>, include_antigravity: bool) {
    std::thread::spawn(move || loop {
        if !collect_and_send_quota(&tx, include_antigravity) {
            break;
        }
        std::thread::sleep(QUOTA_POLL_INTERVAL);
    });
}

fn spawn_quota_refresh_once(
    tx: tokio::sync::mpsc::UnboundedSender<Event>,
    include_antigravity: bool,
) {
    std::thread::spawn(move || {
        let _ = collect_and_send_quota(&tx, include_antigravity);
    });
}

fn spawn_update_check(
    tx: tokio::sync::mpsc::UnboundedSender<Event>,
    offline: bool,
    explicit: bool,
) {
    std::thread::spawn(move || {
        let result =
            crate::update::check_for_update_cached(offline, explicit).map_err(|e| e.to_string());
        let _ = tx.send(Event::UpdateCheckFinished { result, explicit });
    });
}

fn wait_for_cooked_line(prompt: &str) -> String {
    println!();
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().lock().read_line(&mut line);
    line
}

fn run_suspended_update(opts: &crate::update::UpdateOptions) -> SuspendedUpdateAction {
    match crate::update::run_for_tui(opts) {
        Ok(UpdateOutcome::Updated { from, to, .. }) => {
            let reply = wait_for_cooked_line(&format!(
                "Updated tokemon v{from} -> v{to}. Press [r] + Enter to restart now, or Enter to return: "
            ));
            if reply.trim().eq_ignore_ascii_case("r") {
                SuspendedUpdateAction::Restart
            } else {
                SuspendedUpdateAction::Updated { from, to }
            }
        }
        Ok(UpdateOutcome::UpToDate { version }) => {
            let _ = wait_for_cooked_line("Press Enter to return to tokemon...");
            SuspendedUpdateAction::UpToDate(version)
        }
        Err(err) => {
            let msg = format!("{err:#}");
            eprintln!("\nUpdate failed: {msg}");
            let _ = wait_for_cooked_line("Press Enter to return to tokemon...");
            SuspendedUpdateAction::Failed(err.to_string())
        }
    }
}

fn run_suspended_cli_subcommand(args: &[String]) -> anyhow::Result<String> {
    let exe = std::env::current_exe()?;
    let label_parts: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .take_while(|a| !a.starts_with('-'))
        .collect();
    let label = if label_parts.is_empty() {
        "command".to_string()
    } else {
        label_parts.join(" ")
    };
    let status = std::process::Command::new(&exe)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;
    let _ = wait_for_cooked_line("Press Enter to return to tokemon...");
    if status.success() {
        Ok(label)
    } else {
        anyhow::bail!("`tokemon {label}` exited with {status}");
    }
}

fn restart_current_binary() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(&exe).args(&args).exec();
        Err(err.into())
    }
    #[cfg(not(unix))]
    {
        let status = std::process::Command::new(&exe)
            .args(&args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()?;
        let code = match status.code() {
            Some(c) => c,
            None => 0,
        };
        std::process::exit(code);
    }
}

fn parse_scope(initial_view: &str) -> Scope {
    match initial_view.to_ascii_lowercase().as_str() {
        "week" | "w" => Scope::Week,
        "month" | "m" => Scope::Month,
        "all" | "all-time" | "alltime" | "a" => Scope::AllTime,
        _ => Scope::Today,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_scope_handles_all_views_and_aliases() {
        assert_eq!(parse_scope("today"), Scope::Today);
        assert_eq!(parse_scope("week"), Scope::Week);
        assert_eq!(parse_scope("w"), Scope::Week);
        assert_eq!(parse_scope("MONTH"), Scope::Month);
        assert_eq!(parse_scope("m"), Scope::Month);
        assert_eq!(parse_scope("all"), Scope::AllTime);
        assert_eq!(parse_scope("all-time"), Scope::AllTime);
        assert_eq!(parse_scope("alltime"), Scope::AllTime);
        assert_eq!(parse_scope("A"), Scope::AllTime);
        assert_eq!(parse_scope("unknown"), Scope::Today);
    }
}
