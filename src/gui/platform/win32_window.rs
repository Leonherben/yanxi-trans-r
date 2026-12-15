use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO,
    MonitorFromPoint,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetCursorPos, GetWindowLongW, GetWindowRect, HWND_NOTOPMOST,
    HWND_TOPMOST, IsIconic, IsWindowVisible, PostMessageW, SW_HIDE, SW_RESTORE, SW_SHOW,
    SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetForegroundWindow, SetWindowLongW, SetWindowPos, ShowWindow, WM_NULL,
    WS_BORDER, WS_CAPTION, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_DLGFRAME, WS_EX_APPWINDOW,
    WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_TOOLWINDOW, WS_EX_WINDOWEDGE, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

fn hwnd_from_isize(hwnd: isize) -> HWND {
    HWND(hwnd as *mut core::ffi::c_void)
}

pub(crate) fn enable_dpi_awareness_win32() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub(crate) fn dpi_scale_for_point_win32(px: i32, py: i32) -> f32 {
    let monitor = unsafe { MonitorFromPoint(POINT { x: px, y: py }, MONITOR_DEFAULTTONEAREST) };
    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok()
        && dpi_x > 0
    {
        (dpi_x as f32 / 96.0).max(1.0)
    } else {
        1.0
    }
}

/// Strip DWM caption/frame styles that winit can re-apply on visibility or level updates.
pub(crate) fn ensure_borderless_popup_style_win32(hwnd: isize) {
    let handle = hwnd_from_isize(hwnd);
    unsafe {
        let cur_style = GetWindowLongW(handle, GWL_STYLE) as u32;
        let strip_style = (WS_CAPTION
            | WS_THICKFRAME
            | WS_MINIMIZEBOX
            | WS_MAXIMIZEBOX
            | WS_SYSMENU
            | WS_BORDER
            | WS_DLGFRAME)
            .0;
        let add_style = (WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS).0;
        let target_style = (cur_style & !strip_style) | add_style;

        let cur_ex = GetWindowLongW(handle, GWL_EXSTYLE) as u32;
        let strip_ex =
            (WS_EX_APPWINDOW | WS_EX_WINDOWEDGE | WS_EX_DLGMODALFRAME | WS_EX_CLIENTEDGE).0;
        let target_ex = (cur_ex & !strip_ex) | WS_EX_TOOLWINDOW.0;

        let mut changed = false;
        if cur_style != target_style {
            SetWindowLongW(handle, GWL_STYLE, target_style as i32);
            changed = true;
        }
        if cur_ex != target_ex {
            SetWindowLongW(handle, GWL_EXSTYLE, target_ex as i32);
            changed = true;
        }
        if changed {
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                handle,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const core::ffi::c_void,
                std::mem::size_of_val(&corner) as u32,
            );
            let _ = SetWindowPos(
                handle,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

pub(crate) fn wake_win32_window(hwnd: isize) {
    // Post WM_NULL to wake the Win32 message loop without mutating visibility;
    // the GUI thread owns all ShowWindow transitions.
    unsafe {
        let _ = PostMessageW(Some(hwnd_from_isize(hwnd)), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

pub(crate) fn hide_win32(hwnd: isize) {
    let handle = hwnd_from_isize(hwnd);
    unsafe {
        if IsWindowVisible(handle).as_bool() {
            let _ = ShowWindow(handle, SW_HIDE);
        }
    }
}

pub(crate) fn show_and_raise_win32(hwnd: isize, always_on_top: bool, activate: bool) {
    let handle = hwnd_from_isize(hwnd);
    ensure_borderless_popup_style_win32(hwnd);
    unsafe {
        if IsIconic(handle).as_bool() {
            let _ = ShowWindow(handle, SW_RESTORE);
        }
        if !IsWindowVisible(handle).as_bool() {
            let _ = ShowWindow(handle, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
        }
        if always_on_top {
            let _ = SetWindowPos(
                handle,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        } else {
            // Brief TOPMOST->NOTOPMOST promotes an unactivated popup above the foreground app.
            let _ = SetWindowPos(
                handle,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = SetWindowPos(
                handle,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        if activate {
            let _ = SetForegroundWindow(handle);
        }
    }
}

pub(crate) fn move_resize_win32(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
    ensure_borderless_popup_style_win32(hwnd);
    unsafe {
        let _ = SetWindowPos(
            hwnd_from_isize(hwnd),
            None,
            x,
            y,
            w,
            h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

pub(crate) fn set_always_on_top_win32(hwnd: isize, always_on_top: bool) {
    ensure_borderless_popup_style_win32(hwnd);
    let insert_after = if always_on_top {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    unsafe {
        let _ = SetWindowPos(
            hwnd_from_isize(hwnd),
            Some(insert_after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

pub(crate) fn raise_window_win32(hwnd: isize) {
    show_and_raise_win32(hwnd, false, false);
}

pub(crate) fn get_window_geometry_win32(hwnd: isize) -> Option<((f32, f32), (f32, f32))> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd_from_isize(hwnd), &mut rect).ok()? };
    let w = (rect.right - rect.left).max(1) as f32;
    let h = (rect.bottom - rect.top).max(1) as f32;
    Some(((rect.left as f32, rect.top as f32), (w, h)))
}

pub(crate) fn cursor_pos_win32() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt).ok()? };
    Some((pt.x, pt.y))
}

pub(crate) fn monitor_work_area_for_point_if_available(
    px: i32,
    py: i32,
) -> Option<(f32, f32, f32, f32, f32)> {
    let monitor = unsafe { MonitorFromPoint(POINT { x: px, y: py }, MONITOR_DEFAULTTONULL) };
    if monitor.0.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info).as_bool() } {
        return None;
    }
    let w = (info.rcWork.right - info.rcWork.left).max(400) as f32;
    let h = (info.rcWork.bottom - info.rcWork.top).max(300) as f32;
    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    let scale = if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
        .is_ok()
        && dpi_x > 0
    {
        (dpi_x as f32 / 96.0).max(1.0)
    } else {
        1.0
    };
    Some((info.rcWork.left as f32, info.rcWork.top as f32, w, h, scale))
}

pub(crate) fn monitor_work_area_for_point(px: i32, py: i32) -> (f32, f32, f32, f32) {
    let monitor = unsafe { MonitorFromPoint(POINT { x: px, y: py }, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info).as_bool() } {
        let w = (info.rcWork.right - info.rcWork.left).max(400) as f32;
        let h = (info.rcWork.bottom - info.rcWork.top).max(300) as f32;
        return (info.rcWork.left as f32, info.rcWork.top as f32, w, h);
    }
    (0.0, 0.0, 1920.0, 1080.0)
}
