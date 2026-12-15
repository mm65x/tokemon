//! Native Linux taskbar / system-tray daemon implementing `org.kde.StatusNotifierItem`
//! and `com.canonical.dbusmenu` over D-Bus (KDE Plasma, GNOME AppIndicator, Waybar,
//! Hyprland, Sway, XFCE, Cinnamon, MATE).

use std::time::{Duration, Instant};

use anyhow::Context;

use crate::tray::dbus::transport::SessionBus;
use crate::tray::dbus::{DbusMessage, DbusValue, MSG_METHOD_CALL, MSG_SIGNAL};
use crate::tray::icon::render_tray_icon;
use crate::tray::model::TrayMenuAction;
use crate::tray::sni::{
    self, DBUSMENU_INTERFACE, DBUSMENU_OBJECT_PATH, SNI_INTERFACE, SNI_OBJECT_PATH,
    WATCHER_BUS_NAME, WATCHER_INTERFACE, WATCHER_OBJECT_PATH,
};
use crate::tray::TrayRuntime;

/// Run the native Linux StatusNotifierItem system-tray event loop.
#[allow(clippy::too_many_lines)]
pub fn run(runtime: &mut TrayRuntime) -> anyhow::Result<()> {
    let mut bus = SessionBus::connect().context(
        "Failed to connect to the Linux D-Bus session bus (ensure a desktop session is active, \
         or use `tokemon tray --waybar` / `--once` for bar scripts)",
    )?;

    let bus_name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    bus.call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "RequestName",
        vec![DbusValue::String(bus_name.clone()), DbusValue::Uint32(0)],
    )
    .context("Failed to acquire StatusNotifierItem bus name")?;

    // Watch for StatusNotifierWatcher restarts (e.g. Waybar / Plasma / GNOME Shell reload)
    let match_rule = format!(
        "type='signal',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{WATCHER_BUS_NAME}'"
    );
    let _ = bus.call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "AddMatch",
        vec![DbusValue::String(match_rule)],
    );

    if let Err(err) = register_with_watcher(&mut bus, &bus_name) {
        eprintln!(
            "[tokemon] Warning: StatusNotifierWatcher registration failed ({err}). \
             On GNOME, install the AppIndicator / KStatusNotifierItem extension; \
             will retry automatically when a tray host appears."
        );
    }

    let mut menu_revision = 1_u32;
    let mut icon = render_tray_icon(runtime.prefs.icon_style, runtime.snapshot.severity());
    let mut menu = runtime.build_menu();
    let mut last_refresh = Instant::now();

    if let Some(alert) = runtime.check_budget_alert() {
        let serial = bus.alloc_serial();
        let _ = bus.send(&sni::build_notification_call(serial, &alert));
    }

    loop {
        let refresh_every = Duration::from_secs(runtime.prefs.refresh_interval_secs.max(5));
        let until_refresh = refresh_every.saturating_sub(last_refresh.elapsed());
        let poll_timeout = until_refresh.min(Duration::from_millis(500));

        match bus.next_message(poll_timeout) {
            Ok(Some(msg)) => {
                if msg.msg_type == MSG_METHOD_CALL {
                    let reply_serial = bus.alloc_serial();
                    let outcome = sni::handle_method_call(
                        &msg,
                        reply_serial,
                        &runtime.snapshot,
                        &icon,
                        &menu,
                        menu_revision,
                    );
                    if let Err(err) = bus.send(&outcome.reply) {
                        eprintln!("[tokemon] Warning: D-Bus reply failed: {err}");
                    }
                    if let Some(action) = outcome.action {
                        if action == TrayMenuAction::Quit {
                            break;
                        }
                        if runtime.apply_action(&action) {
                            icon = render_tray_icon(
                                runtime.prefs.icon_style,
                                runtime.snapshot.severity(),
                            );
                            menu = runtime.build_menu();
                            menu_revision = menu_revision.wrapping_add(1).max(1);
                            emit_refresh_signals(&mut bus, menu_revision);
                            if matches!(action, TrayMenuAction::RefreshNow) {
                                last_refresh = Instant::now();
                            }
                            if let Some(alert) = runtime.check_budget_alert() {
                                let serial = bus.alloc_serial();
                                let _ = bus.send(&sni::build_notification_call(serial, &alert));
                            }
                        }
                    }
                } else if msg.msg_type == MSG_SIGNAL
                    && msg.member.as_deref() == Some("NameOwnerChanged")
                    && msg.body.first().and_then(DbusValue::as_str) == Some(WATCHER_BUS_NAME)
                {
                    let new_owner = msg.body.get(2).and_then(DbusValue::as_str).unwrap_or("");
                    if !new_owner.is_empty() {
                        let _ = register_with_watcher(&mut bus, &bus_name);
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!("[tokemon] D-Bus session closed: {err}");
                break;
            }
        }

        if last_refresh.elapsed() >= refresh_every {
            runtime.refresh();
            icon = render_tray_icon(runtime.prefs.icon_style, runtime.snapshot.severity());
            menu = runtime.build_menu();
            menu_revision = menu_revision.wrapping_add(1).max(1);
            emit_refresh_signals(&mut bus, menu_revision);
            last_refresh = Instant::now();
            if let Some(alert) = runtime.check_budget_alert() {
                let serial = bus.alloc_serial();
                let _ = bus.send(&sni::build_notification_call(serial, &alert));
            }
        }
    }

    Ok(())
}

fn register_with_watcher(bus: &mut SessionBus, bus_name: &str) -> std::io::Result<()> {
    bus.call(
        WATCHER_BUS_NAME,
        WATCHER_OBJECT_PATH,
        WATCHER_INTERFACE,
        "RegisterStatusNotifierItem",
        vec![DbusValue::String(bus_name.to_string())],
    )?;
    Ok(())
}

fn emit_refresh_signals(bus: &mut SessionBus, menu_revision: u32) {
    let signals = [
        (SNI_OBJECT_PATH, SNI_INTERFACE, "NewIcon", Vec::new()),
        (SNI_OBJECT_PATH, SNI_INTERFACE, "NewTitle", Vec::new()),
        (SNI_OBJECT_PATH, SNI_INTERFACE, "NewToolTip", Vec::new()),
        (
            SNI_OBJECT_PATH,
            SNI_INTERFACE,
            "NewStatus",
            vec![DbusValue::String("Active".to_string())],
        ),
        (
            DBUSMENU_OBJECT_PATH,
            DBUSMENU_INTERFACE,
            "LayoutUpdated",
            vec![DbusValue::Uint32(menu_revision), DbusValue::Int32(0)],
        ),
    ];
    for (path, iface, member, body) in signals {
        let serial = bus.alloc_serial();
        let sig = DbusMessage::signal(serial, path, iface, member, body);
        let _ = bus.send(&sig);
    }
}
