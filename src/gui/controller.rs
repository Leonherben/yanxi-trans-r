use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::cache::SQLiteCache;
use crate::config::{AppConfig, SelectionMode, provider_display_name};
use crate::gui::platform;
use crate::gui::state::{ActiveView, GuiCommand, SharedPopupState, TranslationStatus};
use crate::models::TranslationRequest;
use crate::selection::SelectionEvent;
use crate::translator::create_translator;

pub(crate) struct TranslationJob {
    pub text: String,
    pub source_lang: String,
    pub target_lang: String,
    pub provider_name: String,
    pub request_id: u64,
}

pub(crate) fn apply_hotkey_selection(state: &mut SharedPopupState, selection: Option<&str>) {
    let now = std::time::Instant::now();
    match selection {
        Some(text) => match crate::selection::validate_selection_text(text) {
            Ok(clean)
                if state.is_visible
                    && clean == state.edit_text
                    && state.active_view == ActiveView::Translator =>
            {
                state.hide_explicit();
            }
            Ok(clean) => {
                state.mark_shown(now);
                state.active_view = ActiveView::Translator;
                state.edit_text = clean.clone();
                state.trigger_translate(&clean);
            }
            Err(message) => {
                state.mark_shown(now);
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
        None => {
            if state.is_visible {
                state.hide_explicit();
            } else {
                state.mark_shown(now);
            }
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
    let mut next_request_id: u64 = 0;
    let mut active_translation_abort: Option<tokio::task::AbortHandle> = None;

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
                                lock.screen_origin,
                                lock.screen_size,
                                lock.x11_window,
                                lock.win32_hwnd,
                                lock.window_size,
                            )
                        };

                        // 1. 取词模式策略拦截
                        if mode == SelectionMode::Manual {
                            // 手动模式：划选不触发弹窗
                            continue;
                        }
                        let recently_auto_dismissed = last_outside_dismiss_at
                            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(700));
                        if mode == SelectionMode::Companion
                            && !is_visible
                            && !is_pinned
                            && !recently_auto_dismissed
                        {
                            // 伴随阅读模式：悬浮窗未打开且未固定，静默不打扰
                            continue;
                        }

                        let _ = (s_origin, s_size);
                        let (s_origin, s_size) = {
                            #[cfg(windows)]
                            {
                                let (ox, oy, sw, sh) =
                                    platform::win32_window::monitor_work_area_for_point(pos.0, pos.1);
                                ((ox, oy), (sw, sh))
                            }
                            #[cfg(not(windows))]
                            {
                                (s_origin, s_size)
                            }
                        };

                        let (win_w, win_h) = window_size;
                        let target_pos = SharedPopupState::compute_target_pos_in_bounds(
                            pos.0,
                            pos.1,
                            win_w,
                            win_h,
                            (s_origin.0, s_origin.1, s_size.0, s_size.1),
                        );
                        println!("[Yanxi] 划词事件触发 @ ({}, {}): \"{}\"", pos.0, pos.1, text);

                        let (provider_name, source_lang, target_lang, ctx_to_wake) = {
                            let mut lock = match state.lock() {
                                Ok(l) => l,
                                Err(_) => continue,
                            };
                            lock.screen_origin = s_origin;
                            lock.screen_size = s_size;
                            lock.cursor_pos = pos;
                            if !lock.is_pinned {
                                lock.window_pos = Some(target_pos);
                                lock.should_update_pos = true;
                            }
                            lock.pending_win32_show = Some(false);
                            lock.mark_shown(std::time::Instant::now());
                            lock.edit_text = text.clone();
                            lock.current_hash_key = None;
                            lock.current_is_favorite = false;
                            lock.fallback_notice = None;
                            lock.status = TranslationStatus::Loading {
                                original_text: text.clone(),
                            };
                            (
                                lock.active_provider.clone(),
                                lock.source_lang.clone(),
                                lock.target_lang.clone(),
                                lock.ctx.clone(),
                            )
                        };
                        if !is_pinned {
                            #[cfg(target_os = "linux")]
                            if let Some(win) = x11_win {
                                platform::x11_window::move_resize_x11(
                                    win,
                                    target_pos.0 as i32,
                                    target_pos.1 as i32,
                                    win_w as u32,
                                    win_h as u32,
                                );
                                platform::x11_window::raise_window_x11(win);
                            }
                            #[cfg(windows)]
                            if let Some(hwnd) = win32_hwnd {
                                platform::win32_window::wake_win32_window(hwnd);
                            }
                        } else {
                            #[cfg(windows)]
                            if let Some(hwnd) = win32_hwnd {
                                platform::win32_window::wake_win32_window(hwnd);
                            }
                        }
                        let _ = (x11_win, win32_hwnd);
                        if let Some(ctx) = ctx_to_wake {
                            ctx.request_repaint();
                        }

                        next_request_id += 1;
                        let req_id = next_request_id;
                        if let Some(handle) = active_translation_abort.take() {
                            handle.abort();
                        }
                        active_translation_abort = Some(spawn_translation_task(
                            TranslationJob {
                                text,
                                source_lang,
                                target_lang,
                                provider_name,
                                request_id: req_id,
                            },
                            &config,
                            &cache,
                            &state,
                        ));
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
                    GuiCommand::Translate { text, source_lang, target_lang, provider } => {
                        println!("[Yanxi] 交互翻译请求: \"{}\" -> [{} ({})]", text, provider, target_lang);
                        next_request_id += 1;
                        let req_id = next_request_id;
                        if let Some(handle) = active_translation_abort.take() {
                            handle.abort();
                        }
                        active_translation_abort = Some(spawn_translation_task(
                            TranslationJob {
                                text,
                                source_lang,
                                target_lang,
                                provider_name: provider,
                                request_id: req_id,
                            },
                            &config,
                            &cache,
                            &state,
                        ));
                    }
                    GuiCommand::TestProvider { provider_name, provider_config } => {
                        println!("[Yanxi] 连通性测试: [{}]", provider_name);
                        let state_task = Arc::clone(&state);
                        tokio::spawn(async move {
                            let translator = create_translator(&provider_config);
                            let req = TranslationRequest::with_langs("Hello", "en", "zh-CN");
                            let feedback = match translator.translate(&req).await {
                                Ok(res) if res.is_success() => {
                                    (true, format!("连接正常 (耗时 {:.0}ms)", res.latency_ms))
                                }
                                Ok(res) => (false, format!("接口返回错误: {}", res.translated_text)),
                                Err(e) => (false, format!("连接失败: {e}")),
                            };
                            if let Ok(mut lock) = state_task.lock() {
                                lock.test_feedback = Some(feedback);
                                lock.request_repaint();
                            }
                        });
                    }
                    GuiCommand::PlayTts { text, accent } => {
                        println!("[Yanxi] 播放发音: \"{}\" ({:?})", text, accent);
                        tokio::spawn(async move {
                            crate::tts::play_pronunciation(&text, accent).await;
                        });
                    }
                    GuiCommand::SaveConfig(new_cfg) => {
                        let _ = new_cfg.save();
                        platform::update_tray_mode(
                            tray_handle.as_ref(),
                            new_cfg.selection.get_mode(),
                        );
                        config = new_cfg;
                        println!("[Yanxi] 💾 配置已成功保存至磁盘");
                    }
                    GuiCommand::SetSelectionMode(mode) => {
                        config.selection.set_mode(mode);
                        let _ = config.save();
                        if let Ok(mut lock) = state.lock() {
                            lock.selection_mode = mode;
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
                            lock.confirm_clear_history = false;
                            let active_p = lock.active_provider.clone();
                            lock.load_provider_settings(&config, &active_p);
                            lock.settings_autostart = autostart;
                            lock.pending_win32_show = Some(true);
                            lock.request_repaint();
                        }
                    }
                    GuiCommand::RefreshAutostart => {
                        let autostart = tokio::task::spawn_blocking(platform::autostart::is_enabled)
                            .await
                            .unwrap_or(false);
                        if let Ok(mut lock) = state.lock() {
                            lock.settings_autostart = autostart;
                            lock.autostart_feedback = None;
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
                                    lock.settings_autostart = actual;
                                    let msg = if actual {
                                        "已开启开机自动启动（静默启动）"
                                    } else {
                                        "已关闭开机自动启动"
                                    };
                                    lock.autostart_feedback = Some((true, msg.into()));
                                }
                                Ok((Err(err), actual)) => {
                                    lock.settings_autostart = actual;
                                    lock.autostart_feedback = Some((false, err));
                                }
                                Err(err) => {
                                    lock.autostart_feedback =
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
                            lock.history_entries = entries;
                            lock.request_repaint();
                        }
                    }
                    GuiCommand::ToggleFavorite { hash_key } => {
                        if let Ok(new_fav) = cache.toggle_favorite(&hash_key) {
                            reload_history_entries(&cache, &state, Some((Some(&hash_key), new_fav)));
                        }
                    }
                    GuiCommand::DeleteHistoryEntry { hash_key } => {
                        let _ = cache.delete_entry(&hash_key);
                        reload_history_entries(&cache, &state, Some((Some(&hash_key), false)));
                    }
                    GuiCommand::ClearHistory { keep_favorites } => {
                        let _ = cache.clear_history(keep_favorites);
                        let fav_update = (!keep_favorites).then_some((None, false));
                        reload_history_entries(&cache, &state, fav_update);
                    }
                }
            }
        }
    }
}

async fn try_provider_translation(
    provider_name: &str,
    config: &AppConfig,
    req: &TranslationRequest,
    raw_text: &str,
    cache: &SQLiteCache,
    state: &Arc<Mutex<SharedPopupState>>,
    request_id: u64,
) -> Result<(crate::models::TranslationResult, String, bool), String> {
    if let Some((cached, hash_key, is_fav)) = cache.get_entry(req, provider_name) {
        println!("[Yanxi] 本地缓存命中: \"{}\"", cached.translated_text);
        return Ok((cached, hash_key, is_fav));
    }

    let provider_cfg = config
        .providers
        .get(provider_name)
        .ok_or_else(|| format!("找不到服务商 [{provider_name}] 配置"))?;

    let translator = create_translator(provider_cfg);
    let outcome = translator
        .translate_stream(req, |delta| {
            append_streaming_delta(state, request_id, raw_text, provider_name, delta);
        })
        .await;

    if !is_latest(state, request_id) {
        return Err("cancelled".into());
    }

    match outcome {
        Ok(res) if res.is_success() && !res.translated_text.trim().is_empty() => {
            println!(
                "[Yanxi] 翻译完成 [{:.0}ms]: \"{}\"",
                res.latency_ms, res.translated_text
            );
            let hash_key = cache.put(&res).unwrap_or_else(|| {
                SQLiteCache::compute_hash(
                    &res.original_text,
                    &res.source_lang,
                    &res.target_lang,
                    &res.provider,
                )
            });
            let is_fav = cache.is_favorite(&hash_key);
            Ok((res, hash_key, is_fav))
        }
        Ok(res) => {
            eprintln!("[Yanxi] 翻译失败: {}", res.translated_text);
            Err(res.translated_text)
        }
        Err(e) => {
            eprintln!("[Yanxi] 请求异常: {e}");
            Err(e.to_string())
        }
    }
}

pub(crate) async fn perform_translation(
    job: TranslationJob,
    config: AppConfig,
    cache: SQLiteCache,
    state: Arc<Mutex<SharedPopupState>>,
) {
    let TranslationJob {
        text,
        source_lang,
        target_lang,
        provider_name,
        request_id,
    } = job;
    let effective_target = if (source_lang == "auto" || source_lang == "zh-CN")
        && target_lang == "zh-CN"
        && text.chars().any(|c| ('\u{4e00}'..='\u{9fa5}').contains(&c))
    {
        "en"
    } else {
        target_lang.as_str()
    };
    let req = TranslationRequest::with_langs(&text, &source_lang, effective_target);

    if !is_latest(&state, request_id) {
        return;
    }

    let primary_err = match try_provider_translation(
        &provider_name,
        &config,
        &req,
        &text,
        &cache,
        &state,
        request_id,
    )
    .await
    {
        Ok((res, hash_key, is_fav)) => {
            publish_success(&state, request_id, res, hash_key, is_fav, None);
            return;
        }
        Err(err) => {
            if !is_latest(&state, request_id) {
                println!("[Yanxi] 丢弃过期翻译结果 (请求 #{request_id})");
                return;
            }
            err
        }
    };

    if let Some(ref fb_name) = config.fallback_provider {
        if fb_name != &provider_name && config.providers.contains_key(fb_name) {
            eprintln!(
                "[Yanxi] 主引擎 [{provider_name}] 失败，尝试自动回退至 [{fb_name}]: {primary_err}"
            );
            match try_provider_translation(
                fb_name,
                &config,
                &req,
                &text,
                &cache,
                &state,
                request_id,
            )
            .await
            {
                Ok((res, hash_key, is_fav)) => {
                    let notice = format!(
                        "{} 失败，已自动回退至 {}",
                        provider_display_name(&provider_name),
                        provider_display_name(fb_name),
                    );
                    publish_success(&state, request_id, res, hash_key, is_fav, Some(notice));
                    return;
                }
                Err(fb_err) => {
                    if !is_latest(&state, request_id) {
                        println!("[Yanxi] 丢弃过期回退结果 (请求 #{request_id})");
                        return;
                    }
                    publish_status(
                        &state,
                        request_id,
                        TranslationStatus::Error {
                            original_text: text,
                            message: format!(
                                "{primary_err}（自动回退至 {} 亦失败：{fb_err}）",
                                provider_display_name(fb_name)
                            ),
                        },
                    );
                    return;
                }
            }
        }
    }

    publish_status(
        &state,
        request_id,
        TranslationStatus::Error {
            original_text: text,
            message: primary_err,
        },
    );
}

fn spawn_translation_task(
    job: TranslationJob,
    config: &AppConfig,
    cache: &SQLiteCache,
    state: &Arc<Mutex<SharedPopupState>>,
) -> tokio::task::AbortHandle {
    if let Ok(mut lock) = state.lock() {
        lock.request_seq = job.request_id;
        lock.current_hash_key = None;
        lock.current_is_favorite = false;
        lock.fallback_notice = None;
        lock.request_repaint();
    }
    let state_task = Arc::clone(state);
    let cache_task = cache.clone();
    let config_task = config.clone();
    tokio::spawn(async move {
        perform_translation(job, config_task, cache_task, state_task).await;
    })
    .abort_handle()
}

fn append_streaming_delta(
    state: &Arc<Mutex<SharedPopupState>>,
    request_id: u64,
    original_text: &str,
    provider: &str,
    delta: &str,
) {
    if delta.is_empty() {
        return;
    }
    if let Ok(mut lock) = state.lock() {
        if lock.request_seq == request_id {
            lock.current_hash_key = None;
            lock.current_is_favorite = false;
            lock.fallback_notice = None;
            match &mut lock.status {
                TranslationStatus::Streaming { partial_text, .. } => {
                    partial_text.push_str(delta);
                }
                _ => {
                    lock.status = TranslationStatus::Streaming {
                        original_text: original_text.to_owned(),
                        partial_text: delta.to_owned(),
                        provider: provider.to_owned(),
                    };
                }
            }
            lock.request_repaint();
        }
    }
}

fn publish_success(
    state: &Arc<Mutex<SharedPopupState>>,
    request_id: u64,
    res: crate::models::TranslationResult,
    hash_key: String,
    is_favorite: bool,
    fallback_notice: Option<String>,
) {
    if let Ok(mut lock) = state.lock() {
        if lock.request_seq == request_id {
            lock.current_hash_key = Some(hash_key);
            lock.current_is_favorite = is_favorite;
            lock.fallback_notice = fallback_notice;
            lock.status = TranslationStatus::Success(res);
            lock.request_repaint();
        }
    }
}

fn publish_status(
    state: &Arc<Mutex<SharedPopupState>>,
    request_id: u64,
    status: TranslationStatus,
) {
    // Compare and publish under the same lock: an old request must not replace
    // the state after a newer request has become active.
    if let Ok(mut lock) = state.lock() {
        if lock.request_seq == request_id {
            lock.current_hash_key = None;
            lock.current_is_favorite = false;
            lock.fallback_notice = None;
            lock.status = status;
            lock.request_repaint();
        }
    }
}

fn reload_history_entries(
    cache: &SQLiteCache,
    state: &Arc<Mutex<SharedPopupState>>,
    fav_update: Option<(Option<&str>, bool)>,
) {
    let filter = state
        .lock()
        .ok()
        .map(|lock| (lock.history_only_favorites, lock.history_query.clone()));
    let Some((only_favorites, query)) = filter else {
        return;
    };
    let entries = cache.list_history(only_favorites, &query, 100);
    if let Ok(mut lock) = state.lock() {
        lock.history_entries = entries;
        if let Some((target_hk, new_fav)) = fav_update {
            if target_hk.is_none() || lock.current_hash_key.as_deref() == target_hk {
                lock.current_is_favorite = new_fav;
            }
        }
        lock.request_repaint();
    }
}

fn is_latest(state: &Arc<Mutex<SharedPopupState>>, request_id: u64) -> bool {
    state
        .lock()
        .map(|lock| lock.request_seq == request_id)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_translates_selection_then_hides_and_reopens_same_word() {
        let mut config = AppConfig::default();
        config.ui.start_hidden = true;
        let mut state = SharedPopupState::new(&config);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        apply_hotkey_selection(&mut state, Some(" Hello world "));
        assert!(state.is_visible);
        assert_eq!(state.edit_text, "Hello world");
        assert!(
            matches!(rx.try_recv().unwrap(), GuiCommand::Translate { text, .. } if text == "Hello world")
        );
        apply_hotkey_selection(&mut state, Some("Hello world"));
        assert!(!state.is_visible);
        assert!(rx.try_recv().is_err());
        apply_hotkey_selection(&mut state, Some("Hello world"));
        assert!(state.is_visible);
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::Translate { .. }
        ));
    }

    #[test]
    fn empty_selection_only_toggles_and_oversized_selection_does_not_send_request() {
        let mut state = SharedPopupState::new(&AppConfig::default());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        state.is_visible = false;
        apply_hotkey_selection(&mut state, None);
        assert!(state.is_visible);
        assert!(state.edit_text.is_empty());
        assert!(rx.try_recv().is_err());
        apply_hotkey_selection(&mut state, Some(&"中".repeat(3001)));
        assert!(matches!(state.status, TranslationStatus::Error { .. }));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn late_translation_does_not_replace_current_request() {
        let state = Arc::new(Mutex::new(SharedPopupState::new(&AppConfig::default())));
        state.lock().unwrap().request_seq = 2;
        let current = TranslationStatus::Loading {
            original_text: "latest".into(),
        };
        publish_status(&state, 2, current.clone());
        publish_status(
            &state,
            1,
            TranslationStatus::Error {
                original_text: "old".into(),
                message: "late error".into(),
            },
        );
        assert_eq!(state.lock().unwrap().status, current);
    }

    fn spawn_mock_http_server(status_line: &str, body: &str) -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status_line.to_string();
        let payload = body.to_string();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 2048];
                let _ = stream.read(&mut req_buf);
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://{addr}/v1")
    }

    #[test]
    fn primary_failure_auto_fallbacks_to_fallback_provider_without_mutating_active_provider() {
        use crate::config::ProviderConfig;
        use rusqlite::Connection;

        let fail_url = spawn_mock_http_server("500 Internal Server Error", r#"{"error":"boom"}"#);
        let ok_url = spawn_mock_http_server(
            "200 OK",
            r#"{"choices":[{"message":{"content":"回退译文"}}]}"#,
        );

        let mut config = AppConfig {
            active_provider: "deepseek".into(),
            fallback_provider: Some("custom".into()),
            ..AppConfig::default()
        };
        config.providers.insert(
            "deepseek".into(),
            ProviderConfig {
                name: "deepseek".into(),
                provider_type: "openai_compatible".into(),
                base_url: fail_url,
                api_key: "sk-fail".into(),
                model: "m1".into(),
                timeout_seconds: 5.0,
                system_prompt: "Translate".into(),
                stream: false,
            },
        );
        config.providers.insert(
            "custom".into(),
            ProviderConfig {
                name: "custom".into(),
                provider_type: "openai_compatible".into(),
                base_url: ok_url,
                api_key: "sk-ok".into(),
                model: "m2".into(),
                timeout_seconds: 5.0,
                system_prompt: "Translate".into(),
                stream: false,
            },
        );

        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let state = Arc::new(Mutex::new(SharedPopupState::new(&config)));
        state.lock().unwrap().request_seq = 1;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(perform_translation(
            TranslationJob {
                text: "hello".into(),
                source_lang: "en".into(),
                target_lang: "zh-CN".into(),
                provider_name: "deepseek".into(),
                request_id: 1,
            },
            config.clone(),
            cache.clone(),
            Arc::clone(&state),
        ));

        let locked = state.lock().unwrap();
        assert_eq!(config.active_provider, "deepseek");
        assert!(locked.fallback_notice.as_deref().unwrap().contains("DeepSeek"));
        assert!(matches!(
            &locked.status,
            TranslationStatus::Success(res)
                if res.provider == "custom" && res.translated_text == "回退译文"
        ));
        let cached = cache.get(
            &TranslationRequest::with_langs("hello", "en", "zh-CN"),
            "custom",
        );
        assert_eq!(cached.unwrap().translated_text, "回退译文");
    }
}
