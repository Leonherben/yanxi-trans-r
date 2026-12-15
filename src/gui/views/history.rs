use eframe::egui;

use crate::cache::HistoryEntry;
use crate::export::ExportFormat;
use crate::gui::state::{ActiveView, GuiCommand, SharedPopupState};
use crate::gui::views::{Icon, paint_icon, provider_badge, text_button, theme::ThemePalette};

pub(crate) fn render_history_view(
    ui: &mut egui::Ui,
    lock: &mut SharedPopupState,
    palette: &ThemePalette,
) {
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: 12,
            right: 12,
            top: 10,
            bottom: 10,
        })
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
                ui.spacing_mut().item_spacing.x = 4.0;
                if filter_pill(ui, "全部", !lock.history.only_favorites, palette).clicked()
                    && lock.history.only_favorites
                {
                    lock.history.only_favorites = false;
                    lock.history.confirm_clear = false;
                    lock.request_history_load();
                }
                if filter_pill(ui, "收藏", lock.history.only_favorites, palette).clicked()
                    && !lock.history.only_favorites
                {
                    lock.history.only_favorites = true;
                    lock.history.confirm_clear = false;
                    lock.request_history_load();
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if text_button(ui, "返回", false, palette).clicked() {
                        lock.active_view = ActiveView::Translator;
                        lock.history.confirm_clear = false;
                        lock.history.export_feedback = None;
                    }
                    if lock.history.confirm_clear {
                        if text_button(ui, "取消", false, palette).clicked() {
                            lock.history.confirm_clear = false;
                        }
                        if text_button(ui, "确认清空非收藏", true, palette).clicked() {
                            lock.history.confirm_clear = false;
                            if let Some(ref tx) = lock.tx_command {
                                let _ = tx.send(GuiCommand::ClearHistory {
                                    keep_favorites: true,
                                });
                            }
                        }
                    } else if text_button(ui, "清空", false, palette)
                        .on_hover_text("清空未收藏的历史记录")
                        .clicked()
                    {
                        lock.history.confirm_clear = true;
                    }
                });
            });

            let search_resp = ui.add(
                egui::TextEdit::singleline(&mut lock.history.query)
                    .hint_text("搜索历史原文或译文…")
                    .font(egui::FontId::proportional(palette.fs_action))
                    .desired_width(f32::INFINITY),
            );
            if search_resp.changed() {
                lock.history.confirm_clear = false;
                lock.request_history_load();
            }

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if text_button(ui, "导出MD", false, palette)
                    .on_hover_text("导出全部收藏为 Markdown 笔记")
                    .clicked()
                {
                    if let Some(ref tx) = lock.tx_command {
                        let _ = tx.send(GuiCommand::ExportFavorites {
                            format: ExportFormat::Markdown,
                        });
                    }
                }
                if text_button(ui, "导出CSV", false, palette)
                    .on_hover_text("导出全部收藏为 Anki 兼容 CSV")
                    .clicked()
                {
                    if let Some(ref tx) = lock.tx_command {
                        let _ = tx.send(GuiCommand::ExportFavorites {
                            format: ExportFormat::Csv,
                        });
                    }
                }
                if text_button(ui, "复制MD", false, palette)
                    .on_hover_text("复制全部收藏 Markdown 到剪贴板")
                    .clicked()
                {
                    if let Some(ref tx) = lock.tx_command {
                        let _ = tx.send(GuiCommand::CopyFavoritesMarkdown);
                    }
                }
            });

            if let Some(fb) = lock.history.export_feedback.clone() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let msg_color = if fb.ok { palette.ok } else { palette.err };
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&fb.message)
                                .size(palette.fs_action)
                                .color(msg_color),
                        )
                        .truncate(),
                    );
                    if let Some(path) = fb.path {
                        if text_button(ui, "复制路径", false, palette).clicked() {
                            ui.ctx().copy_text(path);
                        }
                    }
                });
            }

            let entries = lock.history.entries.clone();
            let mut restore_entry: Option<HistoryEntry> = None;
            let mut toggle_fav_key: Option<String> = None;
            let mut delete_key: Option<String> = None;

            let list_h = ui.available_height().max(0.0);
            egui::ScrollArea::vertical()
                .id_salt("history_scroll")
                .min_scrolled_height(0.0)
                .auto_shrink([false, false])
                .max_height(list_h)
                .show(ui, |ui| {
                    if entries.is_empty() {
                        ui.add_space(12.0);
                        let empty_msg = if lock.history.only_favorites {
                            "暂无收藏记录"
                        } else if !lock.history.query.trim().is_empty() {
                            "未找到匹配的历史记录"
                        } else {
                            "暂无翻译历史"
                        };
                        ui.label(
                            egui::RichText::new(empty_msg)
                                .size(palette.fs_action)
                                .color(palette.faint),
                        );
                        return;
                    }

                    for entry in &entries {
                        let row_resp = egui::Frame::new()
                            .fill(palette.fill)
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.x = 2.0;
                                            if text_button(ui, "删除", false, palette).clicked() {
                                                delete_key = Some(entry.hash_key.clone());
                                            }
                                            if row_star_button(ui, entry.is_favorite, palette)
                                                .clicked()
                                            {
                                                toggle_fav_key = Some(entry.hash_key.clone());
                                            }

                                            let body_w = ui.available_width().max(40.0);
                                            let body = ui
                                                .allocate_ui_with_layout(
                                                    egui::vec2(body_w, 34.0),
                                                    egui::Layout::top_down(egui::Align::Min),
                                                    |ui| {
                                                        ui.spacing_mut().item_spacing.y = 1.0;
                                                        let orig = single_line_preview(
                                                            &entry.original_text,
                                                            42,
                                                        );
                                                        let trans = single_line_preview(
                                                            &entry.translated_text,
                                                            48,
                                                        );
                                                        ui.add(
                                                            egui::Label::new(
                                                                egui::RichText::new(orig)
                                                                    .size(palette.fs_action)
                                                                    .color(palette.ink),
                                                            )
                                                            .truncate(),
                                                        );
                                                        ui.add(
                                                            egui::Label::new(
                                                                egui::RichText::new(if entry.preset == crate::models::PromptPreset::Translate {
                                                                    format!(
                                                                        "{trans} · {}→{} · {}",
                                                                        entry.source_lang,
                                                                        entry.target_lang,
                                                                        provider_badge(&entry.provider)
                                                                    )
                                                                } else {
                                                                    format!(
                                                                        "{trans} · {}→{} · {} · [{}]",
                                                                        entry.source_lang,
                                                                        entry.target_lang,
                                                                        provider_badge(&entry.provider),
                                                                        entry.preset.label()
                                                                    )
                                                                })
                                                                .size(10.5)
                                                                .color(palette.sub),
                                                            )
                                                            .truncate(),
                                                        );
                                                    },
                                                )
                                                .response;
                                            let click_resp = ui.interact(
                                                body.rect,
                                                ui.id().with(("history_row", &entry.hash_key)),
                                                egui::Sense::click(),
                                            );
                                            if click_resp.clicked() {
                                                restore_entry = Some(entry.clone());
                                            }
                                        },
                                    );
                                });
                            });
                        let _ = row_resp;
                    }
                });

            if let Some(entry) = restore_entry {
                lock.restore_history_entry(&entry);
            } else if let Some(hash_key) = toggle_fav_key {
                if let Some(ref tx) = lock.tx_command {
                    let _ = tx.send(GuiCommand::ToggleFavorite { hash_key });
                }
            } else if let Some(hash_key) = delete_key {
                if let Some(ref tx) = lock.tx_command {
                    let _ = tx.send(GuiCommand::DeleteHistoryEntry { hash_key });
                }
            }
        });
}

fn filter_pill(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    palette: &ThemePalette,
) -> egui::Response {
    let color = if active { palette.active } else { palette.sub };
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        egui::FontId::proportional(palette.fs_action),
        color,
    );
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(galley.size().x + 14.0, 22.0), egui::Sense::click());
    crate::gui::views::record_control(ui, label, rect);
    if ui.is_rect_visible(rect) {
        if active {
            ui.painter().rect_filled(rect, 6.0, palette.active_fill);
        } else if resp.hovered() {
            ui.painter().rect_filled(rect, 6.0, palette.fill);
        }
        ui.painter()
            .galley(rect.center() - galley.size() * 0.5, galley, color);
    }
    resp
}

fn row_star_button(ui: &mut egui::Ui, is_favorite: bool, palette: &ThemePalette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        if is_favorite {
            ui.painter().rect_filled(rect, 5.0, palette.active_fill);
        } else if resp.hovered() {
            ui.painter().rect_filled(rect, 5.0, palette.line);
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
            egui::Rect::from_center_size(rect.center(), egui::vec2(13.0, 13.0)),
            Icon::Star,
            color,
            is_favorite,
        );
    }
    resp.on_hover_text(if is_favorite { "取消收藏" } else { "收藏" })
}

fn single_line_preview(text: &str, max_chars: usize) -> String {
    let single: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if single.chars().count() > max_chars {
        let head: String = single.chars().take(max_chars).collect();
        format!("{head}…")
    } else {
        single
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui;

    use crate::cache::HistoryEntry;
    use crate::config::AppConfig;
    use crate::gui::state::{ActiveView, GuiCommand, SharedPopupState, TranslationStatus};
    use crate::gui::views::test_support::{
        click_control, control_rect, interaction_frame, interactive_app, render, texts,
    };

    fn sample_entry() -> HistoryEntry {
        HistoryEntry {
            hash_key: "hk_test_1".into(),
            original_text: "hello world".into(),
            translated_text: "你好世界".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            provider: "microsoft".into(),
            preset: crate::models::PromptPreset::Translate,
            phonetic: None,
            detected_lang: Some("en".into()),
            latency_ms: 15.0,
            is_favorite: true,
            last_accessed_at: "2026-11-29 12:00:00".into(),
            access_count: 3,
        }
    }

    #[test]
    fn header_history_toggle_dispatches_load_history() {
        let config = AppConfig::default();
        let mut state = SharedPopupState::new(&config);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        let (mut app, ctx) = interactive_app(config, state);

        click_control(&mut app, &ctx, "history");
        assert_eq!(
            app.state_arc_for_test().lock().unwrap().active_view,
            ActiveView::History
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::LoadHistory {
                only_favorites: false,
                ..
            }
        ));

        click_control(&mut app, &ctx, "history");
        assert_eq!(
            app.state_arc_for_test().lock().unwrap().active_view,
            ActiveView::Translator
        );
    }

    #[test]
    fn clicking_history_entry_restores_without_network_and_clear_requires_confirm() {
        let config = AppConfig::default();
        let mut state = SharedPopupState::new(&config);
        state.active_view = ActiveView::History;
        state.history.entries = vec![sample_entry()];
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        let (mut app, ctx) = interactive_app(config, state);

        click_control(&mut app, &ctx, "清空");
        assert!(app.state_arc_for_test().lock().unwrap().history.confirm_clear);
        assert!(rx.try_recv().is_err());

        click_control(&mut app, &ctx, "确认清空非收藏");
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::ClearHistory {
                keep_favorites: true
            }
        ));
        assert!(rx.try_recv().is_err());

        let pos = control_rect(&ctx, "全部").center();
        let _ = pos;
        let output = interaction_frame(&mut app, &ctx, vec![]);
        let text_rects = texts(&output);
        let entry_pos = text_rects
            .iter()
            .find(|(t, _)| t.contains("hello world"))
            .map(|(_, r)| r.center())
            .expect("history entry text should be rendered");
        output.drop_without_applying_deltas();

        for pressed in [true, false] {
            interaction_frame(
                &mut app,
                &ctx,
                vec![
                    egui::Event::PointerMoved(entry_pos),
                    egui::Event::PointerButton {
                        pos: entry_pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            )
            .drop_without_applying_deltas();
        }
        interaction_frame(&mut app, &ctx, vec![]).drop_without_applying_deltas();

        let state_arc = app.state_arc_for_test();
        let locked = state_arc.lock().unwrap();
        assert_eq!(locked.active_view, ActiveView::Translator);
        assert_eq!(locked.edit_text, "hello world");
        assert_eq!(locked.current_hash_key.as_deref(), Some("hk_test_1"));
        assert!(locked.current_is_favorite);
        assert!(matches!(
            &locked.status,
            TranslationStatus::Success(res) if res.from_cache && res.translated_text == "你好世界"
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn history_view_fits_compact_window() {
        let size = egui::vec2(380.0, 220.0);
        let (output, used) = render(size, TranslationStatus::Idle, ActiveView::History, 0.33, false);
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, size).expand(0.5);
        assert!(bounds.contains_rect(used), "{used:?}");
        for label in ["全部", "收藏", "返回", "清空", "导出MD", "导出CSV", "复制MD"] {
            assert!(
                texts(&output)
                    .iter()
                    .any(|(value, rect)| value == label && bounds.contains_rect(*rect)),
                "missing visible {label}"
            );
        }
        output.drop_without_applying_deltas();
    }

    #[test]
    fn export_buttons_dispatch_commands_and_render_feedback_with_copy_path() {
        use crate::export::ExportFormat;
        use crate::gui::state::ExportFeedback;

        let config = AppConfig::default();
        let mut state = SharedPopupState::new(&config);
        state.active_view = ActiveView::History;
        state.history.export_feedback = Some(ExportFeedback {
            ok: true,
            message: "已导出 2 条至 yanxi-favorites.md".into(),
            path: Some("/tmp/yanxi-favorites.md".into()),
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        let (mut app, ctx) = interactive_app(config, state);

        click_control(&mut app, &ctx, "导出MD");
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::ExportFavorites {
                format: ExportFormat::Markdown
            }
        ));

        click_control(&mut app, &ctx, "导出CSV");
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::ExportFavorites {
                format: ExportFormat::Csv
            }
        ));

        click_control(&mut app, &ctx, "复制MD");
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::CopyFavoritesMarkdown
        ));

        let output = interaction_frame(&mut app, &ctx, vec![]);
        assert!(texts(&output).iter().any(|(t, _)| t == "复制路径"));
        output.drop_without_applying_deltas();
    }
}
