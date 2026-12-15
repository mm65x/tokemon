//! Platform-independent `org.kde.StatusNotifierItem`, `com.canonical.dbusmenu`,
//! and `org.freedesktop.Notifications` protocol handlers for Linux desktops
//! (KDE Plasma, GNOME AppIndicator, Waybar, Hyprland, Sway, XFCE, Cinnamon, MATE).
//!
//! Kept unconditionally compiled so every D-Bus reply, property map, DBusMenu layout,
//! and click-action dispatch is unit-tested across all operating systems.

use crate::tray::dbus::{DbusMessage, DbusValue};
use crate::tray::icon::IconImage;
use crate::tray::model::{
    format_title, format_tooltip_rich, BudgetAlert, TrayMenuAction, TrayMenuItem, TrayMenuModel,
    TraySnapshot,
};

pub const SNI_OBJECT_PATH: &str = "/StatusNotifierItem";
pub const SNI_INTERFACE: &str = "org.kde.StatusNotifierItem";
pub const DBUSMENU_OBJECT_PATH: &str = "/MenuBar";
pub const DBUSMENU_INTERFACE: &str = "com.canonical.dbusmenu";
pub const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
pub const INTROSPECTABLE_INTERFACE: &str = "org.freedesktop.DBus.Introspectable";
pub const WATCHER_BUS_NAME: &str = "org.kde.StatusNotifierWatcher";
pub const WATCHER_OBJECT_PATH: &str = "/StatusNotifierWatcher";
pub const WATCHER_INTERFACE: &str = "org.kde.StatusNotifierWatcher";
pub const NOTIFICATIONS_BUS_NAME: &str = "org.freedesktop.Notifications";
pub const NOTIFICATIONS_OBJECT_PATH: &str = "/org/freedesktop/Notifications";
pub const NOTIFICATIONS_INTERFACE: &str = "org.freedesktop.Notifications";

/// Outcome of handling an incoming D-Bus method call.
#[derive(Debug, Clone, PartialEq)]
pub struct SniDispatchOutcome {
    pub reply: DbusMessage,
    pub action: Option<TrayMenuAction>,
}

/// Dispatch an incoming D-Bus method call targeting `/StatusNotifierItem` or `/MenuBar`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn handle_method_call(
    msg: &DbusMessage,
    reply_serial_alloc: u32,
    snapshot: &TraySnapshot,
    icon: &IconImage,
    menu: &TrayMenuModel,
    menu_revision: u32,
) -> SniDispatchOutcome {
    let path = msg.path.as_deref().unwrap_or("");
    let iface = msg.interface.as_deref().unwrap_or("");
    let member = msg.member.as_deref().unwrap_or("");
    let dest = msg.sender.clone();

    // Introspectable
    if iface == INTROSPECTABLE_INTERFACE && member == "Introspect" {
        let xml = if path == DBUSMENU_OBJECT_PATH {
            DBUSMENU_INTROSPECT_XML
        } else {
            SNI_INTROSPECT_XML
        };
        return SniDispatchOutcome {
            reply: DbusMessage::method_return(
                reply_serial_alloc,
                msg.serial,
                dest,
                vec![DbusValue::String(xml.to_string())],
            ),
            action: None,
        };
    }

    // org.freedesktop.DBus.Properties
    if iface == PROPERTIES_INTERFACE {
        match member {
            "Get" => {
                let target_iface = msg.body.first().and_then(DbusValue::as_str).unwrap_or("");
                let prop_name = msg.body.get(1).and_then(DbusValue::as_str).unwrap_or("");
                if let Some(val) = get_property(target_iface, prop_name, snapshot, icon) {
                    return SniDispatchOutcome {
                        reply: DbusMessage::method_return(
                            reply_serial_alloc,
                            msg.serial,
                            dest,
                            vec![DbusValue::variant(val)],
                        ),
                        action: None,
                    };
                }
                return SniDispatchOutcome {
                    reply: DbusMessage::error_reply(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        "org.freedesktop.DBus.Error.InvalidArgs",
                        &format!("Unknown property {target_iface}.{prop_name}"),
                    ),
                    action: None,
                };
            }
            "GetAll" => {
                let target_iface = msg.body.first().and_then(DbusValue::as_str).unwrap_or("");
                let dict = get_all_properties(target_iface, snapshot, icon);
                return SniDispatchOutcome {
                    reply: DbusMessage::method_return(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        vec![dict],
                    ),
                    action: None,
                };
            }
            _ => {}
        }
    }

    // org.kde.StatusNotifierItem methods
    if path == SNI_OBJECT_PATH && iface == SNI_INTERFACE {
        match member {
            "Activate" => {
                return SniDispatchOutcome {
                    reply: DbusMessage::method_return(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        Vec::new(),
                    ),
                    action: Some(TrayMenuAction::OpenDashboard),
                };
            }
            "SecondaryActivate" => {
                return SniDispatchOutcome {
                    reply: DbusMessage::method_return(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        Vec::new(),
                    ),
                    action: Some(TrayMenuAction::RefreshNow),
                };
            }
            "ContextMenu" | "Scroll" => {
                return SniDispatchOutcome {
                    reply: DbusMessage::method_return(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        Vec::new(),
                    ),
                    action: None,
                };
            }
            _ => {}
        }
    }

    // com.canonical.dbusmenu methods
    if path == DBUSMENU_OBJECT_PATH && iface == DBUSMENU_INTERFACE {
        match member {
            "GetLayout" => {
                let parent_id = msg.body.first().and_then(DbusValue::as_i32).unwrap_or(0);
                let depth = msg.body.get(1).and_then(DbusValue::as_i32).unwrap_or(-1);
                let root = build_dbusmenu_node(menu, parent_id, depth);
                return SniDispatchOutcome {
                    reply: DbusMessage::method_return(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        vec![DbusValue::Uint32(menu_revision), root],
                    ),
                    action: None,
                };
            }
            "GetGroupProperties" => {
                let mut entries = Vec::new();
                if let Some(DbusValue::Array { items, .. }) = msg.body.first() {
                    for id_val in items {
                        if let Some(id) = id_val.as_i32() {
                            if let Some(item) = menu.find_item(id) {
                                entries.push(DbusValue::Struct(vec![
                                    DbusValue::Int32(id),
                                    dbusmenu_item_props(item),
                                ]));
                            }
                        }
                    }
                }
                return SniDispatchOutcome {
                    reply: DbusMessage::method_return(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        vec![DbusValue::Array {
                            elem_sig: "(ia{sv})".to_string(),
                            items: entries,
                        }],
                    ),
                    action: None,
                };
            }
            "GetProperty" => {
                let id = msg.body.first().and_then(DbusValue::as_i32).unwrap_or(0);
                let prop = msg.body.get(1).and_then(DbusValue::as_str).unwrap_or("");
                if let Some(val) = menu
                    .find_item(id)
                    .and_then(|item| dbusmenu_single_prop(item, prop))
                {
                    return SniDispatchOutcome {
                        reply: DbusMessage::method_return(
                            reply_serial_alloc,
                            msg.serial,
                            dest,
                            vec![DbusValue::variant(val)],
                        ),
                        action: None,
                    };
                }
                return SniDispatchOutcome {
                    reply: DbusMessage::error_reply(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        "org.freedesktop.DBus.Error.InvalidArgs",
                        "Unknown menu property",
                    ),
                    action: None,
                };
            }
            "AboutToShow" => {
                return SniDispatchOutcome {
                    reply: DbusMessage::method_return(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        vec![DbusValue::Bool(false)],
                    ),
                    action: None,
                };
            }
            "AboutToShowGroup" => {
                return SniDispatchOutcome {
                    reply: DbusMessage::method_return(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        vec![
                            DbusValue::Array {
                                elem_sig: "i".to_string(),
                                items: Vec::new(),
                            },
                            DbusValue::Array {
                                elem_sig: "i".to_string(),
                                items: Vec::new(),
                            },
                        ],
                    ),
                    action: None,
                };
            }
            "Event" => {
                let id = msg.body.first().and_then(DbusValue::as_i32).unwrap_or(0);
                let event_id = msg.body.get(1).and_then(DbusValue::as_str).unwrap_or("");
                let action = if event_id == "clicked" {
                    menu.action_for_id(id).cloned()
                } else {
                    None
                };
                return SniDispatchOutcome {
                    reply: DbusMessage::method_return(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        Vec::new(),
                    ),
                    action,
                };
            }
            "EventGroup" => {
                let mut action = None;
                if let Some(DbusValue::Array { items, .. }) = msg.body.first() {
                    for entry in items {
                        if let DbusValue::Struct(fields) = entry {
                            let id = fields.first().and_then(DbusValue::as_i32).unwrap_or(0);
                            let ev = fields.get(1).and_then(DbusValue::as_str).unwrap_or("");
                            if ev == "clicked" {
                                if let Some(found) = menu.action_for_id(id) {
                                    action = Some(found.clone());
                                    break;
                                }
                            }
                        }
                    }
                }
                return SniDispatchOutcome {
                    reply: DbusMessage::method_return(
                        reply_serial_alloc,
                        msg.serial,
                        dest,
                        vec![DbusValue::Array {
                            elem_sig: "i".to_string(),
                            items: Vec::new(),
                        }],
                    ),
                    action,
                };
            }
            _ => {}
        }
    }

    SniDispatchOutcome {
        reply: DbusMessage::error_reply(
            reply_serial_alloc,
            msg.serial,
            dest,
            "org.freedesktop.DBus.Error.UnknownMethod",
            &format!("Unknown method {iface}.{member} on {path}"),
        ),
        action: None,
    }
}

/// Build an `org.freedesktop.Notifications.Notify` D-Bus method call for a budget alert.
#[must_use]
pub fn build_notification_call(serial: u32, alert: &BudgetAlert) -> DbusMessage {
    let urgency = if alert.is_critical { 2u8 } else { 1u8 };
    let hints = DbusValue::string_dict(vec![("urgency".to_string(), DbusValue::Byte(urgency))]);
    DbusMessage::method_call(
        serial,
        NOTIFICATIONS_BUS_NAME,
        NOTIFICATIONS_OBJECT_PATH,
        NOTIFICATIONS_INTERFACE,
        "Notify",
        vec![
            DbusValue::String("Tokemon".to_string()),
            DbusValue::Uint32(0),
            DbusValue::String("utilities-system-monitor".to_string()),
            DbusValue::String(alert.title.clone()),
            DbusValue::String(alert.body.clone()),
            DbusValue::Array {
                elem_sig: "s".to_string(),
                items: Vec::new(),
            },
            hints,
            DbusValue::Int32(6000),
        ],
    )
}

fn get_property(
    iface: &str,
    name: &str,
    snapshot: &TraySnapshot,
    icon: &IconImage,
) -> Option<DbusValue> {
    if iface == DBUSMENU_INTERFACE {
        return match name {
            "Version" => Some(DbusValue::Uint32(3)),
            "TextDirection" => Some(DbusValue::String("ltr".to_string())),
            "Status" => Some(DbusValue::String("normal".to_string())),
            "IconThemePath" => Some(DbusValue::Array {
                elem_sig: "s".to_string(),
                items: Vec::new(),
            }),
            _ => None,
        };
    }

    if iface == SNI_INTERFACE || iface.is_empty() {
        return match name {
            "Category" => Some(DbusValue::String("ApplicationStatus".to_string())),
            "Id" => Some(DbusValue::String("tokemon".to_string())),
            "Title" => Some(DbusValue::String(format!(
                "Tokemon: {}",
                format_title(snapshot)
            ))),
            "Status" => Some(DbusValue::String("Active".to_string())),
            "WindowId" => Some(DbusValue::Int32(0)),
            "IconName" | "OverlayIconName" | "AttentionIconName" | "AttentionMovieName"
            | "IconThemePath" => Some(DbusValue::String(String::new())),
            "IconPixmap" => Some(encode_icon_pixmap(icon)),
            "OverlayIconPixmap" | "AttentionIconPixmap" => Some(DbusValue::Array {
                elem_sig: "(iiay)".to_string(),
                items: Vec::new(),
            }),
            "ToolTip" => Some(DbusValue::Struct(vec![
                DbusValue::String(String::new()),
                DbusValue::Array {
                    elem_sig: "(iiay)".to_string(),
                    items: Vec::new(),
                },
                DbusValue::String(format!("Tokemon ({})", snapshot.scope.label())),
                DbusValue::String(format_tooltip_rich(snapshot)),
            ])),
            "ItemIsMenu" => Some(DbusValue::Bool(false)),
            "Menu" => Some(DbusValue::ObjectPath(DBUSMENU_OBJECT_PATH.to_string())),
            _ => None,
        };
    }

    None
}

fn get_all_properties(iface: &str, snapshot: &TraySnapshot, icon: &IconImage) -> DbusValue {
    let names: &[&str] = if iface == DBUSMENU_INTERFACE {
        &["Version", "TextDirection", "Status", "IconThemePath"]
    } else {
        &[
            "Category",
            "Id",
            "Title",
            "Status",
            "WindowId",
            "IconName",
            "IconPixmap",
            "OverlayIconName",
            "OverlayIconPixmap",
            "AttentionIconName",
            "AttentionIconPixmap",
            "AttentionMovieName",
            "ToolTip",
            "ItemIsMenu",
            "Menu",
            "IconThemePath",
        ]
    };

    let entries = names
        .iter()
        .filter_map(|&n| get_property(iface, n, snapshot, icon).map(|v| (n.to_string(), v)))
        .collect();
    DbusValue::string_dict(entries)
}

fn encode_icon_pixmap(icon: &IconImage) -> DbusValue {
    let argb = icon.to_argb32_be();
    DbusValue::Array {
        elem_sig: "(iiay)".to_string(),
        items: vec![DbusValue::Struct(vec![
            DbusValue::Int32(icon.width as i32),
            DbusValue::Int32(icon.height as i32),
            DbusValue::Array {
                elem_sig: "y".to_string(),
                items: argb.into_iter().map(DbusValue::Byte).collect(),
            },
        ])],
    }
}

fn build_dbusmenu_node(menu: &TrayMenuModel, parent_id: i32, depth: i32) -> DbusValue {
    if parent_id == 0 {
        let children = if depth == 0 {
            Vec::new()
        } else {
            let next_depth = if depth < 0 { -1 } else { depth - 1 };
            menu.items
                .iter()
                .map(|item| DbusValue::variant(encode_menu_item(item, next_depth)))
                .collect()
        };
        let root_props = DbusValue::string_dict(vec![(
            "children-display".to_string(),
            DbusValue::String("submenu".to_string()),
        )]);
        return DbusValue::Struct(vec![
            DbusValue::Int32(0),
            root_props,
            DbusValue::Array {
                elem_sig: "v".to_string(),
                items: children,
            },
        ]);
    }

    if let Some(item) = menu.find_item(parent_id) {
        return encode_menu_item(item, depth);
    }

    DbusValue::Struct(vec![
        DbusValue::Int32(parent_id),
        DbusValue::string_dict(Vec::new()),
        DbusValue::Array {
            elem_sig: "v".to_string(),
            items: Vec::new(),
        },
    ])
}

fn encode_menu_item(item: &TrayMenuItem, depth: i32) -> DbusValue {
    let id = match item {
        TrayMenuItem::Separator { id }
        | TrayMenuItem::Action { id, .. }
        | TrayMenuItem::Submenu { id, .. } => *id,
    };
    let props = dbusmenu_item_props(item);
    let children = match item {
        TrayMenuItem::Submenu { children, .. } if depth != 0 => {
            let next_depth = if depth < 0 { -1 } else { depth - 1 };
            children
                .iter()
                .map(|child| DbusValue::variant(encode_menu_item(child, next_depth)))
                .collect()
        }
        _ => Vec::new(),
    };
    DbusValue::Struct(vec![
        DbusValue::Int32(id),
        props,
        DbusValue::Array {
            elem_sig: "v".to_string(),
            items: children,
        },
    ])
}

fn dbusmenu_item_props(item: &TrayMenuItem) -> DbusValue {
    match item {
        TrayMenuItem::Separator { .. } => DbusValue::string_dict(vec![
            (
                "type".to_string(),
                DbusValue::String("separator".to_string()),
            ),
            ("visible".to_string(), DbusValue::Bool(true)),
        ]),
        TrayMenuItem::Action {
            label,
            enabled,
            checked,
            is_radio,
            ..
        } => {
            let mut entries = vec![
                (
                    "label".to_string(),
                    DbusValue::String(escape_mnemonic(label)),
                ),
                ("enabled".to_string(), DbusValue::Bool(*enabled)),
                ("visible".to_string(), DbusValue::Bool(true)),
            ];
            if let Some(is_checked) = checked {
                entries.push((
                    "toggle-type".to_string(),
                    DbusValue::String(if *is_radio { "radio" } else { "checkmark" }.to_string()),
                ));
                entries.push((
                    "toggle-state".to_string(),
                    DbusValue::Int32(i32::from(*is_checked)),
                ));
            }
            DbusValue::string_dict(entries)
        }
        TrayMenuItem::Submenu { label, enabled, .. } => DbusValue::string_dict(vec![
            (
                "label".to_string(),
                DbusValue::String(escape_mnemonic(label)),
            ),
            ("enabled".to_string(), DbusValue::Bool(*enabled)),
            ("visible".to_string(), DbusValue::Bool(true)),
            (
                "children-display".to_string(),
                DbusValue::String("submenu".to_string()),
            ),
        ]),
    }
}

fn dbusmenu_single_prop(item: &TrayMenuItem, name: &str) -> Option<DbusValue> {
    match (item, name) {
        (TrayMenuItem::Separator { .. }, "type") => {
            Some(DbusValue::String("separator".to_string()))
        }
        (TrayMenuItem::Action { label, .. } | TrayMenuItem::Submenu { label, .. }, "label") => {
            Some(DbusValue::String(escape_mnemonic(label)))
        }
        (
            TrayMenuItem::Action { enabled, .. } | TrayMenuItem::Submenu { enabled, .. },
            "enabled",
        ) => Some(DbusValue::Bool(*enabled)),
        (TrayMenuItem::Submenu { .. }, "children-display") => {
            Some(DbusValue::String("submenu".to_string()))
        }
        (_, "visible") => Some(DbusValue::Bool(true)),
        _ => None,
    }
}

/// Escape underscores in DBusMenu labels (`_` denotes mnemonics in GTK/Qt).
fn escape_mnemonic(label: &str) -> String {
    label.replace('_', "__")
}

const SNI_INTROSPECT_XML: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN"
"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.freedesktop.DBus.Introspectable">
    <method name="Introspect">
      <arg name="xml" type="s" direction="out"/>
    </method>
  </interface>
  <interface name="org.freedesktop.DBus.Properties">
    <method name="Get">
      <arg name="interface" type="s" direction="in"/>
      <arg name="property" type="s" direction="in"/>
      <arg name="value" type="v" direction="out"/>
    </method>
    <method name="GetAll">
      <arg name="interface" type="s" direction="in"/>
      <arg name="properties" type="a{sv}" direction="out"/>
    </method>
  </interface>
  <interface name="org.kde.StatusNotifierItem">
    <method name="ContextMenu">
      <arg name="x" type="i" direction="in"/>
      <arg name="y" type="i" direction="in"/>
    </method>
    <method name="Activate">
      <arg name="x" type="i" direction="in"/>
      <arg name="y" type="i" direction="in"/>
    </method>
    <method name="SecondaryActivate">
      <arg name="x" type="i" direction="in"/>
      <arg name="y" type="i" direction="in"/>
    </method>
    <method name="Scroll">
      <arg name="delta" type="i" direction="in"/>
      <arg name="orientation" type="s" direction="in"/>
    </method>
    <signal name="NewTitle"/>
    <signal name="NewIcon"/>
    <signal name="NewToolTip"/>
    <signal name="NewStatus">
      <arg name="status" type="s"/>
    </signal>
    <property name="Category" type="s" access="read"/>
    <property name="Id" type="s" access="read"/>
    <property name="Title" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="WindowId" type="i" access="read"/>
    <property name="IconName" type="s" access="read"/>
    <property name="IconPixmap" type="a(iiay)" access="read"/>
    <property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
    <property name="ItemIsMenu" type="b" access="read"/>
    <property name="Menu" type="o" access="read"/>
  </interface>
</node>"#;

const DBUSMENU_INTROSPECT_XML: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN"
"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.freedesktop.DBus.Introspectable">
    <method name="Introspect">
      <arg name="xml" type="s" direction="out"/>
    </method>
  </interface>
  <interface name="org.freedesktop.DBus.Properties">
    <method name="Get">
      <arg name="interface" type="s" direction="in"/>
      <arg name="property" type="s" direction="in"/>
      <arg name="value" type="v" direction="out"/>
    </method>
    <method name="GetAll">
      <arg name="interface" type="s" direction="in"/>
      <arg name="properties" type="a{sv}" direction="out"/>
    </method>
  </interface>
  <interface name="com.canonical.dbusmenu">
    <method name="GetLayout">
      <arg name="parentId" type="i" direction="in"/>
      <arg name="recursionDepth" type="i" direction="in"/>
      <arg name="propertyNames" type="as" direction="in"/>
      <arg name="revision" type="u" direction="out"/>
      <arg name="layout" type="(ia{sv}av)" direction="out"/>
    </method>
    <method name="GetGroupProperties">
      <arg name="ids" type="ai" direction="in"/>
      <arg name="propertyNames" type="as" direction="in"/>
      <arg name="properties" type="a(ia{sv})" direction="out"/>
    </method>
    <method name="GetProperty">
      <arg name="id" type="i" direction="in"/>
      <arg name="name" type="s" direction="in"/>
      <arg name="value" type="v" direction="out"/>
    </method>
    <method name="Event">
      <arg name="id" type="i" direction="in"/>
      <arg name="eventId" type="s" direction="in"/>
      <arg name="data" type="v" direction="in"/>
      <arg name="timestamp" type="u" direction="in"/>
    </method>
    <method name="EventGroup">
      <arg name="events" type="a(isvu)" direction="in"/>
      <arg name="idErrors" type="ai" direction="out"/>
    </method>
    <method name="AboutToShow">
      <arg name="id" type="i" direction="in"/>
      <arg name="needUpdate" type="b" direction="out"/>
    </method>
    <method name="AboutToShowGroup">
      <arg name="ids" type="ai" direction="in"/>
      <arg name="updatesNeeded" type="ai" direction="out"/>
      <arg name="idErrors" type="ai" direction="out"/>
    </method>
    <signal name="LayoutUpdated">
      <arg name="revision" type="u"/>
      <arg name="parent" type="i"/>
    </signal>
    <property name="Version" type="u" access="read"/>
    <property name="TextDirection" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
  </interface>
</node>"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::tray::dbus::MSG_METHOD_RETURN;
    use crate::tray::icon::render_tray_icon;
    use crate::tray::model::{build_snapshot_at, TrayPreferences};
    use chrono::Utc;

    #[test]
    fn sni_get_all_dbusmenu_get_layout_and_event_dispatch_roundtrip() {
        let cfg = Config::default();
        let prefs = TrayPreferences::default();
        let snap = build_snapshot_at(&[], &cfg, &prefs, true, Utc::now());
        let icon = render_tray_icon(prefs.icon_style, snap.severity());
        let menu = TrayMenuModel::build(&snap, &prefs, false);

        // 1. Properties.GetAll on StatusNotifierItem round-trips cleanly through binary wire format
        let get_all = DbusMessage::method_call(
            1,
            "org.kde.StatusNotifierItem-1-1",
            SNI_OBJECT_PATH,
            PROPERTIES_INTERFACE,
            "GetAll",
            vec![DbusValue::String(SNI_INTERFACE.to_string())],
        );
        let outcome = handle_method_call(&get_all, 10, &snap, &icon, &menu, 3);
        assert_eq!(outcome.reply.msg_type, MSG_METHOD_RETURN);
        assert!(outcome.action.is_none());
        let wire = outcome.reply.encode();
        let decoded = DbusMessage::decode(&wire).unwrap();
        assert_eq!(decoded.reply_serial, Some(1));

        // 2. DBusMenu.GetLayout round-trips through wire format
        let get_layout = DbusMessage::method_call(
            2,
            "org.kde.StatusNotifierItem-1-1",
            DBUSMENU_OBJECT_PATH,
            DBUSMENU_INTERFACE,
            "GetLayout",
            vec![
                DbusValue::Int32(0),
                DbusValue::Int32(-1),
                DbusValue::Array {
                    elem_sig: "s".to_string(),
                    items: Vec::new(),
                },
            ],
        );
        let layout_out = handle_method_call(&get_layout, 11, &snap, &icon, &menu, 3);
        let layout_wire = layout_out.reply.encode();
        let layout_dec = DbusMessage::decode(&layout_wire).unwrap();
        assert_eq!(layout_dec.body.first().and_then(DbusValue::as_u32), Some(3));

        // 3. Clicking the Refresh Now menu item via DBusMenu.Event triggers TrayMenuAction::RefreshNow
        let refresh_id = (1..100)
            .find(|&id| menu.action_for_id(id) == Some(&TrayMenuAction::RefreshNow))
            .expect("refresh item");
        let click = DbusMessage::method_call(
            3,
            "org.kde.StatusNotifierItem-1-1",
            DBUSMENU_OBJECT_PATH,
            DBUSMENU_INTERFACE,
            "Event",
            vec![
                DbusValue::Int32(refresh_id),
                DbusValue::String("clicked".to_string()),
                DbusValue::variant(DbusValue::Int32(0)),
                DbusValue::Uint32(0),
            ],
        );
        let click_out = handle_method_call(&click, 12, &snap, &icon, &menu, 3);
        assert_eq!(click_out.action, Some(TrayMenuAction::RefreshNow));

        // 4. SNI Activate triggers OpenDashboard
        let activate = DbusMessage::method_call(
            4,
            "org.kde.StatusNotifierItem-1-1",
            SNI_OBJECT_PATH,
            SNI_INTERFACE,
            "Activate",
            vec![DbusValue::Int32(0), DbusValue::Int32(0)],
        );
        let act_out = handle_method_call(&activate, 13, &snap, &icon, &menu, 3);
        assert_eq!(act_out.action, Some(TrayMenuAction::OpenDashboard));

        // 5. Freedesktop Notifications call encodes/decodes cleanly
        let notif = build_notification_call(
            14,
            &BudgetAlert {
                title: "Tokemon: Daily budget Warning".to_string(),
                body: "85% used ($8.50 / $10.00)".to_string(),
                is_critical: false,
            },
        );
        let notif_dec = DbusMessage::decode(&notif.encode()).unwrap();
        assert_eq!(notif_dec.member.as_deref(), Some("Notify"));
    }
}
