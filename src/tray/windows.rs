//! Native Windows Notification Area / Taskbar system-tray UI using Win32 FFI
//! (`Shell_NotifyIconW`, `CreateIconFromResourceEx`, `CreatePopupMenu`, `TrackPopupMenu`).
//!
//! Links solely against standard Windows system DLLs (`kernel32`, `user32`, `shell32`)
//! with zero third-party Cargo dependencies.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use crate::tray::icon::render_tray_icon;
use crate::tray::model::{
    format_tooltip_short, BudgetAlert, TrayMenuAction, TrayMenuItem, TrayMenuModel,
};
use crate::tray::TrayRuntime;

type Hwnd = *mut c_void;
type Hinstance = *mut c_void;
type Hicon = *mut c_void;
type Hmenu = *mut c_void;
type Hbrush = *mut c_void;
type Hcursor = *mut c_void;
type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

const WM_DESTROY: u32 = 0x0002;
const WM_TIMER: u32 = 0x0113;
const WM_USER: u32 = 0x0400;
const WM_TRAYICON: u32 = WM_USER + 1;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_CONTEXTMENU: u32 = 0x007B;

const NIM_ADD: u32 = 0x0000_0000;
const NIM_MODIFY: u32 = 0x0000_0001;
const NIM_DELETE: u32 = 0x0000_0002;
const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;
const NIF_INFO: u32 = 0x0000_0010;
const NIIF_WARNING: u32 = 0x0000_0002;
const NIIF_ERROR: u32 = 0x0000_0003;

const MF_STRING: u32 = 0x0000_0000;
const MF_GRAYED: u32 = 0x0000_0001;
const MF_CHECKED: u32 = 0x0000_0008;
const MF_POPUP: u32 = 0x0000_0010;
const MF_SEPARATOR: u32 = 0x0000_0800;

const TPM_RIGHTBUTTON: u32 = 0x0002;
const TPM_NONOTIFY: u32 = 0x0080;
const TPM_RETURNCMD: u32 = 0x0100;

const TRAY_ICON_ID: u32 = 1;
const REFRESH_TIMER_ID: usize = 1;

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: Point,
}

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: WndProc,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: Hinstance,
    h_icon: Hicon,
    h_cursor: Hcursor,
    hbr_background: Hbrush,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: Hicon,
}

#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    h_wnd: Hwnd,
    u_id: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: Hicon,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_timeout_or_version: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: Guid,
    h_balloon_icon: Hicon,
}

// Compile-time ABI sanity checks for x86_64 Windows
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<NotifyIconDataW>() == 976);
    assert!(size_of::<WndClassExW>() == 80);
    assert!(size_of::<Msg>() == 48);
};

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lp_module_name: *const u16) -> Hinstance;
    fn FreeConsole() -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        n_width: i32,
        n_height: i32,
        h_wnd_parent: Hwnd,
        h_menu: Hmenu,
        h_instance: Hinstance,
        lp_param: *mut c_void,
    ) -> Hwnd;
    fn DefWindowProcW(h_wnd: Hwnd, msg: u32, w_param: usize, l_param: isize) -> isize;
    fn DestroyWindow(h_wnd: Hwnd) -> i32;
    fn PostQuitMessage(n_exit_code: i32);
    fn PostMessageW(h_wnd: Hwnd, msg: u32, w_param: usize, l_param: isize) -> i32;
    fn GetMessageW(
        lp_msg: *mut Msg,
        h_wnd: Hwnd,
        w_msg_filter_min: u32,
        w_msg_filter_max: u32,
    ) -> i32;
    fn TranslateMessage(lp_msg: *const Msg) -> i32;
    fn DispatchMessageW(lp_msg: *const Msg) -> isize;
    fn SetTimer(
        h_wnd: Hwnd,
        n_id_event: usize,
        u_elapse: u32,
        lp_timer_func: *const c_void,
    ) -> usize;
    fn KillTimer(h_wnd: Hwnd, u_id_event: usize) -> i32;
    fn CreatePopupMenu() -> Hmenu;
    fn DestroyMenu(h_menu: Hmenu) -> i32;
    fn AppendMenuW(
        h_menu: Hmenu,
        u_flags: u32,
        u_id_new_item: usize,
        lp_new_item: *const u16,
    ) -> i32;
    fn TrackPopupMenu(
        h_menu: Hmenu,
        u_flags: u32,
        x: i32,
        y: i32,
        n_reserved: i32,
        h_wnd: Hwnd,
        prc_rect: *const c_void,
    ) -> i32;
    fn SetForegroundWindow(h_wnd: Hwnd) -> i32;
    fn GetCursorPos(lp_point: *mut Point) -> i32;
    fn CreateIconFromResourceEx(
        presbits: *const u8,
        dw_res_size: u32,
        f_icon: i32,
        dw_ver: u32,
        cx_desired: i32,
        cy_desired: i32,
        flags: u32,
    ) -> Hicon;
    fn DestroyIcon(h_icon: Hicon) -> i32;
    fn RegisterWindowMessageW(lp_string: *const u16) -> u32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dw_message: u32, lp_data: *mut NotifyIconDataW) -> i32;
}

struct WinTrayState {
    runtime: TrayRuntime,
    hwnd: Hwnd,
    hicon: Hicon,
    taskbar_created_msg: u32,
}

thread_local! {
    static WIN_TRAY_STATE: RefCell<Option<WinTrayState>> = const { RefCell::new(None) };
}

/// Run the native Windows system-tray message loop.
pub fn run(runtime: TrayRuntime, detach_console: bool) -> anyhow::Result<()> {
    unsafe {
        if detach_console {
            let _ = FreeConsole();
        }

        let h_instance = GetModuleHandleW(null());
        let class_name = to_wide("TokemonTrayWindowClass");
        let wnd_title = to_wide("Tokemon Tray");

        let wc = WndClassExW {
            cb_size: size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: null_mut(),
            h_cursor: null_mut(),
            hbr_background: null_mut(),
            lpsz_menu_name: null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: null_mut(),
        };
        if RegisterClassExW(&wc) == 0 {
            anyhow::bail!("RegisterClassExW failed for Tokemon tray window");
        }

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            wnd_title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            h_instance,
            null_mut(),
        );
        if hwnd.is_null() {
            anyhow::bail!("CreateWindowExW failed for Tokemon tray window");
        }

        let taskbar_created = RegisterWindowMessageW(to_wide("TaskbarCreated").as_ptr());
        let initial_icon = create_hicon(&runtime);
        let interval_ms = (runtime.prefs.refresh_interval_secs.clamp(5, 3600) as u32) * 1000;

        let mut state = WinTrayState {
            runtime,
            hwnd,
            hicon: initial_icon,
            taskbar_created_msg: taskbar_created,
        };

        add_or_modify_icon(&state, NIM_ADD, None);
        if let Some(alert) = state.runtime.check_budget_alert() {
            add_or_modify_icon(&state, NIM_MODIFY, Some(&alert));
        }

        SetTimer(hwnd, REFRESH_TIMER_ID, interval_ms, null());

        WIN_TRAY_STATE.with(|slot| {
            *slot.borrow_mut() = Some(state);
        });

        let mut msg: Msg = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Cleanup icon and timer on exit
        WIN_TRAY_STATE.with(|slot| {
            if let Some(state) = slot.borrow_mut().take() {
                KillTimer(state.hwnd, REFRESH_TIMER_ID);
                remove_icon(state.hwnd);
                if !state.hicon.is_null() {
                    DestroyIcon(state.hicon);
                }
            }
        });
    }

    Ok(())
}

#[allow(clippy::too_many_lines)]
unsafe extern "system" fn wnd_proc(hwnd: Hwnd, msg: u32, w_param: usize, l_param: isize) -> isize {
    // Handle right-click context menu OUTSIDE the RefCell borrow because TrackPopupMenu
    // runs a nested modal Win32 message loop that can re-entrantly deliver WM_TIMER.
    if msg == WM_TRAYICON {
        let mouse_msg = (l_param as u32) & 0xFFFF;
        if mouse_msg == WM_RBUTTONUP || mouse_msg == WM_CONTEXTMENU {
            let menu_model = WIN_TRAY_STATE.with(|slot| {
                slot.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| s.runtime.build_menu()))
            });
            if let Some(menu_model) = menu_model {
                if let Some(cmd_id) = show_context_menu(hwnd, &menu_model) {
                    if let Some(action) = menu_model.action_for_id(cmd_id).cloned() {
                        if action == TrayMenuAction::Quit {
                            DestroyWindow(hwnd);
                        } else {
                            WIN_TRAY_STATE.with(|slot| {
                                if let Ok(mut guard) = slot.try_borrow_mut() {
                                    if let Some(state) = guard.as_mut() {
                                        if state.runtime.apply_action(&action) {
                                            update_tray_visuals(state);
                                            if let Some(alert) = state.runtime.check_budget_alert()
                                            {
                                                add_or_modify_icon(state, NIM_MODIFY, Some(&alert));
                                            }
                                        }
                                    }
                                }
                            });
                        }
                    }
                }
            }
            return 0;
        }
    }

    let mut handled = false;
    WIN_TRAY_STATE.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            return;
        };
        let Some(state) = guard.as_mut() else {
            return;
        };

        if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
            add_or_modify_icon(state, NIM_ADD, None);
            handled = true;
            return;
        }

        match msg {
            WM_TIMER if w_param == REFRESH_TIMER_ID => {
                state.runtime.refresh();
                update_tray_visuals(state);
                if let Some(alert) = state.runtime.check_budget_alert() {
                    add_or_modify_icon(state, NIM_MODIFY, Some(&alert));
                }
                handled = true;
            }
            WM_TRAYICON => {
                let mouse_msg = (l_param as u32) & 0xFFFF;
                if mouse_msg == WM_LBUTTONDBLCLK || mouse_msg == WM_LBUTTONUP {
                    let _ = state.runtime.apply_action(&TrayMenuAction::OpenDashboard);
                    handled = true;
                }
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                handled = true;
            }
            _ => {}
        }
    });

    if handled {
        0
    } else {
        DefWindowProcW(hwnd, msg, w_param, l_param)
    }
}

unsafe fn update_tray_visuals(state: &mut WinTrayState) {
    let next_icon = create_hicon(&state.runtime);
    if !next_icon.is_null() {
        if !state.hicon.is_null() {
            DestroyIcon(state.hicon);
        }
        state.hicon = next_icon;
    }
    add_or_modify_icon(state, NIM_MODIFY, None);
}

unsafe fn create_hicon(runtime: &TrayRuntime) -> Hicon {
    let image = render_tray_icon(runtime.prefs.icon_style, runtime.snapshot.severity());
    let png = image.to_png();
    CreateIconFromResourceEx(
        png.as_ptr(),
        png.len() as u32,
        1,           // TRUE = icon
        0x0003_0000, // Standard icon resource version
        image.width as i32,
        image.height as i32,
        0,
    )
}

unsafe fn add_or_modify_icon(state: &WinTrayState, message: u32, alert: Option<&BudgetAlert>) {
    let mut nid: NotifyIconDataW = zeroed();
    nid.cb_size = size_of::<NotifyIconDataW>() as u32;
    nid.h_wnd = state.hwnd;
    nid.u_id = TRAY_ICON_ID;
    nid.u_flags = NIF_MESSAGE | NIF_TIP;
    if !state.hicon.is_null() {
        nid.u_flags |= NIF_ICON;
        nid.h_icon = state.hicon;
    }
    nid.u_callback_message = WM_TRAYICON;

    let tip = format_tooltip_short(&state.runtime.snapshot);
    write_wide_fixed(&tip, &mut nid.sz_tip);

    if let Some(alert) = alert {
        nid.u_flags |= NIF_INFO;
        write_wide_fixed(&alert.title, &mut nid.sz_info_title);
        write_wide_fixed(&alert.body, &mut nid.sz_info);
        nid.dw_info_flags = if alert.is_critical {
            NIIF_ERROR
        } else {
            NIIF_WARNING
        };
    }

    let _ = Shell_NotifyIconW(message, &mut nid);
}

unsafe fn remove_icon(hwnd: Hwnd) {
    let mut nid: NotifyIconDataW = zeroed();
    nid.cb_size = size_of::<NotifyIconDataW>() as u32;
    nid.h_wnd = hwnd;
    nid.u_id = TRAY_ICON_ID;
    let _ = Shell_NotifyIconW(NIM_DELETE, &mut nid);
}

unsafe fn show_context_menu(hwnd: Hwnd, model: &TrayMenuModel) -> Option<i32> {
    let hmenu = CreatePopupMenu();
    if hmenu.is_null() {
        return None;
    }
    populate_menu(hmenu, &model.items);

    let mut pt = Point { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    let selected = TrackPopupMenu(
        hmenu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        hwnd,
        null(),
    );
    let _ = PostMessageW(hwnd, 0, 0, 0);
    DestroyMenu(hmenu);
    (selected > 0).then_some(selected)
}

unsafe fn populate_menu(hmenu: Hmenu, items: &[TrayMenuItem]) {
    for item in items {
        match item {
            TrayMenuItem::Separator { .. } => {
                AppendMenuW(hmenu, MF_SEPARATOR, 0, null());
            }
            TrayMenuItem::Action {
                id,
                label,
                enabled,
                checked,
                ..
            } => {
                let mut flags = MF_STRING;
                if !enabled {
                    flags |= MF_GRAYED;
                }
                if checked == &Some(true) {
                    flags |= MF_CHECKED;
                }
                let wide = to_wide(&escape_win32_mnemonic(label));
                AppendMenuW(hmenu, flags, *id as usize, wide.as_ptr());
            }
            TrayMenuItem::Submenu {
                label,
                enabled,
                children,
                ..
            } => {
                let sub = CreatePopupMenu();
                if sub.is_null() {
                    continue;
                }
                populate_menu(sub, children);
                let mut flags = MF_POPUP;
                if !enabled {
                    flags |= MF_GRAYED;
                }
                let wide = to_wide(&escape_win32_mnemonic(label));
                AppendMenuW(hmenu, flags, sub as usize, wide.as_ptr());
            }
        }
    }
}

fn escape_win32_mnemonic(label: &str) -> String {
    label.replace('&', "&&")
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn write_wide_fixed<const N: usize>(s: &str, dest: &mut [u16; N]) {
    if N == 0 {
        return;
    }
    let mut i = 0;
    for unit in s.encode_utf16() {
        if i + 1 >= N {
            break;
        }
        dest[i] = unit;
        i += 1;
    }
    dest[i] = 0;
}
