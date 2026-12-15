pub(crate) mod autostart;
#[cfg(target_os = "linux")]
pub(crate) mod tray_linux;
#[cfg(windows)]
pub(crate) mod tray_win32;
#[cfg(windows)]
pub(crate) mod win32_window;
#[cfg(target_os = "linux")]
pub(crate) mod x11_window;

use std::sync::Arc;

use crate::config::{AppConfig, SelectionMode};
use crate::gui::state::SharedPopupState;

#[derive(Clone)]
pub(crate) struct TrayCallbacks {
    pub on_toggle: Arc<dyn Fn() + Send + Sync>,
    pub on_history: Arc<dyn Fn() + Send + Sync>,
    pub on_settings: Arc<dyn Fn() + Send + Sync>,
    pub on_set_mode: Arc<dyn Fn(SelectionMode) + Send + Sync>,
    pub on_exit: Arc<dyn Fn() + Send + Sync>,
}

#[derive(Clone)]
pub(crate) struct TrayHandle {
    #[cfg(target_os = "linux")]
    inner: Arc<tray_linux::LinuxTrayHandle>,
    #[cfg(windows)]
    _inner: Arc<tray_win32::Win32TrayHandle>,
}

pub(crate) fn start_tray(
    rt_handle: &tokio::runtime::Handle,
    initial_mode: SelectionMode,
    initial_tooltip: &str,
    callbacks: TrayCallbacks,
) -> Option<TrayHandle> {
    #[cfg(target_os = "linux")]
    {
        tray_linux::start_tray_icon(rt_handle, initial_mode, initial_tooltip, callbacks)
            .map(|inner| TrayHandle {
                inner: Arc::new(inner),
            })
    }
    #[cfg(windows)]
    {
        let _ = rt_handle;
        tray_win32::start_tray_icon(initial_mode, initial_tooltip, callbacks).map(|inner| {
            TrayHandle {
                _inner: Arc::new(inner),
            }
        })
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (rt_handle, initial_mode, initial_tooltip, callbacks);
        None
    }
}

pub(crate) fn update_tray_tooltip(handle: Option<&TrayHandle>, tip: &str) {
    #[cfg(target_os = "linux")]
    if let Some(h) = handle {
        tray_linux::update_tooltip(&h.inner, tip);
    }
    #[cfg(windows)]
    {
        let _ = handle;
        tray_win32::update_tooltip(tip);
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    let _ = (handle, tip);
}

pub(crate) fn update_tray_mode(handle: Option<&TrayHandle>, mode: SelectionMode) {
    #[cfg(target_os = "linux")]
    if let Some(h) = handle {
        tray_linux::update_mode(&h.inner, mode);
    }
    #[cfg(windows)]
    {
        let _ = handle;
        tray_win32::update_mode(mode);
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    let _ = (handle, mode);
}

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

pub(crate) fn initial_screen_metrics_for_config(config: &AppConfig) -> ScreenMetrics {
    if config.ui.pinned {
        if let Some((px, py)) = config.ui.pinned_pos {
            let (w, h) = config.ui.pinned_size.unwrap_or((500.0, 320.0));
            let cx = (px + w * 0.5).round() as i32;
            let cy = (py + h * 0.5).round() as i32;
            #[cfg(windows)]
            if let Some((ox, oy, sw, sh, scale)) =
                win32_window::monitor_work_area_for_point_if_available(cx, cy)
            {
                return ScreenMetrics {
                    origin: (ox, oy),
                    size: (sw, sh),
                    window_size: default_window_size_for_dpi(sw, sh, scale),
                    scale,
                };
            }
            #[cfg(target_os = "linux")]
            if let Some(metrics) = x11_window::initial_screen_metrics_x11() {
                let (origin, size) = work_area_for_point(
                    (cx, cy),
                    (metrics.origin, metrics.size),
                );
                return ScreenMetrics {
                    origin,
                    size,
                    window_size: default_window_size_for_dpi(size.0, size.1, metrics.scale),
                    scale: metrics.scale,
                };
            }
        }
    }
    initial_screen_metrics()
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

/// Resolve the active monitor work area `(origin, size)` for a screen-space point,
/// falling back to the cached metrics on platforms without per-point queries.
pub(crate) fn work_area_for_point(
    pos: (i32, i32),
    fallback: ((f32, f32), (f32, f32)),
) -> ((f32, f32), (f32, f32)) {
    #[cfg(windows)]
    {
        let _ = fallback;
        let (ox, oy, sw, sh) = win32_window::monitor_work_area_for_point(pos.0, pos.1);
        ((ox, oy), (sw, sh))
    }
    #[cfg(not(windows))]
    {
        let _ = pos;
        fallback
    }
}

/// Apply native positioning/raise/wake after a selection event opens or moves the popup.
pub(crate) fn apply_selection_popup_window(
    x11_window: Option<u32>,
    win32_hwnd: Option<isize>,
    is_pinned: bool,
    target_pos: (f32, f32),
    window_size: (f32, f32),
) {
    #[cfg(target_os = "linux")]
    if !is_pinned {
        if let Some(win) = x11_window {
            x11_window::move_resize_x11(
                win,
                target_pos.0 as i32,
                target_pos.1 as i32,
                window_size.0 as u32,
                window_size.1 as u32,
            );
            x11_window::raise_window_x11(win);
        }
    }
    #[cfg(windows)]
    if let Some(hwnd) = win32_hwnd {
        let _ = (is_pinned, target_pos, window_size);
        win32_window::wake_win32_window(hwnd);
    }
    let _ = (x11_window, win32_hwnd, is_pinned, target_pos, window_size);
}

/// Pre-captured cursor & monitor work area gathered outside the `SharedPopupState` mutex.
pub(crate) struct HotkeyCursorContext {
    #[cfg(windows)]
    win32_area: Option<(i32, i32, f32, f32, f32, f32)>,
}

pub(crate) fn capture_hotkey_cursor_context() -> HotkeyCursorContext {
    #[cfg(windows)]
    {
        let win32_area = win32_window::cursor_pos_win32().map(|(px, py)| {
            let (ox, oy, s_w, s_h) = win32_window::monitor_work_area_for_point(px, py);
            (px, py, ox, oy, s_w, s_h)
        });
        HotkeyCursorContext { win32_area }
    }
    #[cfg(not(windows))]
    {
        HotkeyCursorContext {}
    }
}

/// Deferred native window operations to execute after releasing `SharedPopupState`.
pub(crate) struct HotkeyFollowPlan {
    pub is_visible: bool,
    pub win32_hwnd: Option<isize>,
    pub x11_move: Option<WindowMoveRequest<u32>>,
    pub x11_raise: Option<u32>,
    pub ctx: Option<eframe::egui::Context>,
}

pub(crate) fn prepare_hotkey_follow(
    lock: &mut SharedPopupState,
    cursor_ctx: HotkeyCursorContext,
) -> HotkeyFollowPlan {
    let (x11_move, x11_raise): (Option<WindowMoveRequest<u32>>, Option<u32>) =
        if lock.is_visible && !lock.is_pinned {
            lock.should_update_pos = true;
            #[cfg(target_os = "linux")]
            {
                let _ = cursor_ctx;
                x11_window::prepare_hotkey_follow_x11(lock)
            }
            #[cfg(windows)]
            {
                if let Some((px, py, ox, oy, s_w, s_h)) = cursor_ctx.win32_area {
                    lock.screen_origin = (ox, oy);
                    lock.screen_size = (s_w, s_h);
                    lock.cursor_pos = (px, py);
                    let (win_w, win_h) = lock.window_size;
                    let target_pos = SharedPopupState::compute_target_pos_in_bounds(
                        px,
                        py,
                        win_w,
                        win_h,
                        (ox, oy, s_w, s_h),
                    );
                    lock.window_pos = Some(target_pos);
                }
                (None, None)
            }
            #[cfg(not(any(target_os = "linux", windows)))]
            {
                let _ = cursor_ctx;
                (None, None)
            }
        } else {
            let _ = cursor_ctx;
            (None, None)
        };

    if lock.is_visible {
        lock.queue_win32_show(true);
    }

    HotkeyFollowPlan {
        is_visible: lock.is_visible,
        win32_hwnd: lock.win32_hwnd,
        x11_move,
        x11_raise,
        ctx: lock.ctx.clone(),
    }
}

pub(crate) fn execute_hotkey_follow(plan: HotkeyFollowPlan) {
    #[cfg(target_os = "linux")]
    {
        if let Some(req) = plan.x11_move {
            x11_window::move_resize_x11(
                req.handle,
                req.pos.0 as i32,
                req.pos.1 as i32,
                req.size.0 as u32,
                req.size.1 as u32,
            );
        }
        if let Some(win) = plan.x11_raise {
            x11_window::raise_window_x11(win);
        }
    }
    #[cfg(windows)]
    if plan.is_visible {
        if let Some(hwnd) = plan.win32_hwnd {
            win32_window::wake_win32_window(hwnd);
        }
    }
    let _ = (plan.is_visible, plan.win32_hwnd, plan.x11_move, plan.x11_raise);
    if let Some(ctx) = plan.ctx {
        ctx.request_repaint();
    }
}
