use eframe::egui;

use crate::config::{AppConfig, ProviderConfig, SelectionMode, ThemeMode};
use crate::gui::state::{ActiveView, GuiCommand, SharedPopupState};
use crate::gui::views::{
    mode_label, persist_ui_config, provider_badge, record_control, setting_label, status_dot,
    text_button,
    theme::{ThemePalette, theme_mode_label},
};
use crate::translator::{capabilities_for_type, provider_descriptor};

pub(crate) fn render_settings_view(
    ui: &mut egui::Ui,
    lock: &mut SharedPopupState,
    config: &mut AppConfig,
    show_key_plain: &mut bool,
    palette: &ThemePalette,
) {
    let available_providers = lock.available_providers.clone();

    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: 14,
            right: 14,
            top: 12,
            bottom: 10,
        })
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("settings_scroll")
                .auto_shrink([false, false])
                .max_height(ui.available_height().max(0.0))
                .show(ui, |ui| {
                    let widgets = &mut ui.style_mut().visuals.widgets;
                    widgets.inactive.weak_bg_fill = palette.fill;
                    widgets.inactive.bg_stroke = egui::Stroke::NONE;
                    widgets.hovered.weak_bg_fill = palette.line;
                    widgets.hovered.bg_stroke = egui::Stroke::NONE;
                    widgets.active.weak_bg_fill = palette.line;
                    widgets.active.bg_stroke = egui::Stroke::NONE;
                    ui.style_mut().visuals.extreme_bg_color = palette.fill;
                    ui.spacing_mut().item_spacing.y = 6.0;

                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("设置")
                                .size(palette.fs_body)
                                .strong()
                                .color(palette.ink),
                        );
                        ui.add_space(14.0);

                        ui.label(
                            egui::RichText::new("翻译引擎")
                                .size(palette.fs_action)
                                .color(palette.sub),
                        );
                        let mut cur_sel_p = lock.settings.provider.clone();
                        egui::ComboBox::from_id_salt("settings_provider_dropdown")
                            .width(108.0)
                            .selected_text(
                                egui::RichText::new(provider_badge(&cur_sel_p))
                                    .size(palette.fs_action)
                                    .color(palette.ink),
                            )
                            .show_ui(ui, |ui| {
                                for p in &available_providers {
                                    ui.selectable_value(
                                        &mut cur_sel_p,
                                        p.clone(),
                                        provider_badge(p),
                                    );
                                }
                            })
                            .response
                            .on_hover_text("切换后立即生效并自动重新翻译当前文本");

                        if cur_sel_p != lock.settings.provider {
                            lock.load_provider_settings(config, &cur_sel_p);
                            lock.active_provider = cur_sel_p.clone();
                            config.active_provider = cur_sel_p.clone();
                            persist_ui_config(lock, config);
                            let text = lock.edit_text.clone();
                            if !text.trim().is_empty() {
                                lock.trigger_translate(&text);
                            }
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if text_button(ui, "返回", false, palette).clicked() {
                                lock.active_view = ActiveView::Translator;
                            }
                        });
                    });

                    if let Some(hint) =
                        provider_descriptor(&lock.settings.provider).and_then(|d| d.hint)
                    {
                        ui.label(
                            egui::RichText::new(hint)
                                .size(10.5)
                                .color(palette.faint),
                        );
                    }

                    // 取词模式设置项
                    ui.horizontal(|ui| {
                        setting_label(ui, "取词模式", palette);
                        let mut mode = lock.selection_mode;
                        egui::ComboBox::from_id_salt("settings_mode_select")
                            .width(108.0)
                            .selected_text(
                                egui::RichText::new(mode_label(mode))
                                    .size(palette.fs_action)
                                    .color(palette.ink),
                            )
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut mode,
                                    SelectionMode::Companion,
                                    "热键唤醒 · 连续划词 (默认：平时静默，弹窗打开后选词自动翻)",
                                );
                                ui.selectable_value(
                                    &mut mode,
                                    SelectionMode::Automatic,
                                    "始终划选翻译 (任意划选直接自动弹窗)",
                                );
                                ui.selectable_value(
                                    &mut mode,
                                    SelectionMode::Manual,
                                    "仅快捷键/手动 (鼠标划选不自动弹窗)",
                                );
                            });
                        if mode != lock.selection_mode {
                            lock.set_selection_mode(mode);
                            config.selection.set_mode(mode);
                            persist_ui_config(lock, config);
                        }
                    });

                    // 外观主题与译文字号
                    ui.horizontal(|ui| {
                        setting_label(ui, "外观主题", palette);
                        let mut theme_mode = lock.settings.theme;
                        egui::ComboBox::from_id_salt("settings_theme_select")
                            .width(82.0)
                            .selected_text(
                                egui::RichText::new(theme_mode_label(theme_mode))
                                    .size(palette.fs_action)
                                    .color(palette.ink),
                            )
                            .show_ui(ui, |ui| {
                                for m in [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark] {
                                    ui.selectable_value(&mut theme_mode, m, theme_mode_label(m));
                                }
                            });
                        if theme_mode != lock.settings.theme {
                            lock.settings.theme = theme_mode;
                            config.ui.theme = theme_mode;
                            persist_ui_config(lock, config);
                        }

                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new("字号")
                                .size(palette.fs_action)
                                .color(palette.sub),
                        );
                        ui.spacing_mut().slider_width = 64.0;
                        let mut font_size = lock.settings.font_size;
                        let changed = ui
                            .add(
                                egui::Slider::new(&mut font_size, 12.0..=20.0)
                                    .step_by(1.0)
                                    .suffix(" px")
                                    .show_value(true),
                            )
                            .changed();
                        if changed {
                            let clamped = font_size.clamp(12.0, 20.0);
                            lock.settings.font_size = clamped;
                            config.ui.font_size = clamped;
                            persist_ui_config(lock, config);
                        }
                    });

                    // 快捷键设置项
                    ui.horizontal(|ui| {
                        setting_label(ui, "快捷键", palette);
                        let response = ui.add(
                            egui::TextEdit::singleline(&mut lock.settings.hotkey)
                                .hint_text("如: alt+q")
                                .font(egui::FontId::proportional(palette.fs_action))
                                .desired_width(150.0),
                        );
                        if response.changed() {
                            lock.settings.hotkey_feedback = None;
                        }
                    });
                    ui.horizontal(|ui| {
                        setting_label(ui, "启动", palette);
                        if ui
                            .checkbox(&mut config.ui.start_hidden, "启动时隐藏浮窗")
                            .changed()
                        {
                            persist_ui_config(lock, config);
                        }
                        ui.add_space(8.0);
                        let mut autostart = lock.settings.autostart;
                        if ui.checkbox(&mut autostart, "开机自启").changed() {
                            lock.settings.autostart = autostart;
                            lock.settings.autostart_feedback = None;
                            if let Some(ref tx) = lock.tx_command {
                                let _ = tx.send(GuiCommand::SetAutostart(autostart));
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        setting_label(ui, "容灾", palette);
                        let mut fallback_enabled = lock.settings.fallback_to_microsoft;
                        if ui
                            .checkbox(
                                &mut fallback_enabled,
                                "LLM 引擎失败时自动回退至微软翻译",
                            )
                            .changed()
                        {
                            lock.settings.fallback_to_microsoft = fallback_enabled;
                            if fallback_enabled {
                                config.fallback_provider = Some("microsoft".to_string());
                            } else if config.fallback_provider.as_deref() == Some("microsoft") {
                                config.fallback_provider = None;
                            }
                            persist_ui_config(lock, config);
                        }
                    });
                    ui.horizontal(|ui| {
                        setting_label(ui, "词典", palette);
                        if ui
                            .checkbox(
                                &mut config.enable_word_dictionary,
                                "英文单词优先查词典（多义项 + 音标）",
                            )
                            .changed()
                        {
                            persist_ui_config(lock, config);
                        }
                    });
                    if let Some((ok, ref msg)) = lock.settings.autostart_feedback {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(msg)
                                    .size(palette.fs_action)
                                    .color(if ok { palette.ok } else { palette.err }),
                            )
                            .wrap(),
                        );
                    }
                    if let Some((ok, msg)) = &lock.settings.hotkey_feedback {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(msg)
                                    .size(palette.fs_action)
                                    .color(if *ok { palette.ok } else { palette.err }),
                            )
                            .wrap(),
                        );
                    }

                    // API Key 输入
                    ui.horizontal(|ui| {
                        setting_label(ui, "API Key", palette);
                        ui.add(
                            egui::TextEdit::singleline(&mut lock.settings.api_key)
                                .password(!*show_key_plain)
                                .font(egui::FontId::proportional(palette.fs_action))
                                .desired_width((ui.available_width() - 48.0).max(40.0)),
                        );
                        let eye = if *show_key_plain { "隐藏" } else { "显示" };
                        if text_button(ui, eye, false, palette).clicked() {
                            *show_key_plain = !*show_key_plain;
                        }
                    });

                    // Base URL 输入
                    ui.horizontal(|ui| {
                        setting_label(ui, "Base URL", palette);
                        ui.add(
                            egui::TextEdit::singleline(&mut lock.settings.base_url)
                                .font(egui::FontId::proportional(palette.fs_action))
                                .desired_width(ui.available_width()),
                        );
                    });

                    // Model 名称输入
                    ui.horizontal(|ui| {
                        setting_label(ui, "模型", palette);
                        ui.add(
                            egui::TextEdit::singleline(&mut lock.settings.model)
                                .font(egui::FontId::proportional(palette.fs_action))
                                .desired_width(ui.available_width()),
                        );
                    });

                    let current_provider_type = config
                        .providers
                        .get(&lock.settings.provider)
                        .map(|c| c.provider_type.clone())
                        .or_else(|| {
                            provider_descriptor(&lock.settings.provider)
                                .map(|d| d.provider_type.to_string())
                        })
                        .unwrap_or_else(|| "openai_compatible".to_string());
                    let current_caps = capabilities_for_type(&current_provider_type);

                    if current_caps.streaming {
                        ui.horizontal(|ui| {
                            setting_label(ui, "流式", palette);
                            ui.checkbox(&mut lock.settings.stream, "启用流式输出 (SSE)");
                        });
                    }

                    ui.add_space(6.0);

                    // 底部操作按钮
                    ui.horizontal(|ui| {
                        let test_btn = egui::Button::new(
                            egui::RichText::new("测试连接")
                                .size(palette.fs_action)
                                .color(palette.sub),
                        )
                        .fill(palette.fill)
                        .stroke(egui::Stroke::NONE)
                        .corner_radius(6.0);
                        if ui
                            .add(test_btn)
                            .on_hover_text("测试当前服务商接口是否联通")
                            .clicked()
                        {
                            let p_name = lock.settings.provider.clone();
                            let p_cfg = ProviderConfig {
                                name: p_name.clone(),
                                provider_type: current_provider_type.clone(),
                                base_url: lock.settings.base_url.clone(),
                                api_key: lock.settings.api_key.clone(),
                                model: lock.settings.model.clone(),
                                timeout_seconds: 10.0,
                                system_prompt: "You are a professional translator.".into(),
                                stream: lock.settings.stream,
                            };
                            lock.settings.test_feedback = Some((true, "正在连接测试中...".into()));
                            if let Some(ref tx) = lock.tx_command {
                                let _ = tx.send(GuiCommand::TestProvider {
                                    provider_name: p_name,
                                    provider_config: p_cfg,
                                });
                            }
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let save_text_color = if palette.is_dark {
                                palette.surface
                            } else {
                                egui::Color32::WHITE
                            };
                            let save_btn = egui::Button::new(
                                egui::RichText::new("保存")
                                    .size(palette.fs_action)
                                    .color(save_text_color),
                            )
                            .fill(palette.ink)
                            .stroke(egui::Stroke::NONE)
                            .corner_radius(6.0);
                            let save_resp = ui.add(save_btn);
                            record_control(ui, "settings_save", save_resp.rect);
                            if save_resp.clicked() {
                                let new_hotkey = lock.settings.hotkey.trim().to_lowercase();
                                if let Err(error) =
                                    crate::selection::hotkey::validate_hotkey(&new_hotkey)
                                {
                                    lock.settings.hotkey_feedback = Some((false, error));
                                    lock.settings.test_feedback = None;
                                    return;
                                }
                                let p_name = lock.settings.provider.clone();
                                let mut p_cfg =
                                    config.providers.get(&p_name).cloned().unwrap_or_default();
                                p_cfg.api_key = lock.settings.api_key.clone();
                                p_cfg.base_url = lock.settings.base_url.clone();
                                p_cfg.model = lock.settings.model.clone();
                                p_cfg.stream = lock.settings.stream;
                                config.providers.insert(p_name, p_cfg);

                                config.ui.theme = lock.settings.theme;
                                config.ui.font_size = lock.settings.font_size.clamp(12.0, 20.0);
                                config.selection.set_mode(lock.selection_mode);
                                config.read_only_fallback = false;

                                // 快捷键在全局监听线程确认注册成功后才落盘提交，失败时保留旧快捷键并允许重试
                                config.selection.hotkey = lock.settings.committed_hotkey.clone();
                                let needs_hotkey_update = new_hotkey
                                    != lock.settings.committed_hotkey
                                    || lock
                                        .settings
                                        .hotkey_feedback
                                        .as_ref()
                                        .is_some_and(|(ok, _)| !ok);
                                if needs_hotkey_update {
                                    lock.settings.pending_hotkey = Some(new_hotkey.clone());
                                    lock.settings.hotkey_feedback = Some((
                                        true,
                                        format!("正在注册快捷键：{new_hotkey}..."),
                                    ));
                                    lock.update_hotkey(&new_hotkey);
                                }

                                if let Some(ref tx) = lock.tx_command {
                                    let _ = tx.send(GuiCommand::SaveConfigWithFeedback(
                                        config.clone(),
                                    ));
                                } else {
                                    match config.save() {
                                        Ok(()) => {
                                            lock.settings.test_feedback =
                                                Some((true, "配置保存成功".into()));
                                        }
                                        Err(error) => {
                                            lock.settings.test_feedback =
                                                Some((false, format!("配置保存失败：{error}")));
                                        }
                                    }
                                }
                            }
                        });
                    });

                    if let Some((ok, ref msg)) = lock.settings.test_feedback {
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            status_dot(ui, if ok { palette.ok } else { palette.err });
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(msg)
                                        .size(palette.fs_action)
                                        .color(if ok { palette.sub } else { palette.err }),
                                )
                                .wrap(),
                            );
                        });
                    }
                });
        });
}

#[cfg(test)]
mod tests {
    use eframe::egui;

    use crate::gui::state::{ActiveView, TranslationStatus};
    use crate::gui::views::test_support::{render, texts};

    #[test]
    fn settings_with_long_feedback_scrolls_inside_compact_window() {
        let size = egui::vec2(380.0, 220.0);
        let (output, used) = render(size, TranslationStatus::Idle, ActiveView::Settings, 0.33, false);
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, size).expand(0.5);
        assert!(bounds.contains_rect(used), "{used:?}");
        for label in ["设置", "返回", "微软翻译", "外观主题", "开机自启"] {
            let text = texts(&output);
            assert!(
                text.iter()
                    .any(|(value, rect)| value == label && bounds.contains_rect(*rect)),
                "missing visible {label}"
            );
        }
        output.drop_without_applying_deltas();
    }

    #[test]
    fn saving_unrelated_settings_preserves_custom_fallback_and_tray_selection_mode() {
        use crate::config::{AppConfig, SelectionMode, ThemeMode};
        use crate::gui::state::{GuiCommand, SharedPopupState};
        use crate::gui::views::test_support::{control_rect, interactive_app};

        let config = AppConfig {
            fallback_provider: Some("openai".into()),
            ..AppConfig::default()
        };
        let mut state = SharedPopupState::new(&config);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        // Simulate tray switching selection mode while GUI config still had Companion.
        state.set_selection_mode(SelectionMode::Automatic);
        state.active_view = ActiveView::Settings;
        state.settings.theme = ThemeMode::Dark;

        let (mut app, ctx) = interactive_app(config, state);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 600.0));
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| app.render_for_test(ui),
        )
        .drop_without_applying_deltas();
        let pos = control_rect(&ctx, "settings_save").center();
        for pressed in [true, false] {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events: vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
                |ui| app.render_for_test(ui),
            )
            .drop_without_applying_deltas();
        }

        let saved = match rx.try_recv().unwrap() {
            GuiCommand::SaveConfigWithFeedback(cfg) => cfg,
            other => panic!("unexpected command: {other:?}"),
        };
        assert_eq!(saved.fallback_provider.as_deref(), Some("openai"));
        assert_eq!(saved.selection.get_mode(), SelectionMode::Automatic);
        assert_eq!(saved.ui.theme, ThemeMode::Dark);
    }
}
