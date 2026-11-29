#[cfg(windows)]
pub(crate) mod tray_win32;
#[cfg(windows)]
pub(crate) mod win32_window;
#[cfg(target_os = "linux")]
pub(crate) mod x11_window;

use crate::gui::state::SharedPopupState;

#[derive(Debug, Clone, Copy)]
pub(crate) struct WindowMoveRequest<H> {
    pub handle: H,
    pub pos: (f32, f32),
    pub size: (f32, f32),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ScreenMetrics {
    pub origin: (f32, f32),
    pub size: (f32, f32),
    pub window_size: (f32, f32),
    pub scale: f32,
}

impl Default for ScreenMetrics {
    fn default() -> Self {
        Self {
            origin: (0.0, 0.0),
            size: (1920.0, 1080.0),
            window_size: (500.0, 320.0),
            scale: 1.0,
        }
    }
}

pub fn default_window_size(screen_w: f32, screen_h: f32) -> (f32, f32) {
    let w = (screen_w * 0.30).clamp(420.0, 760.0).round();
    let h = (screen_h * 0.35).clamp(300.0, 560.0).round();
    (w, h)
}

pub fn default_window_size_for_dpi(screen_w: f32, screen_h: f32, dpi_scale: f32) -> (f32, f32) {
    let scale = dpi_scale.max(1.0);
    let (lw, lh) = default_window_size(screen_w / scale, screen_h / scale);
    ((lw * scale).round(), (lh * scale).round())
}

pub(crate) fn initial_screen_metrics() -> ScreenMetrics {
    #[cfg(target_os = "linux")]
    {
        x11_window::initial_screen_metrics_x11().unwrap_or_default()
    }
    #[cfg(windows)]
    {
        let (px, py) = win32_window::cursor_pos_win32().unwrap_or((0, 0));
        let scale = win32_window::dpi_scale_for_point_win32(px, py);
        let (ox, oy, sw, sh) = win32_window::monitor_work_area_for_point(px, py);
        ScreenMetrics {
            origin: (ox, oy),
            size: (sw, sh),
            window_size: default_window_size_for_dpi(sw, sh, scale),
            scale,
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        ScreenMetrics::default()
    }
}

pub(crate) fn cursor_pos_screen() -> Option<(i32, i32)> {
    #[cfg(target_os = "linux")]
    {
        x11_window::cursor_pos_x11()
    }
    #[cfg(windows)]
    {
        win32_window::cursor_pos_win32()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

pub(crate) fn set_always_on_top(
    x11_window: Option<u32>,
    win32_hwnd: Option<isize>,
    always_on_top: bool,
) {
    #[cfg(target_os = "linux")]
    if let Some(win) = x11_window {
        x11_window::set_always_on_top_x11(win, always_on_top);
    }
    #[cfg(windows)]
    if let Some(hwnd) = win32_hwnd {
        win32_window::set_always_on_top_win32(hwnd, always_on_top);
    }
    let _ = (x11_window, win32_hwnd, always_on_top);
}

pub(crate) fn raise_window(x11_window: Option<u32>, win32_hwnd: Option<isize>) {
    #[cfg(target_os = "linux")]
    if let Some(win) = x11_window {
        x11_window::raise_window_x11(win);
    }
    #[cfg(windows)]
    if let Some(hwnd) = win32_hwnd {
        win32_window::raise_window_win32(hwnd);
    }
    let _ = (x11_window, win32_hwnd);
}

pub(crate) fn get_window_geometry(
    x11_window: Option<u32>,
    win32_hwnd: Option<isize>,
) -> Option<((f32, f32), (f32, f32))> {
    #[cfg(target_os = "linux")]
    {
        let _ = win32_hwnd;
        x11_window.and_then(x11_window::get_window_geometry_x11)
    }
    #[cfg(windows)]
    {
        let _ = x11_window;
        win32_hwnd.and_then(win32_window::get_window_geometry_win32)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (x11_window, win32_hwnd);
        None
    }
}

pub(crate) fn current_window_position(state: &SharedPopupState) -> (f32, f32) {
    #[cfg(target_os = "linux")]
    if let Some(window) = state.x11_window {
        if let Some((x, y)) = x11_window::get_window_position_x11(window) {
            return (x as f32, y as f32);
        }
    }
    #[cfg(windows)]
    if let Some(hwnd) = state.win32_hwnd {
        if let Some((pos, _)) = win32_window::get_window_geometry_win32(hwnd) {
            return pos;
        }
    }
    state.window_pos.unwrap_or((0.0, 0.0))
}

pub(crate) fn clear_maximized_state(x11_window: Option<u32>) {
    #[cfg(target_os = "linux")]
    if let Some(win) = x11_window {
        x11_window::clear_maximized_state_x11(win);
    }
    let _ = x11_window;
}

/// State geometry is always in physical pixels. Do not send a second logical
/// move after a native X11/Win32 move: mixed units make windows jump at high DPI.
pub(crate) fn apply_window_geometry(
    ctx: &eframe::egui::Context,
    x11_window: Option<u32>,
    win32_hwnd: Option<isize>,
    pos: (f32, f32),
    size: (f32, f32),
) {
    #[cfg(target_os = "linux")]
    if let Some(window) = x11_window {
        x11_window::move_resize_x11(
            window,
            pos.0.round() as i32,
            pos.1.round() as i32,
            size.0.round() as u32,
            size.1.round() as u32,
        );
        return;
    }
    #[cfg(windows)]
    if let Some(hwnd) = win32_hwnd {
        win32_window::move_resize_win32(
            hwnd,
            pos.0.round() as i32,
            pos.1.round() as i32,
            size.0.round() as i32,
            size.1.round() as i32,
        );
        return;
    }
    let _ = (x11_window, win32_hwnd);
    let scale = ctx.pixels_per_point();
    ctx.send_viewport_cmd(eframe::egui::ViewportCommand::OuterPosition(
        eframe::egui::pos2(pos.0 / scale, pos.1 / scale),
    ));
    ctx.send_viewport_cmd(eframe::egui::ViewportCommand::InnerSize(
        eframe::egui::vec2(size.0 / scale, size.1 / scale),
    ));
}
