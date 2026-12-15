mod translation;

use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::cache::SQLiteCache;
use crate::config::{AppConfig, SelectionMode};
use crate::gui::platform;
use crate::gui::state::{
    ActiveView, GuiCommand, SharedPopupState, ShowOrigin, TranslationStatus,
};
use crate::models::TranslationRequest;
use crate::selection::{SelectionBlockReason, SelectionCapture, SelectionEvent};

use translation::{TranslationJob, TranslationRouter, spawn_translation_task};

#[cfg(test)]
pub(crate) fn apply_hotkey_selection(state: &mut SharedPopupState, capture: SelectionCapture) {
    apply_hotkey_selection_at(state, capture, std::time::Instant::now());
}

pub(crate) fn apply_hotkey_selection_at(
    state: &mut SharedPopupState,
    capture: SelectionCapture,
    now: std::time::Instant,
) {
    match capture {
        SelectionCapture::Selected(text) => match crate::selection::validate_selection_text(&text) {
            Ok(clean)
                if state.is_visible
                    && clean == state.edit_text
                    && state.active_view == ActiveView::Translator =>
            {
                if state.is_recent_auto_show(&clean, now) {
                    // User pressed the hotkey right after auto-selection already popped
                    // the same text: confirm and keep visible instead of flashing away.
                    state.mark_shown_with_origin(now, ShowOrigin::Hotkey);
                    state.record_hotkey_trigger(&clean, now);
                    if matches!(
                        state.status,
                        TranslationStatus::Idle | TranslationStatus::Error { .. }
                    ) {
                        state.trigger_translate(&clean);
                    }
                } else {
                    state.last_hotkey_hide = Some((clean, now));
                    state.hide_explicit();
                }
            }
            Ok(clean) => {
                state.mark_shown_with_origin(now, ShowOrigin::Hotkey);
                state.active_view = ActiveView::Translator;
                state.edit_text = clean.clone();
                state.record_hotkey_trigger(&clean, now);
                state.trigger_translate(&clean);
            }
            Err(message) => {
                state.cancel_in_flight_translation();
                state.mark_shown_with_origin(now, ShowOrigin::Hotkey);
                state.active_view = ActiveView::Translator;
                state.current_hash_key = None;
                state.current_is_favorite = false;
                state.fallback_notice = None;
                state.status = TranslationStatus::Error {
                    original_text: String::new(),
                    message,
                };
            }
        },
        SelectionCapture::Empty => {
            if state.is_visible {
                let current = state.edit_text.clone();
                state.last_hotkey_hide = Some((current, now));
                state.hide_explicit();
            } else {
                state.mark_shown_with_origin(now, ShowOrigin::Hotkey);
            }
        }
        SelectionCapture::Blocked(SelectionBlockReason::Cancelled) => {
            return;
        }
        other => {
            let message = other
                .user_notice()
                .unwrap_or_else(|| "无法读取当前选区，请手动复制后翻译".into());
            state.cancel_in_flight_translation();
            state.mark_shown_with_origin(now, ShowOrigin::Hotkey);
            state.active_view = ActiveView::Translator;
            state.current_hash_key = None;
            state.current_is_favorite = false;
            state.fallback_notice = None;
            state.status = TranslationStatus::Error {
                original_text: String::new(),
                message,
            };
        }
    }
    state.request_repaint();
}

pub(crate) async fn handle_worker_events(
    mut rx_sel: UnboundedReceiver<SelectionEvent>,
    mut rx_cmd: UnboundedReceiver<GuiCommand>,
    state: Arc<Mutex<SharedPopupState>>,
    mut config: AppConfig,
    cache: SQLiteCache,
    tray_handle: Option<platform::TrayHandle>,
) {
    let mut active_translation: Option<(u64, tokio::task::AbortHandle)> = None;
    let router = TranslationRouter::with_system_dictionary();

    loop {
        tokio::select! {
            Some(event) = rx_sel.recv() => {
                match event {
                    SelectionEvent::Selected { text, pos } => {
                        let (
                            mode,
                            is_visible,
                            is_pinned,
                            last_outside_dismiss_at,
                            skip_late_auto,
                            s_origin,
                            s_size,
                            x11_win,
                            win32_hwnd,
                            window_size,
                        ) = {
                            let lock = match state.lock() {
                                Ok(l) => l,
                                Err(_) => continue,
                            };
                            (
                                lock.selection_mode,
                                lock.is_visible,
                                lock.is_pinned,
                                lock.last_outside_dismiss_at,
                                lock.should_skip_late_auto_selection(
                                    &text,
                                    std::time::Instant::now(),
                                ),
                                lock.screen_origin,
                                lock.screen_size,
                                lock.x11_window,
                                lock.win32_hwnd,
                                lock.window_size,
                            )
                        };

                        if skip_late_auto {
                            continue;
                        }

                        // 1. 取词模式策略拦截
                        if mode == SelectionMode::Manual {
                            // 手动模式：划选不触发弹窗
                            continue;
                        }
                        let recently_auto_dismissed = last_outside_dismiss_at
                            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(700));
                        if mode == SelectionMode::Companion
                            && !is_visible
                            && !recently_auto_dismissed
                        {
                            // 伴随阅读模式：悬浮窗未打开（含已固定但显式隐藏），静默不打扰
                            continue;
                        }

                        let (s_origin, s_size) =
                            platform::work_area_for_point(pos, (s_origin, s_size));

                        let (win_w, win_h) = window_size;
                        let target_pos = SharedPopupState::compute_target_pos_in_bounds(
                            pos.0,
                            pos.1,
                            win_w,
                            win_h,
                            (s_origin.0, s_origin.1, s_size.0, s_size.1),
                        );
                        println!("[Yanxi] 划词事件触发 @ ({}, {}): \"{}\"", pos.0, pos.1, text);

                        let maybe_dispatch = {
                            let mut lock = match state.lock() {
                                Ok(l) => l,
                                Err(_) => continue,
                            };
                            let now = std::time::Instant::now();
                            if lock.should_skip_late_auto_selection(&text, now) {
                                None
                            } else {
                                lock.screen_origin = s_origin;
                                lock.screen_size = s_size;
                                lock.cursor_pos = pos;
                                if !lock.is_pinned {
                                    lock.window_pos = Some(target_pos);
                                    lock.should_update_pos = true;
                                }
                                lock.queue_win32_show(false);
                                lock.mark_shown_with_origin(now, ShowOrigin::AutoSelection);
                                lock.record_auto_show(&text, now);
                                lock.edit_text = text.clone();
                                lock.current_hash_key = None;
                                lock.current_is_favorite = false;
                                lock.fallback_notice = None;
                                lock.status = TranslationStatus::Loading {
                                    original_text: text.clone(),
                                };
                                let req_id = lock.advance_request_seq();
                                let preset = lock.active_preset;
                                Some((
                                    req_id,
                                    lock.active_provider.clone(),
                                    preset,
                                    lock.source_lang.clone(),
                                    lock.target_lang.clone(),
                                    lock.ctx.clone(),
                                ))
                            }
                        };
                        let Some((
                            req_id,
                            provider_name,
                            preset,
                            source_lang,
                            target_lang,
                            ctx_to_wake,
                        )) = maybe_dispatch
                        else {
                            continue;
                        };
                        platform::apply_selection_popup_window(
                            x11_win,
                            win32_hwnd,
                            is_pinned,
                            target_pos,
                            (win_w, win_h),
                        );
                        if let Some(ctx) = ctx_to_wake {
                            ctx.request_repaint();
                        }

                        if let Some((_, handle)) = active_translation.take() {
                            handle.abort();
                        }
                        if state.lock().map(|l| l.request_seq == req_id).unwrap_or(false) {
                            let handle = spawn_translation_task(
                                TranslationJob {
                                    text,
                                    source_lang,
                                    target_lang,
                                    provider_name,
                                    preset,
                                    request_id: req_id,
                                },
                                &config,
                                &cache,
                                &state,
                                &router,
                            );
                            active_translation = Some((req_id, handle));
                        }
                    }
                    SelectionEvent::Cleared { .. } => {
                        // 选区取消时不粗暴关闭悬浮窗，保留窗口供用户查阅译文、发音及复制。
                    }
                    SelectionEvent::OutsideClick { pos } => {
                        let (should_check, mode, x11_win, win32_hwnd) = match state.lock() {
                            Ok(lock) => (
                                lock.is_visible
                                    && !lock.is_pinned
                                    && lock.active_view == ActiveView::Translator,
                                lock.selection_mode,
                                lock.x11_window,
                                lock.win32_hwnd,
                            ),
                            Err(_) => continue,
                        };
                        if !should_check {
                            continue;
                        }
                        let native_rect = platform::get_window_geometry(x11_win, win32_hwnd);
                        if mode == SelectionMode::Companion {
                            let seq = state.lock().ok().and_then(|mut lock| {
                                lock.schedule_outside_dismiss(
                                    pos,
                                    native_rect,
                                    std::time::Instant::now(),
                                )
                            });
                            if let Some(seq) = seq {
                                let state_timer = Arc::clone(&state);
                                let delay_ms =
                                    config.selection.debounce_ms.saturating_add(220).max(320);
                                tokio::spawn(async move {
                                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms))
                                        .await;
                                    if let Ok(mut lock) = state_timer.lock() {
                                        lock.complete_scheduled_outside_dismiss(
                                            seq,
                                            std::time::Instant::now(),
                                        );
                                    }
                                });
                            }
                        } else if let Ok(mut lock) = state.lock() {
                            lock.handle_outside_click(pos, native_rect, std::time::Instant::now());
                        }
                    }
                }
            }
            Some(cmd) = rx_cmd.recv() => {
                match cmd {
                    GuiCommand::Translate {
                        text,
                        source_lang,
                        target_lang,
                        provider,
                        preset,
                        request_id,
                    } => {
                        if !state
                            .lock()
                            .map(|l| l.request_seq == request_id)
                            .unwrap_or(false)
                        {
                            continue;
                        }
                        println!(
                            "[Yanxi] 交互翻译请求: \"{}\" -> [{} / {} ({})]",
                            text,
                            provider,
                            preset.as_key(),
                            target_lang
                        );
                        if let Some((_, handle)) = active_translation.take() {
                            handle.abort();
                        }
                        let handle = spawn_translation_task(
                            TranslationJob {
                                text,
                                source_lang,
                                target_lang,
                                provider_name: provider,
                                preset,
                                request_id,
                            },
                            &config,
                            &cache,
                            &state,
                            &router,
                        );
                        active_translation = Some((request_id, handle));
                    }
                    GuiCommand::CancelTranslation { request_id } => {
                        if let Some((active_id, handle)) = active_translation.take() {
                            if active_id <= request_id {
                                handle.abort();
                            } else {
                                active_translation = Some((active_id, handle));
                            }
                        }
                    }
                    GuiCommand::TestProvider { provider_name, provider_config } => {
                        println!("[Yanxi] 连通性测试: [{}]", provider_name);
                        let state_task = Arc::clone(&state);
                        let pool = router.engine_pool().clone();
                        tokio::spawn(async move {
                            let translator = pool.get_or_create(&provider_config);
                            let req = TranslationRequest::with_langs("Hello", "en", "zh-CN");
                            let feedback = match translator.translate(&req).await {
                                Ok(res) if res.is_success() => {
                                    (true, format!("连接正常 (耗时 {:.0}ms)", res.latency_ms))
                                }
                                Ok(res) => (false, format!("接口返回错误: {}", res.translated_text)),
                                Err(e) => (false, format!("连接失败: {e}")),
                            };
                            if let Ok(mut lock) = state_task.lock() {
                                lock.settings.test_feedback = Some(feedback);
                                lock.request_repaint();
                            }
                        });
                    }
                    GuiCommand::PlayTts { text, voice } => {
                        println!("[Yanxi] 播放发音: \"{}\" ({:?})", text, voice);
                        tokio::spawn(async move {
                            crate::tts::play_speech(&text, voice).await;
                        });
                    }
                    GuiCommand::SaveConfig(mut new_cfg) => {
                        if config.read_only_fallback {
                            new_cfg.read_only_fallback = true;
                        }
                        if let Err(err) = new_cfg.save() {
                            eprintln!("[Yanxi] 配置自动保存跳过/失败: {err}");
                        } else {
                            println!("[Yanxi] 💾 配置已成功保存至磁盘");
                        }
                        let mode = new_cfg.selection.get_mode();
                        if let Ok(mut lock) = state.lock() {
                            lock.set_selection_mode(mode);
                        }
                        platform::update_tray_mode(tray_handle.as_ref(), mode);
                        config = new_cfg;
                    }
                    GuiCommand::SaveConfigWithFeedback(mut new_cfg) => {
                        new_cfg.read_only_fallback = false;
                        let save_res = new_cfg.save();
                        let mode = new_cfg.selection.get_mode();
                        if let Ok(mut lock) = state.lock() {
                            lock.set_selection_mode(mode);
                            match &save_res {
                                Ok(()) => {
                                    lock.settings.test_feedback =
                                        Some((true, "配置保存成功".into()));
                                }
                                Err(error) => {
                                    lock.settings.test_feedback =
                                        Some((false, format!("配置保存失败：{error}")));
                                }
                            }
                            lock.request_repaint();
                        }
                        if save_res.is_ok() {
                            platform::update_tray_mode(tray_handle.as_ref(), mode);
                            config = new_cfg;
                            println!("[Yanxi] 💾 配置已成功保存至磁盘");
                        }
                    }
                    GuiCommand::CommitHotkey(hotkey) => {
                        config.selection.hotkey = hotkey;
                        let _ = config.save();
                    }
                    GuiCommand::SetSelectionMode(mode) => {
                        config.selection.set_mode(mode);
                        let _ = config.save();
                        if let Ok(mut lock) = state.lock() {
                            lock.set_selection_mode(mode);
                            lock.request_repaint();
                        }
                        platform::update_tray_mode(tray_handle.as_ref(), mode);
                    }
                    GuiCommand::OpenSettings => {
                        let autostart = tokio::task::spawn_blocking(platform::autostart::is_enabled)
                            .await
                            .unwrap_or(false);
                        if let Ok(mut lock) = state.lock() {
                            lock.mark_shown(std::time::Instant::now());
                            lock.active_view = ActiveView::Settings;
                            lock.history.confirm_clear = false;
                            let active_p = lock.active_provider.clone();
                            lock.load_provider_settings(&config, &active_p);
                            lock.settings.autostart = autostart;
                            lock.queue_win32_show(true);
                            lock.request_repaint();
                        }
                    }
                    GuiCommand::RefreshAutostart => {
                        let autostart = tokio::task::spawn_blocking(platform::autostart::is_enabled)
                            .await
                            .unwrap_or(false);
                        if let Ok(mut lock) = state.lock() {
                            lock.settings.autostart = autostart;
                            lock.settings.autostart_feedback = None;
                            lock.request_repaint();
                        }
                    }
                    GuiCommand::SetAutostart(enabled) => {
                        let res = tokio::task::spawn_blocking(move || {
                            let r = platform::autostart::set_enabled(enabled);
                            let actual = platform::autostart::is_enabled();
                            (r, actual)
                        })
                        .await;
                        if let Ok(mut lock) = state.lock() {
                            match res {
                                Ok((Ok(()), actual)) => {
                                    lock.settings.autostart = actual;
                                    let msg = if actual {
                                        "已开启开机自动启动（静默启动）"
                                    } else {
                                        "已关闭开机自动启动"
                                    };
                                    lock.settings.autostart_feedback = Some((true, msg.into()));
                                }
                                Ok((Err(err), actual)) => {
                                    lock.settings.autostart = actual;
                                    lock.settings.autostart_feedback = Some((false, err));
                                }
                                Err(err) => {
                                    lock.settings.autostart_feedback =
                                        Some((false, format!("开机自启操作失败: {err}")));
                                }
                            }
                            lock.request_repaint();
                        }
                    }
                    GuiCommand::LoadHistory {
                        only_favorites,
                        query,
                    } => {
                        let entries = cache.list_history(only_favorites, &query, 100);
                        if let Ok(mut lock) = state.lock() {
                            lock.history.entries = entries;
                            lock.request_repaint();
                        }
                    }
                    GuiCommand::ToggleFavorite { hash_key } => {
                        match cache.toggle_favorite(&hash_key) {
                            Ok(new_fav) => {
                                reload_history_entries(
                                    &cache,
                                    &state,
                                    HistoryMutation::FavoriteToggled {
                                        hash_key: &hash_key,
                                        is_favorite: new_fav,
                                    },
                                );
                            }
                            Err(rusqlite::Error::QueryReturnedNoRows) => {
                                reload_history_entries(
                                    &cache,
                                    &state,
                                    HistoryMutation::Deleted {
                                        hash_key: Some(&hash_key),
                                        keep_favorites: false,
                                    },
                                );
                            }
                            Err(_) => {}
                        }
                    }
                    GuiCommand::DeleteHistoryEntry { hash_key } => {
                        let _ = cache.delete_entry(&hash_key);
                        reload_history_entries(
                            &cache,
                            &state,
                            HistoryMutation::Deleted {
                                hash_key: Some(&hash_key),
                                keep_favorites: false,
                            },
                        );
                    }
                    GuiCommand::ClearHistory { keep_favorites } => {
                        let _ = cache.clear_history(keep_favorites);
                        reload_history_entries(
                            &cache,
                            &state,
                            HistoryMutation::Deleted {
                                hash_key: None,
                                keep_favorites,
                            },
                        );
                    }
                    GuiCommand::ExportFavorites { format } => {
                        let favorites = cache.list_history(true, "", 1000);
                        let state_task = Arc::clone(&state);
                        tokio::spawn(async move {
                            let feedback = tokio::task::spawn_blocking(move || {
                                let count = favorites.len();
                                let dir = crate::export::default_export_dir();
                                match crate::export::export_favorites_to_dir(&favorites, format, &dir) {
                                    Ok(path) => {
                                        let filename = path
                                            .file_name()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("favorites");
                                        crate::gui::state::ExportFeedback {
                                            ok: true,
                                            message: format!("已导出 {count} 条至 {filename}"),
                                            path: Some(path.display().to_string()),
                                        }
                                    }
                                    Err(err) => crate::gui::state::ExportFeedback {
                                        ok: false,
                                        message: err,
                                        path: None,
                                    },
                                }
                            })
                            .await
                            .unwrap_or_else(|e| crate::gui::state::ExportFeedback {
                                ok: false,
                                message: format!("导出失败: {e}"),
                                path: None,
                            });
                            if let Ok(mut lock) = state_task.lock() {
                                lock.history.export_feedback = Some(feedback);
                                lock.request_repaint();
                            }
                        });
                    }
                    GuiCommand::CopyFavoritesMarkdown => {
                        let favorites = cache.list_history(true, "", 1000);
                        let state_task = Arc::clone(&state);
                        tokio::spawn(async move {
                            let feedback = tokio::task::spawn_blocking(move || {
                                if favorites.is_empty() {
                                    return crate::gui::state::ExportFeedback {
                                        ok: false,
                                        message: "暂无可复制的收藏记录".into(),
                                        path: None,
                                    };
                                }
                                let md = crate::export::format_favorites_markdown(&favorites);
                                match arboard::Clipboard::new()
                                    .and_then(|mut cb| cb.set_text(md))
                                {
                                    Ok(()) => crate::gui::state::ExportFeedback {
                                        ok: true,
                                        message: format!(
                                            "已复制 {} 条收藏的 Markdown",
                                            favorites.len()
                                        ),
                                        path: None,
                                    },
                                    Err(err) => crate::gui::state::ExportFeedback {
                                        ok: false,
                                        message: format!("写入剪贴板失败: {err}"),
                                        path: None,
                                    },
                                }
                            })
                            .await
                            .unwrap_or_else(|e| crate::gui::state::ExportFeedback {
                                ok: false,
                                message: format!("复制失败: {e}"),
                                path: None,
                            });
                            if let Ok(mut lock) = state_task.lock() {
                                lock.history.export_feedback = Some(feedback);
                                lock.request_repaint();
                            }
                        });
                    }
                }
            }
        }
    }
}

enum HistoryMutation<'a> {
    FavoriteToggled {
        hash_key: &'a str,
        is_favorite: bool,
    },
    Deleted {
        hash_key: Option<&'a str>,
        keep_favorites: bool,
    },
}

fn reload_history_entries(
    cache: &SQLiteCache,
    state: &Arc<Mutex<SharedPopupState>>,
    mutation: HistoryMutation<'_>,
) {
    let filter = state
        .lock()
        .ok()
        .map(|lock| (lock.history.only_favorites, lock.history.query.clone()));
    let Some((only_favorites, query)) = filter else {
        return;
    };
    let entries = cache.list_history(only_favorites, &query, 100);
    if let Ok(mut lock) = state.lock() {
        lock.history.entries = entries;
        match mutation {
            HistoryMutation::FavoriteToggled {
                hash_key,
                is_favorite,
            } => {
                if lock.current_hash_key.as_deref() == Some(hash_key) {
                    lock.current_is_favorite = is_favorite;
                }
            }
            HistoryMutation::Deleted {
                hash_key: Some(deleted_hk),
                ..
            } => {
                if lock.current_hash_key.as_deref() == Some(deleted_hk) {
                    lock.current_hash_key = None;
                    lock.current_is_favorite = false;
                }
            }
            HistoryMutation::Deleted {
                hash_key: None,
                keep_favorites,
            } => {
                if !keep_favorites || !lock.current_is_favorite {
                    lock.current_hash_key = None;
                    lock.current_is_favorite = false;
                }
            }
        }
        lock.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::config::AppConfig;
    use crate::gui::state::AUTO_SHOW_HOTKEY_GRACE;

    #[test]
    fn hotkey_only_toggles_on_empty_and_displays_notice_on_capture_errors() {
        let now = Instant::now();
        let mut config = AppConfig::default();
        config.ui.start_hidden = true;
        let mut state = SharedPopupState::new(&config);

        // Blocked capture while hidden -> opens popup with notice instead of empty state.
        apply_hotkey_selection_at(
            &mut state,
            SelectionCapture::Blocked(SelectionBlockReason::ClipboardNonPlainText),
            now,
        );
        assert!(state.is_visible);
        assert!(matches!(
            &state.status,
            TranslationStatus::Error { message, .. } if message.contains("剪贴板")
        ));

        // TimedOut while already visible -> keeps popup open and updates notice (never hides).
        apply_hotkey_selection_at(
            &mut state,
            SelectionCapture::TimedOut,
            now + Duration::from_millis(50),
        );
        assert!(state.is_visible);
        assert!(matches!(
            &state.status,
            TranslationStatus::Error { message, .. } if message.contains("超时")
        ));

        // Failed while visible -> keeps popup open with failure message.
        apply_hotkey_selection_at(
            &mut state,
            SelectionCapture::Failed("读取失败".into()),
            now + Duration::from_millis(100),
        );
        assert!(state.is_visible);
        assert!(matches!(
            &state.status,
            TranslationStatus::Error { message, .. } if message == "读取失败"
        ));

        // Cancelled -> no-op, leaves visibility and status intact.
        apply_hotkey_selection_at(
            &mut state,
            SelectionCapture::Blocked(SelectionBlockReason::Cancelled),
            now + Duration::from_millis(120),
        );
        assert!(state.is_visible);

        // Empty while visible -> toggles hidden.
        apply_hotkey_selection_at(
            &mut state,
            SelectionCapture::Empty,
            now + Duration::from_millis(150),
        );
        assert!(!state.is_visible);

        // Empty while hidden -> toggles visible.
        apply_hotkey_selection_at(
            &mut state,
            SelectionCapture::Empty,
            now + Duration::from_millis(200),
        );
        assert!(state.is_visible);
    }

    #[test]
    fn hotkey_after_recent_auto_show_confirms_then_second_press_hides() {
        let t0 = Instant::now();
        let mut state = SharedPopupState::new(&AppConfig::default());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);

        // Auto-selection shows "Hello" at t0.
        state.mark_shown_with_origin(t0, ShowOrigin::AutoSelection);
        state.record_auto_show("Hello", t0);
        state.edit_text = "Hello".into();
        state.status = TranslationStatus::Loading {
            original_text: "Hello".into(),
        };

        // Immediate hotkey press within grace window keeps popup visible without restarting translation.
        apply_hotkey_selection_at(
            &mut state,
            SelectionCapture::Selected("Hello".into()),
            t0 + Duration::from_millis(300),
        );
        assert!(state.is_visible);
        assert_eq!(state.last_show_origin, ShowOrigin::Hotkey);
        assert!(rx.try_recv().is_err());

        // Deliberate second hotkey press right after confirms toggle -> hides popup.
        apply_hotkey_selection_at(
            &mut state,
            SelectionCapture::Selected("Hello".into()),
            t0 + Duration::from_millis(500),
        );
        assert!(!state.is_visible);
    }

    #[test]
    fn hotkey_after_auto_show_grace_window_toggles_hidden() {
        let t0 = Instant::now();
        let mut state = SharedPopupState::new(&AppConfig::default());
        state.mark_shown_with_origin(t0, ShowOrigin::AutoSelection);
        state.record_auto_show("Hello", t0);
        state.edit_text = "Hello".into();

        apply_hotkey_selection_at(
            &mut state,
            SelectionCapture::Selected("Hello".into()),
            t0 + AUTO_SHOW_HOTKEY_GRACE,
        );
        assert!(!state.is_visible);
    }

    #[test]
    fn late_auto_selection_skips_active_hotkey_translation_and_recent_hotkey_hide() {
        let t0 = Instant::now();
        let mut config = AppConfig::default();
        config.ui.start_hidden = true;
        let mut state = SharedPopupState::new(&config);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);

        // Hotkey triggers translation for "World".
        apply_hotkey_selection_at(&mut state, SelectionCapture::Selected("World".into()), t0);
        assert!(state.is_visible);
        assert!(rx.try_recv().is_ok());

        // Late auto-selection for the same text is skipped, while a new word is accepted.
        assert!(state.should_skip_late_auto_selection("World", t0 + Duration::from_millis(200)));
        assert!(!state.should_skip_late_auto_selection("Other", t0 + Duration::from_millis(200)));

        // Hotkey hides the popup on "World".
        apply_hotkey_selection_at(
            &mut state,
            SelectionCapture::Selected("World".into()),
            t0 + Duration::from_millis(400),
        );
        assert!(!state.is_visible);
        assert!(state.should_skip_late_auto_selection("World", t0 + Duration::from_millis(600)));
        assert!(!state.should_skip_late_auto_selection("Other", t0 + Duration::from_millis(600)));
        assert!(!state.should_skip_late_auto_selection("World", t0 + Duration::from_millis(1200)));
    }

    #[test]
    fn deleting_or_clearing_current_history_entry_invalidates_current_hash_key() {
        use crate::models::{PromptPreset, TranslationResult};
        use rusqlite::Connection;

        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let res = TranslationResult {
            original_text: "ephemeral".into(),
            translated_text: "短暂的".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            provider: "microsoft".into(),
            latency_ms: 1.0,
            from_cache: false,
            phonetic: None,
            detected_lang: Some("en".into()),
            preset: PromptPreset::Translate,
        };
        let hk = cache.put(&res).unwrap();

        let state = Arc::new(Mutex::new(SharedPopupState::new(&AppConfig::default())));
        {
            let mut lock = state.lock().unwrap();
            lock.current_hash_key = Some(hk.clone());
            lock.current_is_favorite = true;
        }

        // Deleting the current entry clears both current_hash_key and current_is_favorite.
        cache.delete_entry(&hk).unwrap();
        reload_history_entries(
            &cache,
            &state,
            HistoryMutation::Deleted {
                hash_key: Some(&hk),
                keep_favorites: false,
            },
        );
        {
            let lock = state.lock().unwrap();
            assert!(lock.current_hash_key.is_none());
            assert!(!lock.current_is_favorite);
        }

        // Clearing non-favorites clears non-favorite current_hash_key, while keeping favorites.
        let hk2 = cache.put(&res).unwrap();
        {
            let mut lock = state.lock().unwrap();
            lock.current_hash_key = Some(hk2.clone());
            lock.current_is_favorite = false;
        }
        cache.clear_history(true).unwrap();
        reload_history_entries(
            &cache,
            &state,
            HistoryMutation::Deleted {
                hash_key: None,
                keep_favorites: true,
            },
        );
        assert!(state.lock().unwrap().current_hash_key.is_none());
    }
}
