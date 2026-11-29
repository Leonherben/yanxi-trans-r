use eframe::egui;

use crate::config::{AppConfig, ProviderConfig, SelectionMode};
use crate::gui::state::{ActiveView, GuiCommand, SharedPopupState};
use crate::gui::views::{
    mode_label, provider_badge, setting_label, status_dot, sync_worker_config, text_button, theme,
};

pub(crate) fn render_settings_view(
    ui: &mut egui::Ui,
    lock: &mut SharedPopupState,
    config: &mut AppConfig,
    show_key_plain: &mut bool,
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
                    widgets.inactive.weak_bg_fill = theme::FILL;
                    widgets.inactive.bg_stroke = egui::Stroke::NONE;
                    widgets.hovered.weak_bg_fill = theme::LINE;
                    widgets.hovered.bg_stroke = egui::Stroke::NONE;
                    widgets.active.weak_bg_fill = theme::LINE;
                    widgets.active.bg_stroke = egui::Stroke::NONE;
                    ui.style_mut().visuals.extreme_bg_color = theme::FILL;
                    ui.spacing_mut().item_spacing.y = 6.0;

                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("设置")
                                .size(theme::FS_BODY)
                                .strong()
                                .color(theme::INK),
                        );
                        ui.add_space(14.0);

                        ui.label(
                            egui::RichText::new("翻译引擎")
                                .size(theme::FS_ACTION)
                                .color(theme::SUB),
                        );
                        let mut cur_sel_p = lock.settings_provider.clone();
                        egui::ComboBox::from_id_salt("settings_provider_dropdown")
                            .width(108.0)
                            .selected_text(
                                egui::RichText::new(provider_badge(&cur_sel_p))
                                    .size(theme::FS_ACTION)
                                    .color(theme::INK),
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

                        if cur_sel_p != lock.settings_provider {
                            lock.load_provider_settings(config, &cur_sel_p);
                            lock.active_provider = cur_sel_p.clone();
                            config.active_provider = cur_sel_p.clone();
                            let _ = config.save();
                            sync_worker_config(lock, config);
                            let text = lock.edit_text.clone();
                            if !text.trim().is_empty() {
                                lock.trigger_translate(&text);
                            }
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if text_button(ui, "返回", false).clicked() {
                                lock.active_view = ActiveView::Translator;
                            }
                        });
                    });

                    if lock.settings_provider == "microsoft" {
                        ui.label(
                            egui::RichText::new(
                                "微软官方通道默认无需填写 API Key，开箱即用；如有 Azure Key 可填入下方。",
                            )
                            .size(10.5)
                            .color(theme::FAINT),
                        );
                    }

                    // 取词模式设置项
                    ui.horizontal(|ui| {
                        setting_label(ui, "取词模式");
                        let mut mode = lock.selection_mode;
                        egui::ComboBox::from_id_salt("settings_mode_select")
                            .width(108.0)
                            .selected_text(
                                egui::RichText::new(mode_label(mode))
                                    .size(theme::FS_ACTION)
                                    .color(theme::INK),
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
                            lock.selection_mode = mode;
                            config.selection.set_mode(mode);
                            let _ = config.save();
                            sync_worker_config(lock, config);
                        }
                    });

                    // 快捷键设置项
                    ui.horizontal(|ui| {
                        setting_label(ui, "快捷键");
                        let response = ui.add(
                            egui::TextEdit::singleline(&mut lock.settings_hotkey)
                                .hint_text("如: alt+q")
                                .font(egui::FontId::proportional(theme::FS_ACTION))
                                .desired_width(150.0),
                        );
                        if response.changed() {
                            lock.hotkey_feedback = None;
                        }
                    });
                    ui.horizontal(|ui| {
                        setting_label(ui, "启动");
                        if ui
                            .checkbox(&mut config.ui.start_hidden, "启动时隐藏浮窗")
                            .changed()
                        {
                            let _ = config.save();
                        }
                        ui.add_space(8.0);
                        let mut autostart = lock.settings_autostart;
                        if ui.checkbox(&mut autostart, "开机自启").changed() {
                            lock.settings_autostart = autostart;
                            lock.autostart_feedback = None;
                            if let Some(ref tx) = lock.tx_command {
                                let _ = tx.send(GuiCommand::SetAutostart(autostart));
                            }
                        }
                    });
                    if let Some((ok, ref msg)) = lock.autostart_feedback {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(msg)
                                    .size(theme::FS_ACTION)
                                    .color(if ok { theme::OK } else { theme::ERR }),
                            )
                            .wrap(),
                        );
                    }
                    if let Some((ok, msg)) = &lock.hotkey_feedback {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(msg)
                                    .size(theme::FS_ACTION)
                                    .color(if *ok { theme::OK } else { theme::ERR }),
                            )
                            .wrap(),
                        );
                    }

                    // API Key 输入
                    ui.horizontal(|ui| {
                        setting_label(ui, "API Key");
                        ui.add(
                            egui::TextEdit::singleline(&mut lock.settings_api_key)
                                .password(!*show_key_plain)
                                .font(egui::FontId::proportional(theme::FS_ACTION))
                                .desired_width((ui.available_width() - 48.0).max(40.0)),
                        );
                        let eye = if *show_key_plain { "隐藏" } else { "显示" };
                        if text_button(ui, eye, false).clicked() {
                            *show_key_plain = !*show_key_plain;
                        }
                    });

                    // Base URL 输入
                    ui.horizontal(|ui| {
                        setting_label(ui, "Base URL");
                        ui.add(
                            egui::TextEdit::singleline(&mut lock.settings_base_url)
                                .font(egui::FontId::proportional(theme::FS_ACTION))
                                .desired_width(ui.available_width()),
                        );
                    });

                    // Model 名称输入
                    ui.horizontal(|ui| {
                        setting_label(ui, "模型");
                        ui.add(
                            egui::TextEdit::singleline(&mut lock.settings_model)
                                .font(egui::FontId::proportional(theme::FS_ACTION))
                                .desired_width(ui.available_width()),
                        );
                    });

                    if lock.settings_provider != "microsoft" {
                        ui.horizontal(|ui| {
                            setting_label(ui, "流式");
                            ui.checkbox(&mut lock.settings_stream, "启用流式输出 (SSE)");
                        });
                    }

                    ui.add_space(6.0);

                    // 底部操作按钮
                    ui.horizontal(|ui| {
                        let test_btn = egui::Button::new(
                            egui::RichText::new("测试连接")
                                .size(theme::FS_ACTION)
                                .color(theme::SUB),
                        )
                        .fill(theme::FILL)
                        .stroke(egui::Stroke::NONE)
                        .corner_radius(6.0);
                        if ui
                            .add(test_btn)
                            .on_hover_text("测试当前服务商接口是否联通")
                            .clicked()
                        {
                            let p_name = lock.settings_provider.clone();
                            let p_cfg = ProviderConfig {
                                name: p_name.clone(),
                                provider_type: if p_name == "microsoft" {
                                    "microsoft".into()
                                } else {
                                    "openai_compatible".into()
                                },
                                base_url: lock.settings_base_url.clone(),
                                api_key: lock.settings_api_key.clone(),
                                model: lock.settings_model.clone(),
                                timeout_seconds: 10.0,
                                system_prompt: "You are a professional translator.".into(),
                                stream: lock.settings_stream,
                            };
                            lock.test_feedback = Some((true, "正在连接测试中...".into()));
                            if let Some(ref tx) = lock.tx_command {
                                let _ = tx.send(GuiCommand::TestProvider {
                                    provider_name: p_name,
                                    provider_config: p_cfg,
                                });
                            }
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let save_btn = egui::Button::new(
                                egui::RichText::new("保存")
                                    .size(theme::FS_ACTION)
                                    .color(egui::Color32::WHITE),
                            )
                            .fill(theme::INK)
                            .stroke(egui::Stroke::NONE)
                            .corner_radius(6.0);
                            if ui.add(save_btn).clicked() {
                                let new_hotkey = lock.settings_hotkey.trim().to_lowercase();
                                if let Err(error) =
                                    crate::selection::hotkey::validate_hotkey(&new_hotkey)
                                {
                                    lock.hotkey_feedback = Some((false, error));
                                    lock.test_feedback = None;
                                    return;
                                }
                                let p_name = lock.settings_provider.clone();
                                let mut p_cfg =
                                    config.providers.get(&p_name).cloned().unwrap_or_default();
                                p_cfg.api_key = lock.settings_api_key.clone();
                                p_cfg.base_url = lock.settings_base_url.clone();
                                p_cfg.model = lock.settings_model.clone();
                                p_cfg.stream = lock.settings_stream;
                                config.providers.insert(p_name, p_cfg);

                                // 同步更新快捷键配置
                                if new_hotkey != config.selection.hotkey {
                                    config.selection.hotkey = new_hotkey.clone();
                                    lock.update_hotkey(&new_hotkey);
                                }

                                match config.save() {
                                    Ok(()) => {
                                        if let Some(ref tx) = lock.tx_command {
                                            let _ =
                                                tx.send(GuiCommand::SaveConfig(config.clone()));
                                        }
                                        lock.test_feedback = Some((true, "配置保存成功".into()));
                                    }
                                    Err(error) => {
                                        lock.test_feedback =
                                            Some((false, format!("配置保存失败：{error}")));
                                    }
                                }
                            }
                        });
                    });

                    if let Some((ok, ref msg)) = lock.test_feedback {
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            status_dot(ui, if ok { theme::OK } else { theme::ERR });
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(msg)
                                        .size(theme::FS_ACTION)
                                        .color(if ok { theme::SUB } else { theme::ERR }),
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
        for label in ["设置", "返回", "微软翻译"] {
            let text = texts(&output);
            assert!(
                text.iter()
                    .any(|(value, rect)| value == label && bounds.contains_rect(*rect)),
                "missing visible {label}"
            );
        }
        output.drop_without_applying_deltas();
    }
}
