use eframe::egui;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::platform::{self, WindowMoveRequest};
use super::state::{ActiveView, GuiCommand, SharedPopupState, TranslationStatus};
use super::views::{
    self, history::render_history_view, render_header_bar, settings::render_settings_view,
    theme::sync_theme_and_palette, translator::render_translator_view,
};
use crate::config::{AppConfig, ThemeMode};
use crate::models::PromptPreset;

pub struct PopupApp {
    state: Arc<Mutex<SharedPopupState>>,
    config: AppConfig,
    show_key_plain: bool,
    last_visible: Option<bool>,
    last_pinned: Option<bool>,
    last_theme_mode: Option<ThemeMode>,
    last_resolved_dark: Option<bool>,
    was_focused: bool,
    is_resizing_splitter: bool,
    initial_sized: bool,
    last_geometry_check: Option<std::time::Instant>,
    geometry_checks: u8,
    placing: bool,
    active_resize: Option<egui::viewport::ResizeDirection>,
    drag_anchor: Option<((i32, i32), (f32, f32))>,
    need_win32_style_verify: bool,
    geometry_repair_gen: Arc<AtomicU64>,
}

impl PopupApp {
    pub fn new(state: Arc<Mutex<SharedPopupState>>, config: AppConfig) -> Self {
        let initial_visible = state
            .lock()
            .map(|l| l.is_visible)
            .unwrap_or(!config.ui.start_hidden);
        Self {
            state,
            config,
            show_key_plain: false,
            last_visible: if initial_visible { None } else { Some(false) },
            last_pinned: None,
            last_theme_mode: None,
            last_resolved_dark: None,
            was_focused: false,
            is_resizing_splitter: false,
            initial_sized: false,
            last_geometry_check: None,
            geometry_checks: 0,
            placing: false,
            active_resize: None,
            drag_anchor: None,
            need_win32_style_verify: false,
            geometry_repair_gen: Arc::new(AtomicU64::new(0)),
        }
    }

    #[cfg(test)]
    pub(crate) fn render_for_test(&mut self, ui: &mut egui::Ui) {
        self.render(ui);
    }

    #[cfg(test)]
    pub(crate) fn mark_headless_ready_for_test(&mut self) {
        self.last_visible = Some(true);
        self.initial_sized = true;
    }

    #[cfg(test)]
    pub(crate) fn state_arc_for_test(&self) -> &Arc<Mutex<SharedPopupState>> {
        &self.state
    }

    #[cfg(test)]
    pub(crate) fn config_for_test(&self) -> &AppConfig {
        &self.config
    }
}

impl eframe::App for PopupApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0] // 保证完全无边框透明
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let ops = {
            let state = Arc::clone(&self.state);
            let mut lock = match state.lock() {
                Ok(guard) => guard,
                Err(_) => return,
            };
            self.prepare_visibility_and_ops(ctx, &mut lock)
        };
        execute_post_render_ops(ctx, ops);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render(ui);
    }
}

#[derive(Default)]
struct ShortcutActions {
    toggle_pin: bool,
    trigger_retranslate: bool,
}

#[derive(Default)]
struct PostRenderOps {
    close_viewport: bool,
    win32_topmost: Option<(isize, bool)>,
    win32_move: Option<WindowMoveRequest<isize>>,
    win32_show: Option<(isize, bool, bool)>,
    win32_hide: Option<isize>,
    win32_ensure_borderless: Option<isize>,
}

fn execute_post_render_ops(ctx: &egui::Context, ops: PostRenderOps) {
    if ops.close_viewport {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        return;
    }
    #[cfg(windows)]
    {
        if let Some(hwnd) = ops.win32_ensure_borderless {
            platform::win32_window::ensure_borderless_popup_style_win32(hwnd);
        }
        if let Some((hwnd, always_on_top)) = ops.win32_topmost {
            platform::win32_window::set_always_on_top_win32(hwnd, always_on_top);
        }
        if let Some(req) = ops.win32_move {
            platform::win32_window::move_resize_win32(
                req.handle,
                req.pos.0.round() as i32,
                req.pos.1.round() as i32,
                req.size.0.round() as i32,
                req.size.1.round() as i32,
            );
        }
        if let Some((hwnd, always_on_top, activate)) = ops.win32_show {
            platform::win32_window::show_and_raise_win32(hwnd, always_on_top, activate);
        }
        if let Some(hwnd) = ops.win32_hide {
            platform::win32_window::hide_win32(hwnd);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (ctx, ops);
    }
}

fn queue_or_apply_geometry(
    ctx: &egui::Context,
    ops: &mut PostRenderOps,
    state: &SharedPopupState,
    pos: (f32, f32),
    size: (f32, f32),
) {
    if let Some(hwnd) = state.win32_hwnd {
        ops.win32_move = Some(WindowMoveRequest {
            handle: hwnd,
            pos,
            size,
        });
    } else {
        platform::apply_window_geometry(ctx, state.x11_window, None, pos, size);
    }
}

impl PopupApp {
    fn render(&mut self, ui: &mut egui::Ui) {
        let ops = {
            let state = Arc::clone(&self.state);
            let mut lock = match state.lock() {
                Ok(guard) => guard,
                Err(_) => return,
            };
            let shortcut_actions = self.process_keyboard_shortcuts(ui, &mut lock);
            let mut ops = self.render_with_state(ui, &mut lock);
            if shortcut_actions.toggle_pin {
                self.apply_pin_toggle(ui.ctx(), &mut lock, &mut ops);
            }
            if shortcut_actions.trigger_retranslate {
                let text_to_trans = lock.edit_text.clone();
                if !text_to_trans.trim().is_empty() {
                    lock.trigger_translate(&text_to_trans);
                }
            }
            ops
        };
        execute_post_render_ops(ui.ctx(), ops);
    }

    fn apply_pin_toggle(
        &mut self,
        ctx: &egui::Context,
        lock: &mut SharedPopupState,
        ops: &mut PostRenderOps,
    ) {
        if let Some((pos, size)) =
            platform::get_window_geometry(lock.x11_window, lock.win32_hwnd)
        {
            lock.window_pos = Some(pos);
            lock.window_size = size;
        }
        lock.toggle_pin();
        sync_window_level(&mut self.last_pinned, ctx, lock, ops);
        self.config.ui.pinned = lock.is_pinned;
        self.config.ui.pinned_pos = lock.window_pos;
        self.config.ui.pinned_size = Some(lock.window_size);
        views::persist_ui_config(lock, &mut self.config);
    }

    fn process_keyboard_shortcuts(
        &mut self,
        ui: &egui::Ui,
        lock: &mut SharedPopupState,
    ) -> ShortcutActions {
        let mut actions = ShortcutActions::default();
        if !lock.is_visible {
            return actions;
        }

        let (
            escape,
            cmd_pin,
            cmd_history,
            cmd_settings,
            cmd_swap,
            cmd_focus_source,
            cmd_copy_translation,
            alt_preset,
        ) = ui.input_mut(|i| {
            let escape = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
            let cmd_pin = i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::P,
            ));
            let cmd_history = i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::H,
            ));
            let cmd_settings = i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::Comma,
            ));
            let cmd_swap = i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::S,
            ));
            let cmd_focus_source = i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::L,
            ));
            let cmd_copy_translation = i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                egui::Key::C,
            ));
            let preset = if i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::ALT,
                egui::Key::Num1,
            )) {
                Some(PromptPreset::Translate)
            } else if i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::ALT,
                egui::Key::Num2,
            )) {
                Some(PromptPreset::Development)
            } else if i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::ALT,
                egui::Key::Num3,
            )) {
                Some(PromptPreset::Academic)
            } else if i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::ALT,
                egui::Key::Num4,
            )) {
                Some(PromptPreset::Polish)
            } else if i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::ALT,
                egui::Key::Num5,
            )) {
                Some(PromptPreset::Explain)
            } else {
                None
            };
            (
                escape,
                cmd_pin,
                cmd_history,
                cmd_settings,
                cmd_swap,
                cmd_focus_source,
                cmd_copy_translation,
                preset,
            )
        });

        if escape {
            if lock.active_view != ActiveView::Translator {
                lock.active_view = ActiveView::Translator;
                lock.history.confirm_clear = false;
                lock.history.export_feedback = None;
            } else {
                lock.hide_explicit();
            }
            return actions;
        }

        if cmd_pin {
            actions.toggle_pin = true;
        }

        if cmd_history {
            lock.active_view = if lock.active_view == ActiveView::History {
                ActiveView::Translator
            } else {
                ActiveView::History
            };
            lock.history.confirm_clear = false;
            if lock.active_view == ActiveView::History {
                lock.request_history_load();
            }
        }

        if cmd_settings {
            lock.active_view = if lock.active_view == ActiveView::Settings {
                ActiveView::Translator
            } else {
                ActiveView::Settings
            };
            lock.history.confirm_clear = false;
            if lock.active_view == ActiveView::Settings {
                let active_p = lock.active_provider.clone();
                lock.load_provider_settings(&self.config, &active_p);
                if let Some(ref tx) = lock.tx_command {
                    let _ = tx.send(GuiCommand::RefreshAutostart);
                }
            }
        }

        if lock.active_view == ActiveView::Translator {
            if cmd_swap {
                lock.swap_languages();
                self.config.source_lang = lock.source_lang.clone();
                self.config.target_lang = lock.target_lang.clone();
                views::persist_ui_config(lock, &mut self.config);
                actions.trigger_retranslate = true;
            }
            if cmd_focus_source {
                lock.only_translation = false;
                lock.focus_source_requested = true;
            }
            if cmd_copy_translation {
                let text = match &lock.status {
                    TranslationStatus::Success(res) => Some(res.translated_text.clone()),
                    TranslationStatus::Streaming { partial_text, .. } => Some(partial_text.clone()),
                    _ => None,
                };
                if let Some(text) = text.filter(|t| !t.is_empty()) {
                    if let Ok(mut clipboard) = arboard::Clipboard::new() {
                        if clipboard.set_text(text).is_ok() {
                            lock.copy_feedback_time = Some(std::time::Instant::now());
                        }
                    }
                }
            }
            if let Some(preset) = alt_preset {
                if lock.active_preset != preset {
                    lock.active_preset = preset;
                    actions.trigger_retranslate = true;
                }
            }
        }

        actions
    }

    fn prepare_visibility_and_ops(
        &mut self,
        ctx: &egui::Context,
        lock: &mut SharedPopupState,
    ) -> PostRenderOps {
        let mut ops = PostRenderOps::default();

        if lock.pending_win32_quit {
            lock.pending_win32_quit = false;
            ops.close_viewport = true;
            return ops;
        }

        sync_window_level(&mut self.last_pinned, ctx, lock, &mut ops);

        let pending_show = lock
            .pending_win32_show
            .take()
            .and_then(|(gen_id, activate)| {
                (gen_id == lock.visibility_gen && lock.is_visible).then_some(activate)
            });

        // Window state is stored in physical pixels; one helper owns all conversions.
        if self.last_visible != Some(lock.is_visible) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(lock.is_visible));
            self.last_visible = Some(lock.is_visible);
            if lock.is_visible {
                lock.last_shown_at = Some(std::time::Instant::now());
                self.need_win32_style_verify = lock.win32_hwnd.is_some();
                if let Some(hwnd) = lock.win32_hwnd {
                    ops.win32_ensure_borderless = Some(hwnd);
                    if let Some(pos) = lock.window_pos {
                        queue_or_apply_geometry(ctx, &mut ops, lock, pos, lock.window_size);
                    }
                    if !lock.is_pinned || pending_show.is_some() {
                        ops.win32_show = Some((hwnd, lock.is_pinned, pending_show.unwrap_or(false)));
                    }
                } else if !lock.is_pinned {
                    platform::raise_window(lock.x11_window, None);
                }
                ctx.request_repaint();
                // Re-arm geometry repair: a remap can resize/move the window again.
                self.geometry_checks = 0;
                self.placing = false;
                let has_native_handle = lock.x11_window.is_some() || lock.win32_hwnd.is_some();
                let generation = self.geometry_repair_gen.fetch_add(1, Ordering::SeqCst) + 1;
                if has_native_handle {
                    let state = Arc::clone(&self.state);
                    let repair_gen = Arc::clone(&self.geometry_repair_gen);
                    let ctx = ctx.clone();
                    // Coalesced, early-exiting geometry settle: cancels immediately on
                    // hide or a newer show, and exits once actual geometry matches twice.
                    std::thread::spawn(move || {
                        let mut settled_streak = 0u8;
                        for _ in 0..8 {
                            std::thread::sleep(Duration::from_millis(55));
                            if repair_gen.load(Ordering::SeqCst) != generation {
                                return;
                            }
                            let target = state.lock().ok().and_then(|lock| {
                                lock.is_visible.then(|| {
                                    lock.window_pos.map(|pos| {
                                        (lock.x11_window, lock.win32_hwnd, pos, lock.window_size)
                                    })
                                })?
                            });
                            let Some((x11_win, win32_hwnd, pos, size)) = target else {
                                let still_visible =
                                    state.lock().map(|l| l.is_visible).unwrap_or(false);
                                if !still_visible {
                                    return;
                                }
                                continue;
                            };
                            if let Some((actual_pos, actual_size)) =
                                platform::get_window_geometry(x11_win, win32_hwnd)
                            {
                                let pos_ok = (actual_pos.0 - pos.0).abs() <= 2.0
                                    && (actual_pos.1 - pos.1).abs() <= 2.0;
                                let size_ok = (actual_size.0 - size.0).abs() <= 2.0
                                    && (actual_size.1 - size.1).abs() <= 2.0;
                                if pos_ok && size_ok {
                                    settled_streak += 1;
                                    if settled_streak >= 2 {
                                        return;
                                    }
                                    continue;
                                }
                            }
                            settled_streak = 0;
                            platform::apply_window_geometry(&ctx, x11_win, win32_hwnd, pos, size);
                        }
                    });
                }
            } else {
                self.geometry_repair_gen.fetch_add(1, Ordering::SeqCst);
                self.was_focused = false;
                self.drag_anchor = None;
                lock.is_popup_open_in_ui = false;
                self.need_win32_style_verify = false;
                ops.win32_hide = lock.win32_hwnd;
            }
        } else if !lock.is_visible {
            ops.win32_hide = lock.win32_hwnd;
        } else if let Some(activate) = pending_show {
            if lock.is_visible {
                self.need_win32_style_verify = lock.win32_hwnd.is_some();
                if let Some(hwnd) = lock.win32_hwnd {
                    ops.win32_ensure_borderless = Some(hwnd);
                    if let Some(pos) = lock.window_pos {
                        queue_or_apply_geometry(ctx, &mut ops, lock, pos, lock.window_size);
                    }
                    ops.win32_show = Some((hwnd, lock.is_pinned, activate));
                }
                ctx.request_repaint();
            }
        } else if self.need_win32_style_verify && lock.is_visible {
            self.need_win32_style_verify = false;
            ops.win32_ensure_borderless = lock.win32_hwnd;
        }

        ops
    }

    fn render_with_state(
        &mut self,
        ui: &mut egui::Ui,
        lock: &mut SharedPopupState,
    ) -> PostRenderOps {
        let mut ops = self.prepare_visibility_and_ops(ui.ctx(), lock);
        if ops.close_viewport || !lock.is_visible {
            return ops;
        }

        let focused = ui.input(|i| i.focused);
        lock.is_popup_open_in_ui = ui.ctx().any_popup_open()
            || self.active_resize.is_some()
            || self.is_resizing_splitter
            || self.drag_anchor.is_some();
        if self.was_focused
            && !focused
            && !lock.is_pinned
            && lock.active_view == ActiveView::Translator
            && !lock.is_popup_open_in_ui
            && lock
                .last_shown_at
                .is_some_and(|t| t.elapsed() >= Duration::from_millis(200))
        {
            lock.dismiss_from_outside(std::time::Instant::now());
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.last_visible = Some(false);
            self.was_focused = false;
            return ops;
        }
        self.was_focused = focused;

        if !self.initial_sized {
            let pos = lock.window_pos.unwrap_or_else(|| {
                let (ox, oy) = lock.screen_origin;
                let (sw, sh) = lock.screen_size;
                let (w, h) = lock.window_size;
                (
                    ox + ((sw - w) / 2.0).max(10.0),
                    oy + ((sh - h) / 2.0).max(10.0),
                )
            });
            queue_or_apply_geometry(ui.ctx(), &mut ops, lock, pos, lock.window_size);
            lock.window_pos = Some(pos);
            self.initial_sized = true;
        }

        if lock.should_update_pos {
            if !lock.is_pinned {
                if let Some(pos) = lock.window_pos {
                    queue_or_apply_geometry(ui.ctx(), &mut ops, lock, pos, lock.window_size);
                }
            }
            lock.should_update_pos = false;
        }

        self.verify_post_map_geometry(ui.ctx(), lock, &mut ops);
        self.handle_edge_resize(ui, lock, &mut ops);

        let mut trigger_retranslate = false;
        let (theme_mode, font_size) = if lock.active_view == ActiveView::Settings {
            (lock.settings.theme, lock.settings.font_size)
        } else {
            (self.config.ui.theme, self.config.ui.effective_font_size())
        };
        let palette = sync_theme_and_palette(
            ui.ctx(),
            theme_mode,
            font_size,
            &mut self.last_theme_mode,
            &mut self.last_resolved_dark,
        );

        // ==================== 主悬浮窗外部容器 ====================
        egui::Frame::new()
            .fill(palette.surface)
            .stroke(egui::Stroke::new(1.0, palette.line))
            .corner_radius(14.0)
            .shadow(egui::epaint::Shadow {
                offset: [0, 10],
                blur: 26,
                spread: 0,
                color: palette.shadow,
            })
            .inner_margin(egui::Margin::ZERO)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(ui.available_height());

                let header = render_header_bar(
                    ui,
                    lock,
                    &mut self.config,
                    self.drag_anchor.is_some(),
                    &palette,
                );
                if header.trigger_retranslate {
                    trigger_retranslate = true;
                }
                if header.toggle_pin {
                    self.apply_pin_toggle(ui.ctx(), lock, &mut ops);
                }
                self.handle_header_drag(ui, lock, &mut ops, &header);

                match lock.active_view {
                    ActiveView::Settings => {
                        render_settings_view(
                            ui,
                            lock,
                            &mut self.config,
                            &mut self.show_key_plain,
                            &palette,
                        );
                        return;
                    }
                    ActiveView::History => {
                        render_history_view(ui, lock, &palette);
                        return;
                    }
                    ActiveView::Translator => {}
                }

                if render_translator_view(
                    ui,
                    lock,
                    &mut self.config,
                    &mut self.is_resizing_splitter,
                    &palette,
                ) {
                    trigger_retranslate = true;
                }
            });

        // 执行重译请求
        if trigger_retranslate {
            let text_to_trans = lock.edit_text.clone();
            lock.trigger_translate(&text_to_trans);
        }

        ops
    }

    fn verify_post_map_geometry(
        &mut self,
        ctx: &egui::Context,
        lock: &mut SharedPopupState,
        ops: &mut PostRenderOps,
    ) {
        // Some window managers ignore the first size request and map this utility
        // window at workarea size. Re-assert the stored size a few times after
        // showing, never during a user drag.
        let correcting = self.active_resize.is_none()
            && !self.is_resizing_splitter
            && self.drag_anchor.is_none();
        let due = self
            .last_geometry_check
            .map(|last| last.elapsed() >= Duration::from_millis(120))
            .unwrap_or(true);
        if !correcting || !due || self.geometry_checks >= 20 {
            return;
        }
        self.last_geometry_check = Some(std::time::Instant::now());
        self.geometry_checks += 1;

        let Some((actual_pos, actual_size)) =
            platform::get_window_geometry(lock.x11_window, lock.win32_hwnd)
        else {
            return;
        };
        let off = (actual_size.0 - lock.window_size.0).abs() > 4.0
            || (actual_size.1 - lock.window_size.1).abs() > 4.0;
        let moved = lock
            .window_pos
            .map(|pos| (pos.0 - actual_pos.0).abs() > 2.0 || (pos.1 - actual_pos.1).abs() > 2.0)
            .unwrap_or(false);
        if off || (lock.is_pinned && moved && self.geometry_checks <= 2) {
            let pos = if lock.is_pinned {
                lock.window_pos.unwrap_or(actual_pos)
            } else {
                actual_pos
            };
            self.placing = true;
            if lock.x11_window.is_some() {
                println!(
                    "[Yanxi] 修正窗口几何: {:?}@{:?} -> {:?}@{:?}",
                    actual_size, actual_pos, lock.window_size, pos
                );
                platform::clear_maximized_state(lock.x11_window);
            }
            queue_or_apply_geometry(ctx, ops, lock, pos, lock.window_size);
            lock.window_pos = Some(pos);
        } else {
            if lock.window_pos.is_none() {
                lock.window_pos = Some(actual_pos);
            }
            self.placing = false;
        }
    }

    fn handle_edge_resize(
        &mut self,
        ui: &mut egui::Ui,
        lock: &mut SharedPopupState,
        ops: &mut PostRenderOps,
    ) {
        if ui.ctx().any_popup_open() {
            return;
        }
        let outer_rect = ui.max_rect();
        if let Some(dir) = self.active_resize {
            if ui.input(|i| i.pointer.primary_down()) {
                ui.ctx().set_cursor_icon(resize_cursor_icon(dir));
                let delta = ui.input(|i| i.pointer.delta());
                if delta.length_sq() > 0.0 {
                    let ppp = ui.ctx().pixels_per_point();
                    let (mut cur_x, mut cur_y) = lock
                        .window_pos
                        .unwrap_or_else(|| platform::current_window_position(lock));
                    let (mut cur_w, mut cur_h) = lock.window_size;
                    let min_w = 380.0 * ppp;
                    let min_h = 220.0 * ppp;
                    let dx = delta.x * ppp;
                    let dy = delta.y * ppp;

                    match dir {
                        egui::viewport::ResizeDirection::SouthEast => {
                            cur_w = (cur_w + dx).max(min_w);
                            cur_h = (cur_h + dy).max(min_h);
                        }
                        egui::viewport::ResizeDirection::SouthWest => {
                            let new_w = (cur_w - dx).max(min_w);
                            cur_x += cur_w - new_w;
                            cur_w = new_w;
                            cur_h = (cur_h + dy).max(min_h);
                        }
                        egui::viewport::ResizeDirection::NorthEast => {
                            cur_w = (cur_w + dx).max(min_w);
                            let new_h = (cur_h - dy).max(min_h);
                            cur_y += cur_h - new_h;
                            cur_h = new_h;
                        }
                        egui::viewport::ResizeDirection::NorthWest => {
                            let new_w = (cur_w - dx).max(min_w);
                            cur_x += cur_w - new_w;
                            cur_w = new_w;
                            let new_h = (cur_h - dy).max(min_h);
                            cur_y += cur_h - new_h;
                            cur_h = new_h;
                        }
                        egui::viewport::ResizeDirection::South => cur_h = (cur_h + dy).max(min_h),
                        egui::viewport::ResizeDirection::East => cur_w = (cur_w + dx).max(min_w),
                        egui::viewport::ResizeDirection::West => {
                            let new_w = (cur_w - dx).max(min_w);
                            cur_x += cur_w - new_w;
                            cur_w = new_w;
                        }
                        _ => {}
                    }

                    lock.window_pos = Some((cur_x, cur_y));
                    lock.window_size = (cur_w, cur_h);
                    queue_or_apply_geometry(ui.ctx(), ops, lock, (cur_x, cur_y), (cur_w, cur_h));
                }
            } else {
                if lock.is_pinned {
                    self.config.ui.pinned_pos = lock.window_pos;
                    self.config.ui.pinned_size = Some(lock.window_size);
                    views::persist_ui_config(lock, &mut self.config);
                }
                self.active_resize = None;
            }
            return;
        }

        if let Some(pointer_pos) = ui.input(|i| i.pointer.hover_pos()) {
            if let Some(dir) = detect_resize_direction(outer_rect, pointer_pos) {
                ui.ctx().set_cursor_icon(resize_cursor_icon(dir));
                if ui.input(|i| i.pointer.primary_pressed()) {
                    if lock.window_pos.is_none() {
                        lock.window_pos = Some(platform::current_window_position(lock));
                    }
                    self.active_resize = Some(dir);
                }
            }
        }
    }

    fn handle_header_drag(
        &mut self,
        ui: &mut egui::Ui,
        lock: &mut SharedPopupState,
        ops: &mut PostRenderOps,
        header: &views::HeaderEvents,
    ) {
        if header.drag_started {
            let start_win = platform::current_window_position(lock);
            lock.window_pos = Some(start_win);
            if let Some(start_cursor) = platform::cursor_pos_screen() {
                self.drag_anchor = Some((start_cursor, start_win));
            }
        }
        if header.drag_active {
            let target = if let (Some((start_cursor, start_win)), Some(cur_cursor)) =
                (self.drag_anchor, platform::cursor_pos_screen())
            {
                let dx = (cur_cursor.0 - start_cursor.0) as f32;
                let dy = (cur_cursor.1 - start_cursor.1) as f32;
                Some(((start_win.0 + dx).round(), (start_win.1 + dy).round()))
            } else {
                let delta = ui.input(|i| i.pointer.delta()) * ui.ctx().pixels_per_point();
                (delta.length_sq() > 0.0).then(|| {
                    let (x, y) = lock
                        .window_pos
                        .unwrap_or_else(|| platform::current_window_position(lock));
                    ((x + delta.x).round(), (y + delta.y).round())
                })
            };
            if let Some(pos) = target {
                if lock.window_pos != Some(pos) {
                    lock.window_pos = Some(pos);
                    queue_or_apply_geometry(ui.ctx(), ops, lock, pos, lock.window_size);
                }
            }
            ui.ctx().request_repaint();
        } else if (self.drag_anchor.take().is_some() || header.drag_stopped) && lock.is_pinned {
            self.config.ui.pinned_pos = lock.window_pos;
            self.config.ui.pinned_size = Some(lock.window_size);
            views::persist_ui_config(lock, &mut self.config);
        }
    }
}

fn detect_resize_direction(
    outer_rect: egui::Rect,
    pointer_pos: egui::Pos2,
) -> Option<egui::viewport::ResizeDirection> {
    let margin = 6.0;
    let corner = 14.0;
    let right = pointer_pos.x >= outer_rect.max.x - margin;
    let bottom = pointer_pos.y >= outer_rect.max.y - margin;
    let left = pointer_pos.y > 36.0 && pointer_pos.x <= outer_rect.min.x + margin;

    let c_right = pointer_pos.x >= outer_rect.max.x - corner;
    let c_bottom = pointer_pos.y >= outer_rect.max.y - corner;
    let c_left = pointer_pos.x <= outer_rect.min.x + corner;
    let c_top = pointer_pos.y <= outer_rect.min.y + 6.0;

    if c_bottom && c_right {
        Some(egui::viewport::ResizeDirection::SouthEast)
    } else if c_bottom && c_left {
        Some(egui::viewport::ResizeDirection::SouthWest)
    } else if c_top && pointer_pos.x <= outer_rect.min.x + 6.0 {
        Some(egui::viewport::ResizeDirection::NorthWest)
    } else if c_top && pointer_pos.x >= outer_rect.max.x - 6.0 {
        Some(egui::viewport::ResizeDirection::NorthEast)
    } else if bottom {
        Some(egui::viewport::ResizeDirection::South)
    } else if right && pointer_pos.y > 36.0 {
        Some(egui::viewport::ResizeDirection::East)
    } else if left {
        Some(egui::viewport::ResizeDirection::West)
    } else {
        None
    }
}

fn resize_cursor_icon(dir: egui::viewport::ResizeDirection) -> egui::CursorIcon {
    match dir {
        egui::viewport::ResizeDirection::SouthEast => egui::CursorIcon::ResizeSouthEast,
        egui::viewport::ResizeDirection::SouthWest => egui::CursorIcon::ResizeSouthWest,
        egui::viewport::ResizeDirection::NorthEast => egui::CursorIcon::ResizeNorthEast,
        egui::viewport::ResizeDirection::NorthWest => egui::CursorIcon::ResizeNorthWest,
        egui::viewport::ResizeDirection::South => egui::CursorIcon::ResizeSouth,
        egui::viewport::ResizeDirection::East => egui::CursorIcon::ResizeEast,
        egui::viewport::ResizeDirection::West => egui::CursorIcon::ResizeWest,
        _ => egui::CursorIcon::Default,
    }
}

fn sync_window_level(
    last_pinned: &mut Option<bool>,
    ctx: &egui::Context,
    state: &SharedPopupState,
    ops: &mut PostRenderOps,
) {
    if *last_pinned == Some(state.is_pinned) {
        return;
    }
    let level = if state.is_pinned {
        egui::WindowLevel::AlwaysOnTop
    } else {
        egui::WindowLevel::Normal
    };
    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
    if let Some(hwnd) = state.win32_hwnd {
        ops.win32_topmost = Some((hwnd, state.is_pinned));
    } else {
        platform::set_always_on_top(state.x11_window, None, state.is_pinned);
    }
    *last_pinned = Some(state.is_pinned);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_popup_restores_visibility_via_logic_path() {
        let config = AppConfig::default();
        let state = Arc::new(Mutex::new(SharedPopupState::new(&config)));
        let mut app = PopupApp::new(Arc::clone(&state), config);
        app.last_visible = Some(false);
        let ctx = egui::Context::default();
        {
            let mut lock = state.lock().unwrap();
            lock.is_visible = true;
            let ops = app.prepare_visibility_and_ops(&ctx, &mut lock);
            assert!(!ops.close_viewport);
        }
        assert_eq!(app.last_visible, Some(true));
    }
}
