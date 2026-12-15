pub(crate) mod history;
pub(crate) mod markdown;
pub(crate) mod settings;
pub(crate) mod theme;
pub(crate) mod translator;

use eframe::egui;

use crate::config::{AppConfig, SelectionMode, provider_display_name};
use crate::gui::state::{ActiveView, GuiCommand, SharedPopupState};
use theme::ThemePalette;

pub(crate) const HEADER_HEIGHT: f32 = 28.0;
pub(crate) const FOOTER_HEIGHT: f32 = 24.0;

#[derive(Default)]
pub(crate) struct HeaderEvents {
    pub trigger_retranslate: bool,
    pub toggle_pin: bool,
    pub drag_started: bool,
    pub drag_active: bool,
    pub drag_stopped: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Icon {
    Pin,
    History,
    Sliders,
    Close,
    Swap,
    Star,
}

pub(crate) fn render_header_bar(
    ui: &mut egui::Ui,
    lock: &mut SharedPopupState,
    config: &mut AppConfig,
    has_drag_anchor: bool,
    palette: &ThemePalette,
) -> HeaderEvents {
    let mut events = HeaderEvents::default();
    let is_pinned = lock.is_pinned;
    let show_settings = lock.active_view == ActiveView::Settings;
    let show_history = lock.active_view == ActiveView::History;
    let mut source_lang = lock.source_lang.clone();
    let mut target_lang = lock.target_lang.clone();

    // Every header control uses the same 28-point cell and center.
    let header_frame = egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), HEADER_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(2.0, 0.0);
                    if language_selector(ui, "source", &mut source_lang, true, palette).changed() {
                        events.trigger_retranslate = true;
                    }
                    if icon_button(
                        ui,
                        Icon::Swap,
                        false,
                        true,
                        "互换源语言与目标语言",
                        palette,
                    )
                    .clicked()
                    {
                        // Commit dropdown edits before asking state to resolve auto.
                        lock.source_lang = source_lang.clone();
                        lock.target_lang = target_lang.clone();
                        lock.swap_languages();
                        source_lang = lock.source_lang.clone();
                        target_lang = lock.target_lang.clone();
                        events.trigger_retranslate = !lock.edit_text.trim().is_empty();
                        // swap_languages already updated state, so persist explicitly.
                        config.source_lang = source_lang.clone();
                        config.target_lang = target_lang.clone();
                        persist_ui_config(lock, config);
                    }
                    if language_selector(ui, "target", &mut target_lang, true, palette).changed() {
                        events.trigger_retranslate = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if icon_button(
                            ui,
                            Icon::Close,
                            false,
                            true,
                            "收起浮窗 (Alt+Q 呼出)",
                            palette,
                        )
                        .clicked()
                        {
                            lock.hide_explicit();
                        }
                        if icon_button(
                            ui,
                            Icon::Sliders,
                            show_settings,
                            true,
                            "管理翻译服务、取词模式与快捷键",
                            palette,
                        )
                        .clicked()
                        {
                            lock.active_view = if show_settings {
                                ActiveView::Translator
                            } else {
                                ActiveView::Settings
                            };
                            lock.history.confirm_clear = false;
                            if lock.active_view == ActiveView::Settings {
                                let active_p = lock.active_provider.clone();
                                lock.load_provider_settings(config, &active_p);
                                if let Some(ref tx) = lock.tx_command {
                                    let _ = tx.send(GuiCommand::RefreshAutostart);
                                }
                            }
                        }
                        if icon_button(
                            ui,
                            Icon::History,
                            show_history,
                            true,
                            "翻译历史与收藏",
                            palette,
                        )
                        .clicked()
                        {
                            lock.active_view = if show_history {
                                ActiveView::Translator
                            } else {
                                ActiveView::History
                            };
                            lock.history.confirm_clear = false;
                            if lock.active_view == ActiveView::History {
                                lock.request_history_load();
                            }
                        }
                        let pin_tip = if is_pinned {
                            "取消固定（恢复自动隐藏与跟随）"
                        } else {
                            "固定在最上方（置顶、固定位置且不自动隐藏）"
                        };
                        if icon_button(ui, Icon::Pin, is_pinned, true, pin_tip, palette).clicked() {
                            events.toggle_pin = true;
                        }
                        // Only the gap between language controls and tools drags.
                        let remaining_w = ui.available_width();
                        if remaining_w > 0.0 {
                            let (rect, response) = ui.allocate_exact_size(
                                egui::vec2(remaining_w, HEADER_HEIGHT),
                                egui::Sense::drag(),
                            );
                            record_control(ui, "drag", rect);
                            events.drag_started =
                                response.drag_started() || (response.dragged() && !has_drag_anchor);
                            events.drag_active = response.dragged();
                            events.drag_stopped = response.drag_stopped();
                        }
                    });
                },
            );
        });

    let header_bottom = header_frame.response.rect.max.y;
    ui.painter().hline(
        ui.max_rect().x_range(),
        header_bottom,
        egui::Stroke::new(1.0, palette.line),
    );

    // 状态变动落盘
    if source_lang != lock.source_lang {
        lock.source_lang = source_lang.clone();
        config.source_lang = source_lang;
        persist_ui_config(lock, config);
    }
    if target_lang != lock.target_lang {
        lock.target_lang = target_lang.clone();
        config.target_lang = target_lang;
        persist_ui_config(lock, config);
    }

    events
}

// Private geometry observations let tests click the real widgets, without a UI mode.
pub(crate) fn record_control(_ui: &egui::Ui, _name: &str, _rect: egui::Rect) {
    #[cfg(test)]
    _ui.ctx()
        .data_mut(|data| data.insert_temp(egui::Id::new(("popup_control", _name)), _rect));
}

pub(crate) fn language_selector(
    ui: &mut egui::Ui,
    name: &str,
    lang: &mut String,
    auto: bool,
    palette: &ThemePalette,
) -> egui::Response {
    let width = if auto && name == "source" { 64.0 } else { 56.0 };
    let (rect, mut response) =
        ui.allocate_exact_size(egui::vec2(width, HEADER_HEIGHT), egui::Sense::click());
    record_control(ui, name, rect);
    if response.hovered() {
        ui.painter().rect_filled(rect, 6.0, palette.fill);
    }
    let galley = ui.painter().layout_no_wrap(
        lang_display_short(lang).into(),
        egui::FontId::proportional(palette.fs_body),
        palette.ink,
    );
    let text_rect = egui::Rect::from_min_max(
        rect.min + egui::vec2(6.0, 0.0),
        rect.max - egui::vec2(20.0, 0.0),
    );
    ui.painter()
        .galley(text_rect.center() - galley.size() * 0.5, galley, palette.ink);
    let arrow = egui::pos2(rect.right() - 11.0, rect.center().y);
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            arrow + egui::vec2(-3.5, -2.0),
            arrow + egui::vec2(3.5, -2.0),
            arrow + egui::vec2(0.0, 2.0),
        ],
        palette.sub,
        egui::Stroke::NONE,
    ));
    let before = lang.clone();
    egui::Popup::menu(&response)
        .id(ui.make_persistent_id(("language_menu", name)))
        .width(160.0)
        .show(|ui| {
            if auto {
                let auto_label = if name == "target" {
                    "自动 (中↔英)"
                } else {
                    "自动检测"
                };
                ui.selectable_value(lang, "auto".into(), auto_label);
            }
            for (code, label) in COMMON_LANGS {
                ui.selectable_value(lang, code.into(), label);
            }
        });
    if *lang != before {
        response.mark_changed();
    }
    response
}

pub(crate) fn pane_footer_rect(rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_max(
        egui::pos2(rect.left(), rect.bottom() - FOOTER_HEIGHT),
        rect.max,
    )
}

pub(crate) fn footer_row(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    name: &str,
    contents: impl FnOnce(&mut egui::Ui),
) {
    record_control(ui, name, rect);
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.set_height(FOOTER_HEIGHT);
            ui.spacing_mut().item_spacing.y = 0.0;
            contents(ui);
        },
    );
}

pub(crate) fn sync_worker_config(state: &SharedPopupState, config: &mut AppConfig) {
    // Keep selection mode aligned with the latest SharedPopupState (e.g. tray mode switches)
    // so unrelated GUI saves never clobber a tray selection-mode change.
    config.selection.set_mode(state.selection_mode);
    if let Some(tx) = &state.tx_command {
        let _ = tx.send(GuiCommand::SaveConfig(config.clone()));
    }
}

pub(crate) fn persist_ui_config(state: &SharedPopupState, config: &mut AppConfig) {
    config.selection.set_mode(state.selection_mode);
    if state.tx_command.is_some() {
        sync_worker_config(state, config);
    } else if !cfg!(test) {
        let _ = config.save();
    }
}

pub(crate) fn provider_badge(p: &str) -> &'static str {
    provider_display_name(p)
}

pub(crate) fn mode_label(mode: SelectionMode) -> &'static str {
    match mode {
        SelectionMode::Automatic => "划选翻译",
        SelectionMode::Companion => "按需划词",
        SelectionMode::Manual => "手动模式",
    }
}

const COMMON_LANGS: [(&str, &str); 8] = [
    ("zh-CN", "简体中文"),
    ("en", "英语 (English)"),
    ("ja", "日语 (日本語)"),
    ("ko", "韩语 (Korean)"),
    ("fr", "法语 (Français)"),
    ("de", "德语 (Deutsch)"),
    ("es", "西语 (Español)"),
    ("ru", "俄语 (Русский)"),
];

fn lang_display_short(lang: &str) -> &'static str {
    match lang {
        "auto" => "自动",
        "zh-CN" | "zh" => "中",
        "en" => "英",
        "ja" => "日",
        "ko" => "韩",
        "fr" => "法",
        "de" => "德",
        "es" => "西",
        "ru" => "俄",
        _ => "语",
    }
}

pub(crate) fn paint_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    icon: Icon,
    color: egui::Color32,
    active: bool,
) {
    let k = rect.width().min(rect.height()) / 16.0;
    let p = |x: f32, y: f32| egui::pos2(rect.min.x + x * k, rect.min.y + y * k);
    let stroke = egui::Stroke::new(1.6, color);
    match icon {
        Icon::Close => {
            painter.line_segment([p(4.5, 4.5), p(11.5, 11.5)], stroke);
            painter.line_segment([p(11.5, 4.5), p(4.5, 11.5)], stroke);
        }
        Icon::Swap => {
            painter.line_segment([p(2.0, 5.5), p(13.0, 5.5)], stroke);
            painter.line_segment([p(10.8, 3.3), p(13.0, 5.5)], stroke);
            painter.line_segment([p(10.8, 7.7), p(13.0, 5.5)], stroke);
            painter.line_segment([p(14.0, 10.5), p(3.0, 10.5)], stroke);
            painter.line_segment([p(5.2, 8.3), p(3.0, 10.5)], stroke);
            painter.line_segment([p(5.2, 12.7), p(3.0, 10.5)], stroke);
        }
        Icon::History => {
            painter.circle_stroke(p(8.0, 8.0), 5.3 * k, stroke);
            painter.line_segment([p(8.0, 4.8), p(8.0, 8.2)], stroke);
            painter.line_segment([p(8.0, 8.2), p(10.5, 9.7)], stroke);
        }
        Icon::Sliders => {
            painter.line_segment([p(2.0, 5.5), p(14.0, 5.5)], stroke);
            painter.line_segment([p(2.0, 10.5), p(14.0, 10.5)], stroke);
            painter.circle_filled(p(10.0, 5.5), 1.7 * k.max(1.0), color);
            painter.circle_filled(p(6.0, 10.5), 1.7 * k.max(1.0), color);
        }
        Icon::Pin => {
            let pin = |x: f32, y: f32| {
                if active {
                    p(x, y)
                } else {
                    let (dx, dy) = (x - 8.0, y - 8.0);
                    p(8.0 + (dx + dy) * 0.70710677, 8.0 + (dy - dx) * 0.70710677)
                }
            };
            let head = vec![
                pin(5.0, 2.5),
                pin(11.0, 2.5),
                pin(10.0, 4.0),
                pin(10.0, 7.0),
                pin(12.0, 9.0),
                pin(4.0, 9.0),
                pin(6.0, 7.0),
                pin(6.0, 4.0),
            ];
            if active {
                for points in [
                    vec![pin(5.0, 2.5), pin(11.0, 2.5), pin(11.0, 4.0), pin(5.0, 4.0)],
                    vec![pin(6.0, 4.0), pin(10.0, 4.0), pin(10.0, 7.0), pin(6.0, 7.0)],
                    vec![pin(6.0, 7.0), pin(10.0, 7.0), pin(12.0, 9.0), pin(4.0, 9.0)],
                ] {
                    painter.add(egui::Shape::convex_polygon(
                        points,
                        color,
                        egui::Stroke::NONE,
                    ));
                }
            } else {
                painter.add(egui::Shape::closed_line(head, stroke));
            }
            painter.line_segment([pin(8.0, 9.0), pin(8.0, 14.0)], stroke);
        }
        Icon::Star => {
            let outer_r = 5.6;
            let inner_r = 2.4;
            let mut outer = Vec::with_capacity(5);
            let mut inner = Vec::with_capacity(5);
            for i in 0..5 {
                let a_out = -std::f32::consts::FRAC_PI_2 + (i as f32) * std::f32::consts::TAU / 5.0;
                let a_in = a_out + std::f32::consts::PI / 5.0;
                outer.push(p(8.0 + outer_r * a_out.cos(), 8.3 + outer_r * a_out.sin()));
                inner.push(p(8.0 + inner_r * a_in.cos(), 8.3 + inner_r * a_in.sin()));
            }
            if active {
                painter.add(egui::Shape::convex_polygon(
                    inner.clone(),
                    color,
                    egui::Stroke::NONE,
                ));
                for i in 0..5 {
                    let prev_in = inner[(i + 4) % 5];
                    painter.add(egui::Shape::convex_polygon(
                        vec![prev_in, outer[i], inner[i]],
                        color,
                        egui::Stroke::NONE,
                    ));
                }
            } else {
                let mut ring = Vec::with_capacity(10);
                for i in 0..5 {
                    ring.push(outer[i]);
                    ring.push(inner[i]);
                }
                painter.add(egui::Shape::closed_line(
                    ring,
                    egui::Stroke::new(1.4, color),
                ));
            }
        }
    }
}

pub(crate) fn icon_button(
    ui: &mut egui::Ui,
    icon: Icon,
    active: bool,
    enabled: bool,
    tooltip: &str,
    palette: &ThemePalette,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(HEADER_HEIGHT, HEADER_HEIGHT),
        egui::Sense::click(),
    );
    record_control(
        ui,
        match icon {
            Icon::Swap => "swap",
            Icon::Pin => "pin",
            Icon::History => "history",
            Icon::Sliders => "settings",
            Icon::Close => "close",
            Icon::Star => "favorite",
        },
        rect,
    );
    if ui.is_rect_visible(rect) {
        if enabled && active {
            ui.painter().rect_filled(rect, 6.0, palette.active_fill);
            ui.painter().rect_stroke(
                rect,
                6.0,
                egui::Stroke::new(1.0, palette.active),
                egui::StrokeKind::Inside,
            );
        } else if enabled && resp.hovered() {
            ui.painter().rect_filled(rect, 6.0, palette.fill);
        }
        let color = if !enabled {
            palette.faint
        } else if active {
            palette.active
        } else if resp.hovered() {
            palette.ink
        } else {
            palette.sub
        };
        paint_icon(
            ui.painter(),
            egui::Rect::from_center_size(rect.center(), egui::vec2(16.0, 16.0)),
            icon,
            color,
            active,
        );
    }
    resp.on_hover_text(tooltip)
}

pub(crate) fn footer_star_button(
    ui: &mut egui::Ui,
    is_favorite: bool,
    palette: &ThemePalette,
) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(FOOTER_HEIGHT, FOOTER_HEIGHT), egui::Sense::click());
    record_control(ui, "favorite", rect);
    if ui.is_rect_visible(rect) {
        if is_favorite {
            ui.painter().rect_filled(rect, 5.0, palette.active_fill);
        } else if resp.hovered() {
            ui.painter().rect_filled(rect, 5.0, palette.fill);
        }
        let color = if is_favorite {
            palette.active
        } else if resp.hovered() {
            palette.ink
        } else {
            palette.sub
        };
        paint_icon(
            ui.painter(),
            egui::Rect::from_center_size(rect.center(), egui::vec2(14.0, 14.0)),
            Icon::Star,
            color,
            is_favorite,
        );
    }
    resp.on_hover_text(if is_favorite { "取消收藏" } else { "收藏此翻译" })
}

pub(crate) fn text_button(
    ui: &mut egui::Ui,
    label: &str,
    strong: bool,
    palette: &ThemePalette,
) -> egui::Response {
    let color = if strong { palette.ink } else { palette.sub };
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        egui::FontId::proportional(palette.fs_action),
        color,
    );
    let size = egui::vec2(galley.size().x + 12.0, FOOTER_HEIGHT);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    record_control(ui, label, rect);
    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter().rect_filled(rect, 5.0, palette.fill);
        }
        ui.painter()
            .galley(rect.center() - galley.size() * 0.5, galley, color);
    }
    resp
}

pub(crate) fn setting_label(ui: &mut egui::Ui, text: &str, palette: &ThemePalette) {
    ui.allocate_ui_with_layout(
        egui::vec2(66.0, 20.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.label(
                egui::RichText::new(text)
                    .size(palette.fs_action)
                    .color(palette.sub),
            );
        },
    );
}

pub(crate) fn status_dot(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.0, color);
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::{Arc, Mutex};

    use eframe::egui;

    use crate::config::AppConfig;
    use crate::gui::popup::PopupApp;
    use crate::gui::state::{ActiveView, SharedPopupState, TranslationStatus};

    pub(crate) fn render(
        size: egui::Vec2,
        status: TranslationStatus,
        active_view: ActiveView,
        ratio: f32,
        collapsed: bool,
    ) -> (egui::FullOutput, egui::Rect) {
        let mut config = AppConfig::default();
        config.ui.splitter_ratio = ratio;
        let mut state = SharedPopupState::new(&config);
        state.is_visible = true;
        state.active_view = active_view;
        state.only_translation = collapsed;
        state.edit_text = "Long source text with words that wrap and scroll.\n".repeat(100);
        state.settings.base_url = "https://example.com/".repeat(50);
        state.settings.test_feedback = Some((false, "Long provider failure feedback. ".repeat(100)));
        state.settings.hotkey_feedback = Some((
            false,
            "Registration feedback with a long explanation. ".repeat(20),
        ));
        state.status = status;
        let mut app = PopupApp::new(Arc::new(Mutex::new(state)), config);
        let ctx = egui::Context::default();
        let mut used = egui::Rect::NOTHING;
        let mut run = || {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                },
                |ui| {
                    app.render_for_test(ui);
                    used = ui.min_rect();
                },
            )
        };
        run().drop_without_applying_deltas();
        let output = run();
        (output, used)
    }

    pub(crate) fn texts(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
        fn collect(shape: &egui::Shape, result: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(text) => result.push((
                    text.galley.text().to_string(),
                    egui::Rect::from_min_size(text.pos, text.galley.size()),
                )),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, result);
                    }
                }
                _ => {}
            }
        }
        let mut result = Vec::new();
        for shape in &output.shapes {
            collect(&shape.shape, &mut result);
        }
        result
    }

    pub(crate) fn control_rect(ctx: &egui::Context, name: &str) -> egui::Rect {
        ctx.data(|data| data.get_temp(egui::Id::new(("popup_control", name))))
            .unwrap_or_else(|| panic!("missing control geometry: {name}"))
    }

    pub(crate) fn interaction_frame(
        app: &mut PopupApp,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(380.0, 280.0),
                )),
                events,
                ..Default::default()
            },
            |ui| app.render_for_test(ui),
        )
    }

    pub(crate) fn interactive_app(
        config: AppConfig,
        mut state: SharedPopupState,
    ) -> (PopupApp, egui::Context) {
        state.is_visible = true;
        let mut app = PopupApp::new(Arc::new(Mutex::new(state)), config);
        // Avoid mapping a native window in this headless interaction harness.
        app.mark_headless_ready_for_test();
        let ctx = egui::Context::default();
        interaction_frame(&mut app, &ctx, vec![]).drop_without_applying_deltas();
        interaction_frame(&mut app, &ctx, vec![]).drop_without_applying_deltas();
        (app, ctx)
    }

    pub(crate) fn click_control(app: &mut PopupApp, ctx: &egui::Context, name: &str) {
        let pos = control_rect(ctx, name).center();
        for pressed in [true, false] {
            interaction_frame(
                app,
                ctx,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            )
            .drop_without_applying_deltas();
        }
        interaction_frame(app, ctx, vec![]).drop_without_applying_deltas();
    }
}
