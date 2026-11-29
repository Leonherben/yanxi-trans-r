mod controller;
pub mod fonts;
mod ipc;
mod platform;
pub mod popup;
pub mod state;
mod views;

use std::sync::{Arc, Mutex};

use crate::cache::SQLiteCache;
use crate::config::AppConfig;
use crate::selection::{SelectionEvent, create_selection_listener, start_global_hotkey_listener};
use crate::single_instance::{InstanceCheck, IpcCommand, SingleInstance};
use controller::{apply_hotkey_selection, handle_worker_events};
pub use ipc::{CliAction, StartupOptions, help_text, parse_cli_args};
use ipc::{apply_cold_start_options, handle_ipc_command, prefetch_for_cold_start};
use platform::{ScreenMetrics, WindowMoveRequest};
pub use platform::{default_window_size, default_window_size_for_dpi};
use popup::PopupApp;
use state::{ActiveView, GuiCommand, SharedPopupState};

pub fn load_app_icon() -> Option<Arc<eframe::egui::IconData>> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon.png")).ok()?;
    Some(Arc::new(icon))
}

pub fn run_gui() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    run_gui_with_options(StartupOptions::default())
}

pub fn run_gui_with_options(
    mut options: StartupOptions,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(windows)]
    platform::win32_window::enable_dpi_awareness_win32();

    // 1. 单实例进程保护与多指令 IPC 转发
    let ipc_to_send = match options.initial_ipc_command {
        Some(cmd) => Some(cmd),
        None if options.start_hidden_override == Some(true) => None,
        None => Some(IpcCommand::Activate),
    };
    let instance_check = match SingleInstance::check_or_send("yanxi", ipc_to_send) {
        Ok(check) => check,
        Err(e) => {
            eprintln!("[Yanxi] ⚠️ 进程锁初始化提示: {e}");
            return Ok(());
        }
    };

    let mut single_instance = match instance_check {
        InstanceCheck::Primary(inst) => inst,
        InstanceCheck::AlreadyRunning => {
            if ipc_to_send.is_none() {
                println!("[Yanxi] ⚡ 已存在正在运行的言蹊翻译实例，保持后台静默运行。");
            } else {
                println!("[Yanxi] ⚡ 已存在正在运行的言蹊翻译实例，已发送 IPC 指令。");
            }
            return Ok(());
        }
    };

    // 冷启动取词必须在创建任何 GUI 窗口之前完成，防止新建浮窗抢焦点导致目标应用释放选区。
    let cold_fetch = prefetch_for_cold_start(&mut options);

    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        eprintln!(
            "[Yanxi] 提示：检测到 Wayland 会话；实时划词监听与窗口定位仍依赖 X11/XWayland，也可绑定 `yanxi --translate-selection` 或 `--toggle` 触发。"
        );
    }

    let config = AppConfig::load();
    let cache = SQLiteCache::new()?;

    let state = Arc::new(Mutex::new(SharedPopupState::new(&config)));

    // 2. 建立双向异步通信管道
    let (tx_sel, rx_sel) = tokio::sync::mpsc::unbounded_channel::<SelectionEvent>();
    let (tx_cmd, rx_cmd) = tokio::sync::mpsc::unbounded_channel::<GuiCommand>();

    {
        let mut lock = state.lock().unwrap();
        lock.tx_command = Some(tx_cmd.clone());
        apply_cold_start_options(&mut lock, &options, cold_fetch);
    }

    // 3. 启动划词监听器 (X11 XFixes)
    let listener = create_selection_listener(config.selection.debounce_ms, 1, 3000);
    listener.start(tx_sel)?;

    // 4. 构建 Tokio 运行时（托盘、IPC 异步抓词与后台翻译共享）
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let rt_handle = rt.handle().clone();

    // 5. 注册多指令单实例 IPC 监听
    let state_ipc = Arc::clone(&state);
    let rt_ipc = rt_handle.clone();
    single_instance.listen_commands(move |cmd| {
        println!("[Yanxi] 🔔 收到外部进程 IPC 指令: {cmd:?}");
        handle_ipc_command(cmd, &state_ipc, &rt_ipc);
    });

    let tray_handle = build_system_tray(&rt_handle, &state, &config);

    // 6. 注册全局快捷键监听 (默认 Alt + Q，支持动态热重载)
    // Offload selection capture & state updates from the native hotkey loop so UIA/clipboard
    // fallback never stalls WM_HOTKEY message delivery.
    let (hk_tx, hk_rx) = std::sync::mpsc::sync_channel::<()>(2);
    let state_hotkey = Arc::clone(&state);
    let _ = std::thread::Builder::new()
        .name("yanxi-hotkey-worker".into())
        .spawn(move || {
            while hk_rx.recv().is_ok() {
                while hk_rx.try_recv().is_ok() {}
                let selection = crate::selection::get_current_selection();
                #[cfg(windows)]
                let win32_cursor_area =
                    platform::win32_window::cursor_pos_win32().map(|(px, py)| {
                        let (ox, oy, s_w, s_h) =
                            platform::win32_window::monitor_work_area_for_point(px, py);
                        (px, py, ox, oy, s_w, s_h)
                    });

                let snapshot = if let Ok(mut lock) = state_hotkey.lock() {
                    apply_hotkey_selection(&mut lock, selection.as_deref());
                    let (x11_move, x11_raise): (Option<WindowMoveRequest<u32>>, Option<u32>) =
                        if lock.is_visible && !lock.is_pinned {
                            lock.should_update_pos = true;
                            #[cfg(target_os = "linux")]
                            {
                                platform::x11_window::prepare_hotkey_follow_x11(&mut lock)
                            }
                            #[cfg(windows)]
                            {
                                if let Some((px, py, ox, oy, s_w, s_h)) = win32_cursor_area {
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
                                (None, None)
                            }
                        } else {
                            (None, None)
                        };
                    if lock.is_visible {
                        lock.pending_win32_show = Some(true);
                    }
                    Some((
                        lock.is_visible,
                        lock.win32_hwnd,
                        x11_move,
                        x11_raise,
                        lock.ctx.clone(),
                    ))
                } else {
                    None
                };

                if let Some((is_visible, win32_hwnd, x11_move, x11_raise, ctx)) = snapshot {
                    #[cfg(target_os = "linux")]
                    {
                        if let Some(req) = x11_move {
                            platform::x11_window::move_resize_x11(
                                req.handle,
                                req.pos.0 as i32,
                                req.pos.1 as i32,
                                req.size.0 as u32,
                                req.size.1 as u32,
                            );
                        }
                        if let Some(win) = x11_raise {
                            platform::x11_window::raise_window_x11(win);
                        }
                    }
                    #[cfg(windows)]
                    if is_visible {
                        if let Some(hwnd) = win32_hwnd {
                            platform::win32_window::wake_win32_window(hwnd);
                        }
                    }
                    let _ = (is_visible, win32_hwnd, x11_move, x11_raise);
                    if let Some(ctx) = ctx {
                        ctx.request_repaint();
                    }
                }
            }
        });

    let (tx_hotkey, rx_hotkey) = std::sync::mpsc::channel::<String>();
    {
        let mut lock = state.lock().unwrap();
        lock.tx_hotkey = Some(tx_hotkey);
    }
    let state_hotkey_status = Arc::clone(&state);
    let tray_hotkey_status = tray_handle.clone();
    let initial_hotkey = config.selection.hotkey.clone();
    start_global_hotkey_listener(
        initial_hotkey,
        rx_hotkey,
        move || {
            let _ = hk_tx.try_send(());
        },
        move |ok, message| {
            println!("[Yanxi Hotkey] {message}");
            let tip = if ok {
                "言蹊翻译（已启用全局热键）"
            } else {
                "言蹊翻译（热键不可用，右键打开设置）"
            };
            platform::update_tray_tooltip(tray_hotkey_status.as_ref(), tip);
            if let Ok(mut lock) = state_hotkey_status.lock() {
                lock.hotkey_feedback = Some((ok, message));
                lock.request_repaint();
            }
        },
    );

    // 7. 启动后台 Tokio 异步工作运行时
    let state_clone = Arc::clone(&state);
    let config_clone = config.clone();
    let cache_clone = cache.clone();
    let tray_worker = tray_handle.clone();

    std::thread::Builder::new()
        .name("yanxi-async-worker".into())
        .spawn(move || {
            rt.block_on(async {
                handle_worker_events(
                    rx_sel,
                    rx_cmd,
                    state_clone,
                    config_clone,
                    cache_clone,
                    tray_worker,
                )
                .await;
            });
        })?;

    // 7. 在主线程启动 eframe 原生无边框透明视口 (使用 OpenGL Glow 后端，配合 Utility/无任务栏窗口类型)
    let ScreenMetrics {
        origin: init_origin,
        size: init_screen,
        window_size: (init_w, init_h),
        scale: init_scale,
    } = platform::initial_screen_metrics();

    let (start_pos, start_size) = if let Ok(mut lock) = state.lock() {
        lock.screen_origin = init_origin;
        lock.screen_size = init_screen;
        if config.ui.pinned {
            let raw_size = config
                .ui
                .pinned_size
                .map(|(w, h)| (w.max(380.0 * init_scale), h.max(220.0 * init_scale)))
                .unwrap_or((init_w, init_h));
            let raw_pos = config.ui.pinned_pos.unwrap_or((
                init_origin.0 + ((init_screen.0 - raw_size.0) / 2.0).max(10.0),
                init_origin.1 + ((init_screen.1 - raw_size.1) / 2.0).max(10.0),
            ));
            let (clamped_pos, clamped_size) = SharedPopupState::clamp_window_to_bounds(
                raw_pos,
                raw_size,
                (init_origin.0, init_origin.1, init_screen.0, init_screen.1),
            );
            lock.window_pos = Some(clamped_pos);
            lock.window_size = clamped_size;
            (Some(clamped_pos), clamped_size)
        } else {
            lock.window_size = (init_w, init_h);
            (None, (init_w, init_h))
        }
    } else {
        (None, (init_w, init_h))
    };

    let initial_level = if config.ui.pinned {
        eframe::egui::WindowLevel::AlwaysOnTop
    } else {
        eframe::egui::WindowLevel::Normal
    };

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([start_size.0 / init_scale, start_size.1 / init_scale])
        .with_min_inner_size([380.0, 220.0])
        .with_decorations(false)
        .with_transparent(true)
        .with_window_level(initial_level)
        .with_active(false)
        .with_taskbar(false)
        .with_minimize_button(false)
        .with_maximize_button(false)
        .with_resizable(cfg!(not(windows)))
        .with_app_id("yanxi")
        .with_window_type(eframe::egui::X11WindowType::Utility);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        persist_window: false,
        viewport,
        ..Default::default()
    };

    let initial_pinned = config.ui.pinned;
    let state_app = Arc::clone(&state);
    eframe::run_native(
        "yanxi-popup",
        native_options,
        Box::new(move |cc| {
            let mut init_theme_mode = None;
            let mut init_dark = None;
            let _ = views::theme::sync_theme_and_palette(
                &cc.egui_ctx,
                config.ui.theme,
                config.ui.effective_font_size(),
                &mut init_theme_mode,
                &mut init_dark,
            );
            fonts::configure_cjk_fonts(&cc.egui_ctx);
            // Use our own native handle: matching windows by title can bind to a
            // different yanxi window when several instances are visible.
            #[cfg(target_os = "linux")]
            if let Some(win) = platform::x11_window::find_own_popup_window(std::process::id()) {
                platform::x11_window::apply_popup_window_role(win, initial_pinned);
                if let Some(pos) = start_pos {
                    platform::x11_window::move_resize_x11(
                        win,
                        pos.0.round() as i32,
                        pos.1.round() as i32,
                        start_size.0.round() as u32,
                        start_size.1.round() as u32,
                    );
                } else {
                    platform::x11_window::center_popup_window(win);
                }
                if let Ok(mut lock) = state_app.lock() {
                    lock.x11_window = Some(win);
                }
            }
            #[cfg(windows)]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(handle) = cc.window_handle() {
                    if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                        let hwnd = win32.hwnd.get();
                        platform::win32_window::ensure_borderless_popup_style_win32(hwnd);
                        let pos = start_pos.unwrap_or((
                            init_origin.0 + ((init_screen.0 - start_size.0) / 2.0).max(10.0),
                            init_origin.1 + ((init_screen.1 - start_size.1) / 2.0).max(10.0),
                        ));
                        platform::win32_window::set_always_on_top_win32(hwnd, initial_pinned);
                        platform::win32_window::move_resize_win32(
                            hwnd,
                            pos.0.round() as i32,
                            pos.1.round() as i32,
                            start_size.0.round() as i32,
                            start_size.1.round() as i32,
                        );
                        if !config.ui.start_hidden {
                            platform::win32_window::show_and_raise_win32(
                                hwnd,
                                initial_pinned,
                                false,
                            );
                        }
                        if let Ok(mut lock) = state_app.lock() {
                            lock.win32_hwnd = Some(hwnd);
                            lock.window_pos = Some(pos);
                        }
                    }
                }
            }
            let _ = (start_pos, start_size, initial_pinned);
            if let Ok(mut lock) = state_app.lock() {
                lock.ctx = Some(cc.egui_ctx.clone());
            }
            Ok(Box::new(PopupApp::new(state_app, config)))
        }),
    )
    .map_err(|e| e.to_string())?;

    drop(tray_handle);
    Ok(())
}

fn build_system_tray(
    rt_handle: &tokio::runtime::Handle,
    state: &Arc<Mutex<SharedPopupState>>,
    config: &AppConfig,
) -> Option<platform::TrayHandle> {
    let state_toggle = Arc::clone(state);
    let state_history = Arc::clone(state);
    let state_settings = Arc::clone(state);
    let state_mode = Arc::clone(state);
    let state_exit = Arc::clone(state);

    let initial_tip = format!("言蹊翻译 ({})", config.selection.hotkey);
    let callbacks = platform::TrayCallbacks {
        on_toggle: Arc::new(move || {
            show_or_toggle_from_tray(&state_toggle, true, |_| {});
        }),
        on_history: Arc::new(move || {
            show_or_toggle_from_tray(&state_history, false, |lock| {
                lock.active_view = ActiveView::History;
                lock.confirm_clear_history = false;
                lock.request_history_load();
            });
        }),
        on_settings: Arc::new(move || {
            show_or_toggle_from_tray(&state_settings, false, |lock| {
                lock.active_view = ActiveView::Settings;
                lock.confirm_clear_history = false;
                if let Some(ref tx) = lock.tx_command {
                    let _ = tx.send(GuiCommand::OpenSettings);
                }
            });
        }),
        on_set_mode: Arc::new(move |mode| {
            if let Ok(lock) = state_mode.lock() {
                if let Some(ref tx) = lock.tx_command {
                    let _ = tx.send(GuiCommand::SetSelectionMode(mode));
                }
            }
        }),
        on_exit: Arc::new(move || {
            let snapshot = if let Ok(mut lock) = state_exit.lock() {
                lock.pending_win32_quit = true;
                Some((lock.win32_hwnd, lock.ctx.clone()))
            } else {
                None
            };
            if let Some((win32_hwnd, ctx)) = snapshot {
                #[cfg(windows)]
                if let Some(hwnd) = win32_hwnd {
                    platform::win32_window::wake_win32_window(hwnd);
                }
                let _ = win32_hwnd;
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
            }
        }),
    };

    platform::start_tray(
        rt_handle,
        config.selection.get_mode(),
        &initial_tip,
        callbacks,
    )
}

pub(super) fn show_or_toggle_from_tray(
    state: &Arc<Mutex<SharedPopupState>>,
    toggle_if_visible: bool,
    on_show: impl FnOnce(&mut SharedPopupState),
) {
    #[cfg(windows)]
    let win32_cursor_area = platform::win32_window::cursor_pos_win32().map(|(px, py)| {
        let (ox, oy, s_w, s_h) = platform::win32_window::monitor_work_area_for_point(px, py);
        (px, py, ox, oy, s_w, s_h)
    });
    #[cfg(not(windows))]
    let cursor_area = platform::cursor_pos_screen();

    let snapshot = if let Ok(mut lock) = state.lock() {
        if toggle_if_visible && lock.is_visible {
            lock.hide_explicit();
        } else {
            let was_visible = lock.is_visible;
            lock.mark_shown(std::time::Instant::now());
            if !was_visible && !lock.is_pinned {
                #[cfg(windows)]
                if let Some((px, py, ox, oy, s_w, s_h)) = win32_cursor_area {
                    lock.screen_origin = (ox, oy);
                    lock.screen_size = (s_w, s_h);
                    lock.cursor_pos = (px, py);
                    let (win_w, win_h) = lock.window_size;
                    lock.window_pos = Some(SharedPopupState::compute_target_pos_in_bounds(
                        px,
                        py,
                        win_w,
                        win_h,
                        (ox, oy, s_w, s_h),
                    ));
                    lock.should_update_pos = true;
                }
                #[cfg(not(windows))]
                if let Some((px, py)) = cursor_area {
                    lock.cursor_pos = (px, py);
                    let (ox, oy) = lock.screen_origin;
                    let (s_w, s_h) = lock.screen_size;
                    let (win_w, win_h) = lock.window_size;
                    lock.window_pos = Some(SharedPopupState::compute_target_pos_in_bounds(
                        px,
                        py,
                        win_w,
                        win_h,
                        (ox, oy, s_w, s_h),
                    ));
                    lock.should_update_pos = true;
                }
            }
            on_show(&mut lock);
            lock.pending_win32_show = Some(true);
        }
        Some((
            lock.is_visible,
            lock.is_pinned,
            lock.x11_window,
            lock.win32_hwnd,
            lock.ctx.clone(),
        ))
    } else {
        None
    };

    if let Some((is_visible, is_pinned, x11_win, win32_hwnd, ctx)) = snapshot {
        if is_visible {
            #[cfg(target_os = "linux")]
            if !is_pinned {
                if let Some(win) = x11_win {
                    platform::x11_window::raise_window_x11(win);
                }
            }
            #[cfg(windows)]
            if let Some(hwnd) = win32_hwnd {
                platform::win32_window::wake_win32_window(hwnd);
            }
        }
        let _ = (is_pinned, x11_win, win32_hwnd);
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_window_size_clamps() {
        assert_eq!(default_window_size(1366.0, 768.0), (420.0, 300.0));
        assert_eq!(default_window_size(1920.0, 1080.0), (576.0, 378.0));
        assert_eq!(default_window_size(2560.0, 1440.0), (760.0, 504.0));
        assert_eq!(default_window_size(3440.0, 1440.0), (760.0, 504.0));
        assert_eq!(default_window_size(800.0, 600.0), (420.0, 300.0));
        assert_eq!(
            default_window_size_for_dpi(2560.0, 1600.0, 2.0),
            (840.0, 600.0)
        );
        assert_eq!(
            default_window_size_for_dpi(1920.0, 1080.0, 1.5),
            (630.0, 450.0)
        );
    }

    #[test]
    fn load_app_icon_decodes_embedded_logo() {
        let icon = load_app_icon().expect("embedded icon.png should decode");
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    }
}
