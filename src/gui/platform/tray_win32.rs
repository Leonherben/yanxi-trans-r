use std::sync::atomic::{AtomicIsize, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetSystemMetrics, HICON, IMAGE_FLAGS, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
    SM_CXSMICON, SM_CYSMICON, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
    WNDCLASSEXW,
};
use windows::core::PCWSTR;

use crate::config::SelectionMode;
use crate::gui::platform::TrayCallbacks;

const WM_TRAY_CALLBACK: u32 = WM_APP + 10;
const ID_TRAY_ICON: u32 = 1;
const ID_MENU_TOGGLE: usize = 1001;
const ID_MENU_HISTORY: usize = 1002;
const ID_MENU_SETTINGS: usize = 1003;
const ID_MENU_EXIT: usize = 1004;
const ID_MENU_MODE_COMPANION: usize = 1010;
const ID_MENU_MODE_AUTOMATIC: usize = 1011;
const ID_MENU_MODE_MANUAL: usize = 1012;

static TRAY_CALLBACKS: Mutex<Option<TrayCallbacks>> = Mutex::new(None);
static TRAY_INITIAL_TIP: Mutex<String> = Mutex::new(String::new());
static WM_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static TRAY_HICON: AtomicIsize = AtomicIsize::new(0);
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TRAY_MODE: AtomicU8 = AtomicU8::new(0);

pub(crate) struct Win32TrayHandle {
    hwnd: isize,
}

impl Drop for Win32TrayHandle {
    fn drop(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.hwnd as *mut core::ffi::c_void)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        if let Ok(mut guard) = TRAY_CALLBACKS.lock() {
            *guard = None;
        }
    }
}

fn encode_mode(mode: SelectionMode) -> u8 {
    match mode {
        SelectionMode::Companion => 0,
        SelectionMode::Automatic => 1,
        SelectionMode::Manual => 2,
    }
}

fn decode_mode(raw: u8) -> SelectionMode {
    match raw {
        1 => SelectionMode::Automatic,
        2 => SelectionMode::Manual,
        _ => SelectionMode::Companion,
    }
}

fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn load_tray_hicon() -> Option<HICON> {
    let ico = include_bytes!("../../../assets/icon.ico");
    if ico.len() < 6 {
        return None;
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if count == 0 || ico.len() < 6 + count * 16 {
        return None;
    }
    let cx = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    let cy = unsafe { GetSystemMetrics(SM_CYSMICON) }.max(16);
    let mut best: Option<(i32, usize, usize)> = None;
    for i in 0..count {
        let off = 6 + i * 16;
        let w = if ico[off] == 0 { 256 } else { ico[off] as i32 };
        let size =
            u32::from_le_bytes([ico[off + 8], ico[off + 9], ico[off + 10], ico[off + 11]]) as usize;
        let data_off = u32::from_le_bytes([
            ico[off + 12],
            ico[off + 13],
            ico[off + 14],
            ico[off + 15],
        ]) as usize;
        if size == 0 || data_off + size > ico.len() {
            continue;
        }
        let diff = (w - cx).abs();
        if best.is_none_or(|(best_diff, _, _)| diff < best_diff) {
            best = Some((diff, data_off, data_off + size));
        }
    }
    let (_, start, end) = best?;
    unsafe { CreateIconFromResourceEx(&ico[start..end], true, 0x0003_0000, cx, cy, IMAGE_FLAGS(0)) }
        .ok()
}

fn build_notify_icon_data(hwnd: HWND, hicon: HICON, tip: &str) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ID_TRAY_ICON,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: hicon,
        ..Default::default()
    };
    let encoded: Vec<u16> = tip.encode_utf16().collect();
    let max_copy = encoded.len().min(nid.szTip.len().saturating_sub(1));
    nid.szTip[..max_copy].copy_from_slice(&encoded[..max_copy]);
    nid
}

fn add_tray_icon(hwnd: HWND) {
    let raw_icon = TRAY_HICON.load(Ordering::Relaxed);
    let hicon = HICON(raw_icon as *mut core::ffi::c_void);
    let tip = TRAY_INITIAL_TIP
        .lock()
        .ok()
        .map(|g| g.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "言蹊翻译 (Alt+Q)".to_owned());
    let nid = build_notify_icon_data(hwnd, hicon, &tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

pub(crate) fn update_tooltip(tip: &str) {
    if let Ok(mut guard) = TRAY_INITIAL_TIP.lock() {
        *guard = tip.to_owned();
    }
    let raw_hwnd = TRAY_HWND.load(Ordering::Relaxed);
    if raw_hwnd == 0 {
        return;
    }
    let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
    let mut nid = build_notify_icon_data(hwnd, HICON::default(), tip);
    nid.uFlags = NIF_TIP;
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub(crate) fn update_mode(mode: SelectionMode) {
    TRAY_MODE.store(encode_mode(mode), Ordering::Relaxed);
}

fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ID_TRAY_ICON,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn show_context_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let toggle_label = wide_null("显示 / 隐藏悬浮窗");
        let mode_menu_label = wide_null("选词模式");
        let companion_label = wide_null("按需划词");
        let automatic_label = wide_null("划选即译");
        let manual_label = wide_null("手动模式");
        let history_label = wide_null("翻译历史");
        let settings_label = wide_null("设置");
        let exit_label = wide_null("退出");

        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_MENU_TOGGLE,
            PCWSTR(toggle_label.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        if let Ok(sub_menu) = CreatePopupMenu() {
            let current_mode = decode_mode(TRAY_MODE.load(Ordering::Relaxed));
            let mode_flag = |selected: bool| {
                MF_STRING | if selected { MF_CHECKED } else { MF_UNCHECKED }
            };
            let _ = AppendMenuW(
                sub_menu,
                mode_flag(current_mode == SelectionMode::Companion),
                ID_MENU_MODE_COMPANION,
                PCWSTR(companion_label.as_ptr()),
            );
            let _ = AppendMenuW(
                sub_menu,
                mode_flag(current_mode == SelectionMode::Automatic),
                ID_MENU_MODE_AUTOMATIC,
                PCWSTR(automatic_label.as_ptr()),
            );
            let _ = AppendMenuW(
                sub_menu,
                mode_flag(current_mode == SelectionMode::Manual),
                ID_MENU_MODE_MANUAL,
                PCWSTR(manual_label.as_ptr()),
            );
            if AppendMenuW(
                menu,
                MF_POPUP,
                sub_menu.0 as usize,
                PCWSTR(mode_menu_label.as_ptr()),
            )
            .is_err()
            {
                let _ = DestroyMenu(sub_menu);
            }
        }

        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_MENU_HISTORY,
            PCWSTR(history_label.as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_MENU_SETTINGS,
            PCWSTR(settings_label.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_MENU_EXIT, PCWSTR(exit_label.as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

fn invoke_tray_cb(pick: impl FnOnce(&TrayCallbacks) -> Arc<dyn Fn() + Send + Sync>) {
    let cb = TRAY_CALLBACKS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(pick));
    if let Some(cb) = cb {
        cb();
    }
}

fn invoke_mode_cb(mode: SelectionMode) {
    update_mode(mode);
    let cb = TRAY_CALLBACKS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|c| Arc::clone(&c.on_set_mode)));
    if let Some(cb) = cb {
        cb(mode);
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_msg = WM_TASKBAR_CREATED.load(Ordering::Relaxed);
    if taskbar_msg != 0 && msg == taskbar_msg {
        add_tray_icon(hwnd);
        return LRESULT(0);
    }

    match msg {
        WM_TRAY_CALLBACK => {
            let event = (lparam.0 as u32) & 0xFFFF;
            if event == WM_LBUTTONUP {
                invoke_tray_cb(|c| Arc::clone(&c.on_toggle));
            } else if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                show_context_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            match cmd {
                ID_MENU_TOGGLE => invoke_tray_cb(|c| Arc::clone(&c.on_toggle)),
                ID_MENU_MODE_COMPANION => invoke_mode_cb(SelectionMode::Companion),
                ID_MENU_MODE_AUTOMATIC => invoke_mode_cb(SelectionMode::Automatic),
                ID_MENU_MODE_MANUAL => invoke_mode_cb(SelectionMode::Manual),
                ID_MENU_HISTORY => invoke_tray_cb(|c| Arc::clone(&c.on_history)),
                ID_MENU_SETTINGS => invoke_tray_cb(|c| Arc::clone(&c.on_settings)),
                ID_MENU_EXIT => {
                    remove_tray_icon(hwnd);
                    invoke_tray_cb(|c| Arc::clone(&c.on_exit));
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            remove_tray_icon(hwnd);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            remove_tray_icon(hwnd);
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub(crate) fn start_tray_icon(
    initial_mode: SelectionMode,
    initial_tooltip: &str,
    callbacks: TrayCallbacks,
) -> Option<Win32TrayHandle> {
    update_mode(initial_mode);
    if let Ok(mut guard) = TRAY_INITIAL_TIP.lock() {
        *guard = initial_tooltip.to_owned();
    }
    if let Ok(mut guard) = TRAY_CALLBACKS.lock() {
        *guard = Some(callbacks);
    }

    let (hwnd_tx, hwnd_rx) = std::sync::mpsc::sync_channel::<isize>(1);
    let spawned = std::thread::Builder::new()
        .name("yanxi-win-tray".into())
        .spawn(move || unsafe {
            let taskbar_w = wide_null("TaskbarCreated");
            let registered = RegisterWindowMessageW(PCWSTR(taskbar_w.as_ptr()));
            WM_TASKBAR_CREATED.store(registered, Ordering::Relaxed);

            let hmodule = match GetModuleHandleW(None) {
                Ok(h) => h,
                Err(_) => {
                    let _ = hwnd_tx.send(0);
                    return;
                }
            };
            let hicon = load_tray_hicon().unwrap_or_default();
            TRAY_HICON.store(hicon.0 as isize, Ordering::Relaxed);

            let class_w = wide_null("YanxiTrayWindowClass");
            let wnd_class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(tray_wnd_proc),
                hInstance: hmodule.into(),
                lpszClassName: PCWSTR(class_w.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&wnd_class);

            let title_w = wide_null("YanxiTray");
            let hwnd = match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hmodule.into()),
                None,
            ) {
                Ok(h) => h,
                Err(_) => {
                    if !hicon.0.is_null() {
                        let _ = DestroyIcon(hicon);
                    }
                    let _ = hwnd_tx.send(0);
                    return;
                }
            };

            add_tray_icon(hwnd);
            TRAY_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
            let _ = hwnd_tx.send(hwnd.0 as isize);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            TRAY_HWND.store(0, Ordering::Relaxed);
            if !hicon.0.is_null() {
                let _ = DestroyIcon(hicon);
                TRAY_HICON.store(0, Ordering::Relaxed);
            }
        });

    if spawned.is_err() {
        return None;
    }
    match hwnd_rx.recv() {
        Ok(hwnd) if hwnd != 0 => Some(Win32TrayHandle { hwnd }),
        _ => None,
    }
}
