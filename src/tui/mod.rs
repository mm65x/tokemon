mod app;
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

use std::time::Duration;

use ratatui::layout::Rect;

use crate::config::Config;
use app::{App, Scope};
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

        if let Some(mut event) = next {
            loop {
                if let Event::Resize(width, height) = &event {
                    terminal_area = Rect::new(0, 0, *width, *height);
                }
                app.handle_event(&event, terminal_area);

                if app.should_quit {
                    break;
                }

                match events.try_next() {
                    Ok(next_event) => {
                        event = next_event;
                    }
                    Err(_) => {
                        break;
                    }
                }
            }
        }

        if app.should_quit {
            break;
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

    Ok(terminal.finish()?)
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
