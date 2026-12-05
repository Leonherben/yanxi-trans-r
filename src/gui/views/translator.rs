use std::time::Duration;

use eframe::egui;

use crate::config::AppConfig;
use crate::gui::state::{GuiCommand, SharedPopupState, TranslationStatus};
use crate::gui::views::{
    footer_row, footer_star_button, markdown::build_markdown_layout_job, pane_footer_rect,
    record_control, status_dot, text_button, theme::ThemePalette,
};
use crate::models::PromptPreset;
use crate::translator::provider_supports_llm_presets;
use crate::tts::{TtsVoice, detect_tts_voice};

pub(crate) fn render_translator_view(
    ui: &mut egui::Ui,
    lock: &mut SharedPopupState,
    config: &mut AppConfig,
    is_resizing_splitter: &mut bool,
    palette: &ThemePalette,
) -> bool {
    let mut trigger_retranslate = false;
    let status = lock.status.clone();
    let is_copied = lock
        .copy_feedback_time
        .map(|t| t.elapsed() < Duration::from_millis(1500))
        .unwrap_or(false);
    if is_copied {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }

    // Reserve bounded pane rectangles; long text scrolls inside them.
    let (content, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
    let splitter_h = 8.0;
    let cards_h = (content.height() - splitter_h).max(0.0);
    let ratio = lock.splitter_ratio.clamp(0.2, 0.8);
    let source_h = if lock.only_translation {
        28.0
    } else {
        (cards_h * ratio).clamp(56.0, (cards_h - 56.0).max(56.0))
    };
    let source_rect =
        egui::Rect::from_min_size(content.min, egui::vec2(content.width(), source_h));
    let splitter_rect = egui::Rect::from_min_size(
        egui::pos2(content.left(), source_rect.bottom()),
        egui::vec2(content.width(), splitter_h),
    );
    let translation_rect = egui::Rect::from_min_max(
        egui::pos2(content.left(), splitter_rect.bottom()),
        content.max,
    );

    ui.scope_builder(
        egui::UiBuilder::new().max_rect(source_rect.shrink2(egui::vec2(12.0, 2.0))),
        |ui| {
            let footer_rect = pane_footer_rect(ui.max_rect());
            if !lock.only_translation {
                let edit_h = (footer_rect.top() - ui.max_rect().top() - 4.0).max(0.0);
                let response = egui::ScrollArea::vertical()
                    .id_salt("source_content_scroll")
                    .min_scrolled_height(0.0)
                    .auto_shrink([false, false])
                    .max_height(edit_h)
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut lock.edit_text)
                                .hint_text("输入或划选文本，按回车翻译")
                                .desired_width(f32::INFINITY)
                                .desired_rows(1)
                                .font(egui::FontId::proportional((palette.fs_body + 0.5).min(17.0)))
                                .text_color(palette.ink)
                                .frame(egui::Frame::NONE),
                        )
                    })
                    .inner;
                if lock.focus_source_requested {
                    lock.focus_source_requested = false;
                    response.request_focus();
                }
                if response.has_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift)
                {
                    trigger_retranslate = true;
                }
            }
            footer_row(ui, footer_rect, "source_footer", |ui| {
                if text_button(
                    ui,
                    if lock.only_translation {
                        "展开原文"
                    } else {
                        "收起原文"
                    },
                    false,
                    palette,
                )
                .clicked()
                {
                    lock.only_translation = !lock.only_translation;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if text_button(ui, "翻译", true, palette).clicked() {
                        trigger_retranslate = true;
                    }
                    if text_button(ui, "复制", false, palette)
                        .on_hover_text("复制原文")
                        .clicked()
                    {
                        if let Ok(mut clipboard) = arboard::Clipboard::new() {
                            let _ = clipboard.set_text(&lock.edit_text);
                        }
                    }
                    if !lock.only_translation {
                        if text_button(ui, "清空", false, palette).clicked() {
                            lock.edit_text.clear();
                            lock.fallback_notice = None;
                            lock.status = TranslationStatus::Idle;
                        }
                        render_tts_buttons(
                            ui,
                            lock,
                            &lock.edit_text,
                            Some(&lock.source_lang),
                            "朗读原文",
                            palette,
                        );
                    }
                });
            });
        },
    );

    let splitter_resp = ui.interact(
        splitter_rect,
        ui.id().with("pane_splitter"),
        egui::Sense::drag(),
    );
    if splitter_resp.hovered() || *is_resizing_splitter {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    if splitter_resp.drag_started() {
        *is_resizing_splitter = true;
    }
    if *is_resizing_splitter {
        if ui.input(|i| i.pointer.any_down()) {
            lock.only_translation = false;
            lock.splitter_ratio =
                (lock.splitter_ratio + ui.input(|i| i.pointer.delta().y) / cards_h.max(1.0))
                    .clamp(0.2, 0.8);
            config.ui.splitter_ratio = lock.splitter_ratio;
        } else {
            *is_resizing_splitter = false;
            let _ = config.save();
        }
    }
    if splitter_resp.double_clicked() {
        lock.splitter_ratio = crate::config::UIConfig::default().splitter_ratio;
        config.ui.splitter_ratio = lock.splitter_ratio;
        let _ = config.save();
    }
    ui.painter().hline(
        (content.left() + 12.0)..=(content.right() - 12.0),
        splitter_rect.center().y,
        egui::Stroke::new(1.0, palette.line),
    );
    ui.painter().rect_filled(
        egui::Rect::from_center_size(splitter_rect.center(), egui::vec2(30.0, 3.0)),
        2.0,
        palette.line_strong,
    );

    let mut retry_with_microsoft: Option<String> = None;
    let fallback_notice = lock.fallback_notice.clone();

    ui.scope_builder(
        egui::UiBuilder::new().max_rect(translation_rect.shrink2(egui::vec2(12.0, 2.0))),
        |ui| {
            let footer_rect = pane_footer_rect(ui.max_rect());
            ui.horizontal(|ui| {
                ui.set_height(20.0);
                ui.spacing_mut().item_spacing.x = 4.0;
                let supports_llm =
                    provider_supports_llm_presets(&config.providers, &lock.active_provider);
                let configured_llm =
                    crate::translator::find_configured_llm_provider(&config.providers);
                for (idx, preset) in PromptPreset::ALL.into_iter().enumerate() {
                    let active = lock.active_preset == preset;
                    let resp = preset_pill(ui, preset, active, true, palette);
                    let shortcut_num = idx + 1;
                    let desc = match preset {
                        PromptPreset::Translate => "标准翻译模式",
                        PromptPreset::Development => {
                            "开发文档/代码/报错翻译（保留标识符与工程术语）"
                        }
                        PromptPreset::Academic => "学术论文翻译（保留专有名词与严谨句式）",
                        PromptPreset::Polish => "母语级地道润色改写",
                        PromptPreset::Explain => "词典式结构化释义、用法与例句",
                    };
                    let tip = if preset.requires_llm() && !supports_llm {
                        if let Some(ref llm_id) = configured_llm {
                            format!(
                                "{desc} (Alt+{shortcut_num}，将自动调用已配置的 {})",
                                crate::config::provider_display_name(llm_id)
                            )
                        } else {
                            format!(
                                "{desc} (Alt+{shortcut_num}；配置大模型 Key 后效果更佳)"
                            )
                        }
                    } else {
                        format!("{desc} (Alt+{shortcut_num})")
                    };
                    if resp.on_hover_text(tip).clicked() && lock.active_preset != preset {
                        lock.active_preset = preset;
                        if !lock.edit_text.trim().is_empty() {
                            trigger_retranslate = true;
                        }
                    }
                }
            });
            ui.add_space(2.0);
            let scroll_h = (footer_rect.top() - ui.cursor().top() - 2.0).max(0.0);
            egui::ScrollArea::vertical()
                .id_salt("translation_content_scroll")
                // The default minimum scroll height exceeds a compact pane's
                // text budget; honor the explicit footer reservation instead.
                .min_scrolled_height(0.0)
                .auto_shrink([false, false])
                .max_height(scroll_h)
                .show(ui, |ui| match &status {
                    TranslationStatus::Idle => {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("划选文本，或输入后回车翻译")
                                    .size(palette.fs_body)
                                    .color(palette.faint),
                            )
                            .wrap(),
                        );
                    }
                    TranslationStatus::Loading { .. } => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.colored_label(palette.sub, "正在翻译…");
                        });
                        ui.ctx().request_repaint_after(Duration::from_millis(80));
                    }
                    TranslationStatus::Streaming { partial_text, .. } => {
                        if !partial_text.is_empty() {
                            let job = build_markdown_layout_job(partial_text, palette);
                            ui.add(egui::Label::new(job).selectable(true).wrap());
                        }
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.colored_label(palette.sub, "生成中…");
                        });
                        ui.ctx().request_repaint_after(Duration::from_millis(80));
                    }
                    TranslationStatus::Success(result) => {
                        if let Some(ref notice) = fallback_notice {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(notice)
                                        .size(palette.fs_action)
                                        .color(palette.ok),
                                )
                                .wrap(),
                            );
                        }
                        if result.provider == "dictionary" {
                            if let Some(phonetic) = &result.phonetic {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(phonetic)
                                            .size(palette.fs_action)
                                            .color(palette.sub),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(2.0);
                            }
                            let job = build_markdown_layout_job(&result.translated_text, palette);
                            ui.add(egui::Label::new(job).selectable(true).wrap());
                        } else {
                            let job = build_markdown_layout_job(&result.translated_text, palette);
                            ui.add(egui::Label::new(job).selectable(true).wrap());
                            if let Some(phonetic) = &result.phonetic {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(phonetic)
                                            .size(palette.fs_action)
                                            .color(palette.sub),
                                    )
                                    .wrap(),
                                );
                            }
                        }
                    }
                    TranslationStatus::Error {
                        original_text,
                        message,
                    } => {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("翻译异常：{message}"))
                                    .size(palette.fs_body)
                                    .color(palette.err),
                            )
                            .wrap(),
                        );
                        ui.horizontal(|ui| {
                            if text_button(ui, "重试", true, palette).clicked() {
                                trigger_retranslate = true;
                            }
                            if lock.active_provider != "microsoft" && !lock.active_preset.requires_llm() {
                                let retry_src = if !lock.edit_text.trim().is_empty() {
                                    lock.edit_text.clone()
                                } else {
                                    original_text.clone()
                                };
                                if !retry_src.trim().is_empty()
                                    && text_button(ui, "用微软翻译重试", false, palette).clicked()
                                {
                                    retry_with_microsoft = Some(retry_src);
                                }
                            }
                        });
                    }
                });
            footer_row(ui, footer_rect, "translation_footer", |ui| {
                let (label_text, dot_color, text_color) = match &status {
                    TranslationStatus::Success(result) if result.from_cache => {
                        ("缓存".into(), Some(palette.ok), palette.ok)
                    }
                    TranslationStatus::Success(result) => (
                        format!("{:.0} ms", result.latency_ms),
                        Some(palette.ok),
                        palette.sub,
                    ),
                    TranslationStatus::Loading { .. } => {
                        ("翻译中".into(), Some(palette.active), palette.active)
                    }
                    TranslationStatus::Streaming { .. } => {
                        ("生成中".into(), Some(palette.active), palette.active)
                    }
                    TranslationStatus::Error { .. } => {
                        ("失败".into(), Some(palette.err), palette.err)
                    }
                    TranslationStatus::Idle => ("就绪".into(), None, palette.faint),
                };
                let badge = egui::Frame::new()
                    .fill(palette.fill)
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(6, 2))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if let Some(color) = dot_color {
                                status_dot(ui, color);
                            }
                            ui.label(
                                egui::RichText::new(label_text)
                                    .size(palette.fs_action)
                                    .color(text_color),
                            );
                        });
                    });
                record_control(ui, "translation_status", badge.response.rect);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if text_button(
                        ui,
                        if is_copied { "已复制" } else { "复制译文" },
                        true,
                        palette,
                    )
                    .clicked()
                    {
                        let text = match &status {
                            TranslationStatus::Success(result) => result.translated_text.clone(),
                            TranslationStatus::Streaming { partial_text, .. } => {
                                partial_text.clone()
                            }
                            _ => lock.edit_text.clone(),
                        };
                        if !text.is_empty() {
                            if let Ok(mut clipboard) = arboard::Clipboard::new() {
                                if clipboard.set_text(text).is_ok() {
                                    lock.copy_feedback_time = Some(std::time::Instant::now());
                                }
                            }
                        }
                    }
                    if let TranslationStatus::Success(result) = &status {
                        if let Some(hash_key) = lock.current_hash_key.clone() {
                            if footer_star_button(ui, lock.current_is_favorite, palette).clicked() {
                                if let Some(ref tx) = lock.tx_command {
                                    let _ = tx.send(GuiCommand::ToggleFavorite { hash_key });
                                }
                            }
                        }
                        render_tts_buttons(
                            ui,
                            lock,
                            &result.translated_text,
                            Some(&result.target_lang),
                            "朗读译文",
                            palette,
                        );
                    }
                });
            });
        },
    );

    if let Some(src) = retry_with_microsoft {
        lock.trigger_translate_with_provider(&src, "microsoft");
        return false;
    }

    trigger_retranslate
}

fn render_tts_buttons(
    ui: &mut egui::Ui,
    lock: &SharedPopupState,
    text: &str,
    lang_hint: Option<&str>,
    hover_prefix: &str,
    palette: &ThemePalette,
) {
    if !text.chars().any(char::is_alphanumeric) {
        return;
    }
    match detect_tts_voice(text, lang_hint) {
        TtsVoice::EnUs | TtsVoice::EnUk => {
            if text_button(ui, "US", false, palette)
                .on_hover_text(format!("{hover_prefix}（美音）"))
                .clicked()
            {
                lock.play_tts_voice(text, TtsVoice::EnUs);
            }
            if text_button(ui, "UK", false, palette)
                .on_hover_text(format!("{hover_prefix}（英音）"))
                .clicked()
            {
                lock.play_tts_voice(text, TtsVoice::EnUk);
            }
        }
        voice => {
            if text_button(ui, "朗读", false, palette)
                .on_hover_text(hover_prefix)
                .clicked()
            {
                lock.play_tts_voice(text, voice);
            }
        }
    }
}

fn preset_pill(
    ui: &mut egui::Ui,
    preset: PromptPreset,
    active: bool,
    enabled: bool,
    palette: &ThemePalette,
) -> egui::Response {
    let color = if !enabled {
        palette.faint
    } else if active {
        palette.active
    } else {
        palette.sub
    };
    let galley = ui.painter().layout_no_wrap(
        preset.label().to_owned(),
        egui::FontId::proportional((palette.fs_action - 0.5).max(10.0)),
        color,
    );
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(galley.size().x + 12.0, 18.0), sense);
    record_control(ui, &format!("preset_{}", preset.as_key()), rect);
    if ui.is_rect_visible(rect) {
        if active && enabled {
            ui.painter().rect_filled(rect, 5.0, palette.active_fill);
        } else if enabled && resp.hovered() {
            ui.painter().rect_filled(rect, 5.0, palette.fill);
        }
        ui.painter()
            .galley(rect.center() - galley.size() * 0.5, galley, color);
    }
    resp
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use eframe::egui;

    use crate::config::AppConfig;
    use crate::gui::state::{ActiveView, GuiCommand, SharedPopupState, TranslationStatus};
    use crate::gui::views::test_support::{
        click_control, control_rect, interaction_frame, interactive_app, render, texts,
    };
    use crate::gui::views::{FOOTER_HEIGHT, HEADER_HEIGHT, theme};
    use crate::models::TranslationResult;

    #[test]
    fn pointer_click_swap_in_auto_mode_reverses_result_and_sends_one_translation() {
        let config = AppConfig::default();
        let mut state = SharedPopupState::new(&config);
        state.edit_text = "Hello world".into();
        state.status = TranslationStatus::Success(TranslationResult {
            translated_text: "你好，世界".into(),
            detected_lang: Some("en".into()),
            ..TranslationResult::error("Hello world", "unused", "microsoft")
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        let (mut app, ctx) = interactive_app(config, state);
        click_control(&mut app, &ctx, "swap");
        {
            let state = app.state_arc_for_test().lock().unwrap();
            assert_eq!((&*state.source_lang, &*state.target_lang), ("zh-CN", "en"));
            assert_eq!(state.edit_text, "你好，世界");
            assert!(
                matches!(&state.status, TranslationStatus::Loading { original_text } if original_text == "你好，世界")
            );
        }
        assert_eq!(
            (
                &*app.config_for_test().source_lang,
                &*app.config_for_test().target_lang
            ),
            ("zh-CN", "en")
        );
        let mut saves = 0;
        let mut translations = 0;
        while let Ok(command) = rx.try_recv() {
            match command {
                GuiCommand::SaveConfig(config) => {
                    saves += 1;
                    assert_eq!(
                        (config.source_lang.as_str(), config.target_lang.as_str()),
                        ("zh-CN", "en")
                    );
                }
                GuiCommand::Translate {
                    text,
                    source_lang,
                    target_lang,
                    ..
                } => {
                    translations += 1;
                    assert_eq!(
                        (text.as_str(), source_lang.as_str(), target_lang.as_str()),
                        ("你好，世界", "zh-CN", "en")
                    );
                }
                other => panic!("unexpected command: {other:?}"),
            }
        }
        assert_eq!((saves, translations), (1, 1));
    }

    #[test]
    fn pointer_click_swap_with_empty_auto_input_changes_direction_without_translation() {
        let config = AppConfig::default();
        let mut state = SharedPopupState::new(&config);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        let (mut app, ctx) = interactive_app(config, state);
        click_control(&mut app, &ctx, "swap");
        let state = app.state_arc_for_test().lock().unwrap();
        assert_eq!((&*state.source_lang, &*state.target_lang), ("zh-CN", "en"));
        assert_eq!(state.status, TranslationStatus::Idle);
        assert!(matches!(rx.try_recv(), Ok(GuiCommand::SaveConfig(_))));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn pointer_click_pin_twice_restores_state_and_preserves_geometry_across_hide() {
        let config = AppConfig::default();
        let mut state = SharedPopupState::new(&config);
        state.window_pos = Some((321.0, 187.0));
        state.window_size = (760.0, 560.0);
        let (mut app, ctx) = interactive_app(config, state);
        click_control(&mut app, &ctx, "pin");
        assert!(app.state_arc_for_test().lock().unwrap().is_pinned);
        let output = interaction_frame(&mut app, &ctx, vec![]);
        let pin = control_rect(&ctx, "pin");
        let expected_fill =
            theme::ThemePalette::for_font_size(ctx.theme() == egui::Theme::Dark, 16.0).active_fill;
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Rect(rect) if rect.rect == pin && rect.fill == expected_fill)));
        output.drop_without_applying_deltas();
        {
            let state_arc = app.state_arc_for_test();
            let mut state = state_arc.lock().unwrap();
            state.should_update_pos = true;
            state.is_visible = false;
        }
        interaction_frame(&mut app, &ctx, vec![]).drop_without_applying_deltas();
        app.state_arc_for_test().lock().unwrap().is_visible = true;
        interaction_frame(&mut app, &ctx, vec![]).drop_without_applying_deltas();
        {
            let state_arc = app.state_arc_for_test();
            let state = state_arc.lock().unwrap();
            assert!(state.is_pinned);
            assert!(!state.should_update_pos);
            assert_eq!(state.window_pos, Some((321.0, 187.0)));
            assert_eq!(state.window_size, (760.0, 560.0));
        }
        click_control(&mut app, &ctx, "pin");
        let state_arc = app.state_arc_for_test();
        let state = state_arc.lock().unwrap();
        assert!(!state.is_pinned);
        assert!(!state.should_update_pos);
        assert_eq!(state.window_pos, Some((321.0, 187.0)));
        assert_eq!(state.window_size, (760.0, 560.0));
    }

    #[test]
    fn pin_toggles_window_level_saves_config_and_guards_focus_loss() {
        let config = AppConfig::default();
        let mut state = SharedPopupState::new(&config);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        state.window_pos = Some((240.0, 180.0));
        state.window_size = (520.0, 340.0);
        let (mut app, ctx) = interactive_app(config, state);

        // Pinning emits AlwaysOnTop and saves pinned config + geometry on the click frame.
        let pin_pos = control_rect(&ctx, "pin").center();
        interaction_frame(
            &mut app,
            &ctx,
            vec![
                egui::Event::PointerMoved(pin_pos),
                egui::Event::PointerButton {
                    pos: pin_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        )
        .drop_without_applying_deltas();
        let out = interaction_frame(
            &mut app,
            &ctx,
            vec![
                egui::Event::PointerMoved(pin_pos),
                egui::Event::PointerButton {
                    pos: pin_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let commands = &out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .unwrap()
            .commands;
        assert!(commands.contains(&egui::ViewportCommand::WindowLevel(
            egui::WindowLevel::AlwaysOnTop
        )));
        out.drop_without_applying_deltas();
        assert!(matches!(
            rx.try_recv(),
            Ok(GuiCommand::SaveConfig(cfg))
                if cfg.ui.pinned
                    && cfg.ui.pinned_pos == Some((240.0, 180.0))
                    && cfg.ui.pinned_size == Some((520.0, 340.0))
        ));

        // Simulate past grace period and focus loss while pinned -> stays visible.
        app.state_arc_for_test().lock().unwrap().last_shown_at =
            Some(std::time::Instant::now() - Duration::from_millis(500));
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(380.0, 280.0),
                )),
                focused: false,
                ..Default::default()
            },
            |ui| app.render_for_test(ui),
        )
        .drop_without_applying_deltas();
        assert!(app.state_arc_for_test().lock().unwrap().is_visible);

        // Unpin emits Normal window level, saves pinned=false, and focus loss hides.
        let pin_pos = control_rect(&ctx, "pin").center();
        interaction_frame(
            &mut app,
            &ctx,
            vec![
                egui::Event::PointerMoved(pin_pos),
                egui::Event::PointerButton {
                    pos: pin_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        )
        .drop_without_applying_deltas();
        let out = interaction_frame(
            &mut app,
            &ctx,
            vec![
                egui::Event::PointerMoved(pin_pos),
                egui::Event::PointerButton {
                    pos: pin_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let commands = &out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .unwrap()
            .commands;
        assert!(commands.contains(&egui::ViewportCommand::WindowLevel(
            egui::WindowLevel::Normal
        )));
        out.drop_without_applying_deltas();
        assert!(matches!(
            rx.try_recv(),
            Ok(GuiCommand::SaveConfig(cfg)) if !cfg.ui.pinned
        ));

        app.state_arc_for_test().lock().unwrap().last_shown_at =
            Some(std::time::Instant::now() - Duration::from_millis(500));
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(380.0, 280.0),
                )),
                focused: false,
                ..Default::default()
            },
            |ui| app.render_for_test(ui),
        )
        .drop_without_applying_deltas();
        assert!(!app.state_arc_for_test().lock().unwrap().is_visible);
    }

    #[test]
    fn header_and_footer_controls_share_vertical_centers() {
        let config = AppConfig::default();
        let mut state = SharedPopupState::new(&config);
        state.edit_text = "Hello world".into();
        state.status = TranslationStatus::Success(TranslationResult {
            translated_text: "Translated example".into(),
            ..TranslationResult::error("Hello world", "unused", "microsoft")
        });
        let (mut app, ctx) = interactive_app(config, state);
        let output = interaction_frame(&mut app, &ctx, vec![]);
        let header_y = control_rect(&ctx, "source").center().y;
        for name in [
            "source", "swap", "target", "pin", "history", "settings", "close", "drag",
        ] {
            let rect = control_rect(&ctx, name);
            assert!(
                (rect.height() - HEADER_HEIGHT).abs() < 0.1,
                "{name}: {rect:?}"
            );
            assert!((rect.center().y - header_y).abs() < 0.1, "{name}: {rect:?}");
        }
        let drag = control_rect(&ctx, "drag");
        assert!(drag.width() >= 24.0);
        for name in ["source", "swap", "target", "pin", "history", "settings", "close"] {
            assert!(
                !drag.intersects(control_rect(&ctx, name)),
                "drag overlaps {name}"
            );
        }
        for (row, names) in [
            ("source_footer", vec!["收起原文", "清空", "复制", "翻译"]),
            (
                "translation_footer",
                vec!["translation_status", "复制译文", "UK", "US"],
            ),
        ] {
            let row_rect = control_rect(&ctx, row);
            assert!((row_rect.height() - FOOTER_HEIGHT).abs() < 0.1);
            for name in names {
                let rect = control_rect(&ctx, name);
                assert!(
                    (rect.center().y - row_rect.center().y).abs() < 0.1,
                    "{row}/{name}: {rect:?}, row={row_rect:?}"
                );
            }
        }
        let text = texts(&output);
        let source_footer_rect = control_rect(&ctx, "source_footer");
        let preset_translate_rect = control_rect(&ctx, "preset_translate");
        for (label, rect) in &text {
            let expected_y = match label.as_str() {
                "自动" | "中" => Some(header_y),
                "收起原文" | "清空" | "复制" => Some(source_footer_rect.center().y),
                "翻译" => {
                    if preset_translate_rect.intersects(*rect) {
                        Some(preset_translate_rect.center().y)
                    } else {
                        Some(source_footer_rect.center().y)
                    }
                }
                "复制译文" | "0 ms" => {
                    Some(control_rect(&ctx, "translation_footer").center().y)
                }
                _ => None,
            };
            if let Some(y) = expected_y {
                assert!(
                    (rect.center().y - y).abs() < 0.6,
                    "text {label}: {rect:?}, center={y}"
                );
            }
        }
        output.drop_without_applying_deltas();
    }

    #[test]
    fn compact_main_controls_fit_with_long_content_and_no_provider_switch() {
        for size in [egui::vec2(380.0, 220.0), egui::vec2(500.0, 320.0)] {
            for ratio in [0.2, 0.33, 0.45, 0.8] {
                for collapsed in [false, true] {
                    let status = TranslationStatus::Success(TranslationResult {
                        translated_text: "Long translated text requiring scrolling. ".repeat(100),
                        provider: "PROVIDER_MUST_STAY_IN_SETTINGS".into(),
                        ..TranslationResult::error("source", "unused", "microsoft")
                    });
                    let (output, used) =
                        render(size, status, ActiveView::Translator, ratio, collapsed);
                    let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, size).expand(0.5);
                    assert!(
                        bounds.contains_rect(used),
                        "{size:?} ratio={ratio} collapsed={collapsed}: {used:?}"
                    );
                    let text = texts(&output);
                    for label in ["翻译", "复制", "复制译文", "US", "UK", "0 ms"] {
                        let matches: Vec<_> =
                            text.iter().filter(|(value, _)| value == label).collect();
                        assert!(!matches.is_empty(), "missing {label}");
                        for (_, rect) in matches {
                            assert!(bounds.contains_rect(*rect), "{label}: {rect:?}");
                        }
                    }
                    for provider in [
                        "微软翻译",
                        "DeepSeek",
                        "OpenAI",
                        "智谱GLM",
                        "本地Ollama",
                        "PROVIDER_MUST_STAY_IN_SETTINGS",
                    ] {
                        assert!(
                            !text.iter().any(|(value, _)| value.contains(provider)),
                            "main UI exposed {provider}"
                        );
                    }
                    output.drop_without_applying_deltas();
                }
            }
        }
    }

    #[test]
    fn long_error_text_does_not_push_footer_outside_window() {
        let size = egui::vec2(380.0, 220.0);
        let (output, used) = render(
            size,
            TranslationStatus::Error {
                original_text: "source".into(),
                message: "Long error message ".repeat(200),
            },
            ActiveView::Translator,
            0.33,
            false,
        );
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, size).expand(0.5);
        assert!(bounds.contains_rect(used), "{used:?}");
        assert!(
            texts(&output)
                .iter()
                .any(|(value, rect)| value == "复制译文" && bounds.contains_rect(*rect))
        );
        output.drop_without_applying_deltas();
    }

    #[test]
    fn preset_pills_allow_switching_all_scenarios_including_development() {
        use crate::models::PromptPreset;

        let mut config = AppConfig::default();
        let mut ms_state = SharedPopupState::new(&config);
        ms_state.edit_text = "attention mechanism".into();
        let (tx_ms, mut rx_ms) = tokio::sync::mpsc::unbounded_channel();
        ms_state.tx_command = Some(tx_ms);
        let (mut ms_app, ms_ctx) = interactive_app(config.clone(), ms_state);
        click_control(&mut ms_app, &ms_ctx, "preset_development");
        assert_eq!(
            ms_app.state_arc_for_test().lock().unwrap().active_preset,
            PromptPreset::Development
        );
        assert!(matches!(
            rx_ms.try_recv().unwrap(),
            GuiCommand::Translate {
                preset: PromptPreset::Development,
                ..
            }
        ));

        config.active_provider = "deepseek".into();
        let mut llm_state = SharedPopupState::new(&config);
        llm_state.edit_text = "attention mechanism".into();
        let (tx_llm, mut rx_llm) = tokio::sync::mpsc::unbounded_channel();
        llm_state.tx_command = Some(tx_llm);
        let (mut llm_app, llm_ctx) = interactive_app(config, llm_state);
        click_control(&mut llm_app, &llm_ctx, "preset_academic");
        assert_eq!(
            llm_app.state_arc_for_test().lock().unwrap().active_preset,
            PromptPreset::Academic
        );
        assert!(matches!(
            rx_llm.try_recv().unwrap(),
            GuiCommand::Translate {
                preset: PromptPreset::Academic,
                provider,
                ..
            } if provider == "deepseek"
        ));
    }

    #[test]
    fn multilingual_tts_renders_langdu_button_and_dispatches_detected_voice() {
        use crate::tts::TtsVoice;

        let config = AppConfig::default();
        let mut state = SharedPopupState::new(&config);
        state.edit_text = "東京タワー".into();
        state.source_lang = "ja".into();
        state.target_lang = "zh-CN".into();
        state.status = TranslationStatus::Success(TranslationResult {
            original_text: "東京タワー".into(),
            translated_text: "东京塔".into(),
            source_lang: "ja".into(),
            target_lang: "zh-CN".into(),
            phonetic: Some("/test/".into()),
            ..TranslationResult::error("東京タワー", "unused", "microsoft")
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        let (mut app, ctx) = interactive_app(config, state);
        click_control(&mut app, &ctx, "朗读");
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::PlayTts {
                voice: TtsVoice::Ja | TtsVoice::ZhCn,
                ..
            }
        ));
    }

    #[test]
    fn keyboard_shortcuts_switch_views_presets_and_escape_cleanly() {
        use crate::models::PromptPreset;

        let config = AppConfig {
            active_provider: "anthropic".into(),
            ..AppConfig::default()
        };
        let mut state = SharedPopupState::new(&config);
        state.edit_text = "neural scaling".into();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        let (mut app, ctx) = interactive_app(config, state);

        // Alt+2 switches to Development and triggers translation.
        interaction_frame(
            &mut app,
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::Num2,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::ALT,
            }],
        )
        .drop_without_applying_deltas();
        assert_eq!(
            app.state_arc_for_test().lock().unwrap().active_preset,
            PromptPreset::Development
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::Translate {
                preset: PromptPreset::Development,
                provider,
                ..
            } if provider == "anthropic"
        ));

        // Ctrl+H opens History view, first Esc returns to Translator, second Esc hides popup.
        interaction_frame(
            &mut app,
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::H,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            }],
        )
        .drop_without_applying_deltas();
        assert_eq!(
            app.state_arc_for_test().lock().unwrap().active_view,
            ActiveView::History
        );

        interaction_frame(
            &mut app,
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        )
        .drop_without_applying_deltas();
        {
            let locked = app.state_arc_for_test().lock().unwrap();
            assert_eq!(locked.active_view, ActiveView::Translator);
            assert!(locked.is_visible);
        }

        interaction_frame(
            &mut app,
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        )
        .drop_without_applying_deltas();
        assert!(!app.state_arc_for_test().lock().unwrap().is_visible);
    }
}
