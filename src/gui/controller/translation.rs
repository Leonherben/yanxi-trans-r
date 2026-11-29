use std::sync::{Arc, Mutex};

use crate::cache::SQLiteCache;
use crate::config::{AppConfig, provider_display_name};
use crate::gui::state::{SharedPopupState, TranslationStatus};
use crate::models::{PromptPreset, TranslationRequest};
use crate::translator::create_translator;

pub(crate) struct TranslationJob {
    pub text: String,
    pub source_lang: String,
    pub target_lang: String,
    pub provider_name: String,
    pub preset: PromptPreset,
    pub request_id: u64,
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
        preset,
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
    let req = TranslationRequest::with_langs(&text, &source_lang, effective_target)
        .with_preset(preset);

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
            finish_translation_success(&state, &cache, request_id, res, hash_key, is_fav, None);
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
        if fb_name != &provider_name {
            if let Some(fb_cfg) = config.providers.get(fb_name) {
                let block_microsoft_fallback =
                    req.preset.requires_llm() && fb_cfg.provider_type == "microsoft";
                if block_microsoft_fallback {
                    eprintln!(
                        "[Yanxi] 当前为 [{}] 场景，跳过回退至标准翻译引擎 [{fb_name}]",
                        req.preset.label()
                    );
                } else {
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
                            finish_translation_success(
                                &state,
                                &cache,
                                request_id,
                                res,
                                hash_key,
                                is_fav,
                                Some(notice),
                            );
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

pub(super) fn spawn_translation_task(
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

fn finish_translation_success(
    state: &Arc<Mutex<SharedPopupState>>,
    cache: &SQLiteCache,
    request_id: u64,
    res: crate::models::TranslationResult,
    hash_key: String,
    is_favorite: bool,
    fallback_notice: Option<String>,
) {
    let should_lookup_phonetic = res.phonetic.is_none()
        && crate::phonetic::normalize_english_word(&res.original_text).is_some();
    let original_for_ipa = res.original_text.clone();
    let hash_for_ipa = hash_key.clone();

    publish_success(state, request_id, res, hash_key, is_favorite, fallback_notice);

    if should_lookup_phonetic {
        let state_task = Arc::clone(state);
        let cache_task = cache.clone();
        tokio::spawn(async move {
            let fetched = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                crate::phonetic::fetch_english_phonetic(&original_for_ipa),
            )
            .await
            .ok()
            .flatten();
            if let Some(phonetic) = fetched {
                apply_phonetic_enrichment(
                    &state_task,
                    &cache_task,
                    request_id,
                    &hash_for_ipa,
                    &original_for_ipa,
                    phonetic,
                );
            }
        });
    }
}

pub(crate) fn apply_phonetic_enrichment(
    state: &Arc<Mutex<SharedPopupState>>,
    cache: &SQLiteCache,
    request_id: u64,
    hash_key: &str,
    original_text: &str,
    phonetic: String,
) {
    let _ = cache.update_phonetic(hash_key, &phonetic);
    if let Ok(mut lock) = state.lock() {
        if lock.request_seq == request_id {
            if let TranslationStatus::Success(ref mut current) = lock.status {
                if current.original_text == original_text && current.phonetic.is_none() {
                    current.phonetic = Some(phonetic);
                    lock.request_repaint();
                }
            }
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

fn is_latest(state: &Arc<Mutex<SharedPopupState>>, request_id: u64) -> bool {
    state
        .lock()
        .map(|lock| lock.request_seq == request_id)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::super::apply_hotkey_selection;
    use super::*;
    use crate::gui::state::GuiCommand;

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
                preset: PromptPreset::Translate,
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

    #[test]
    fn llm_preset_refuses_silent_microsoft_fallback_and_allows_openai_fallback() {
        use crate::config::ProviderConfig;
        use rusqlite::Connection;

        let fail_url = spawn_mock_http_server("500 Internal Server Error", r#"{"error":"boom"}"#);
        let mut config = AppConfig {
            active_provider: "deepseek".into(),
            fallback_provider: Some("microsoft".into()),
            ..AppConfig::default()
        };
        config.providers.insert(
            "deepseek".into(),
            ProviderConfig {
                name: "deepseek".into(),
                provider_type: "openai_compatible".into(),
                base_url: fail_url.clone(),
                api_key: "sk-fail".into(),
                model: "m1".into(),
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
                text: "transformer".into(),
                source_lang: "en".into(),
                target_lang: "zh-CN".into(),
                provider_name: "deepseek".into(),
                preset: PromptPreset::Academic,
                request_id: 1,
            },
            config.clone(),
            cache.clone(),
            Arc::clone(&state),
        ));
        assert!(matches!(
            state.lock().unwrap().status,
            TranslationStatus::Error { .. }
        ));

        let ok_url = spawn_mock_http_server(
            "200 OK",
            r#"{"choices":[{"message":{"content":"结构化解释"}}]}"#,
        );
        config.providers.insert(
            "deepseek".into(),
            ProviderConfig {
                name: "deepseek".into(),
                provider_type: "openai_compatible".into(),
                base_url: spawn_mock_http_server("500 Internal Server Error", r#"{"error":"boom"}"#),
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
        config.fallback_provider = Some("custom".into());
        state.lock().unwrap().request_seq = 2;
        rt.block_on(perform_translation(
            TranslationJob {
                text: "transformer".into(),
                source_lang: "en".into(),
                target_lang: "zh-CN".into(),
                provider_name: "deepseek".into(),
                preset: PromptPreset::Explain,
                request_id: 2,
            },
            config,
            cache,
            Arc::clone(&state),
        ));
        let locked = state.lock().unwrap();
        assert!(matches!(
            &locked.status,
            TranslationStatus::Success(res)
                if res.provider == "custom"
                    && res.preset == PromptPreset::Explain
                    && res.translated_text == "结构化解释"
        ));
    }

    #[test]
    fn async_phonetic_enrichment_updates_cache_and_active_result_but_ignores_stale_request() {
        use crate::models::TranslationResult;
        use rusqlite::Connection;

        let config = AppConfig::default();
        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let req = TranslationRequest::with_langs("serendipity", "en", "zh-CN");
        let res = TranslationResult {
            original_text: "serendipity".into(),
            translated_text: "意外发现珍奇事物的运气".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            provider: "microsoft".into(),
            latency_ms: 10.0,
            from_cache: false,
            phonetic: None,
            detected_lang: Some("en".into()),
            preset: PromptPreset::Translate,
        };
        let hk = cache.put(&res).unwrap();

        let state = Arc::new(Mutex::new(SharedPopupState::new(&config)));
        {
            let mut lock = state.lock().unwrap();
            lock.request_seq = 5;
            lock.status = TranslationStatus::Success(res);
        }

        // Stale request id should still persist to cache if desired, wait: state must NOT be overwritten.
        apply_phonetic_enrichment(
            &state,
            &cache,
            4,
            &hk,
            "serendipity",
            "/ˌsɛrənˈdɪpɪti/".into(),
        );
        assert!(matches!(
            &state.lock().unwrap().status,
            TranslationStatus::Success(r) if r.phonetic.is_none()
        ));

        // Matching request id updates in-place AND persists to cache.
        apply_phonetic_enrichment(
            &state,
            &cache,
            5,
            &hk,
            "serendipity",
            "英 /ˌserənˈdɪpəti/ · 美 /ˌserənˈdɪpəti/".into(),
        );
        assert!(matches!(
            &state.lock().unwrap().status,
            TranslationStatus::Success(r)
                if r.phonetic.as_deref() == Some("英 /ˌserənˈdɪpəti/ · 美 /ˌserənˈdɪpəti/")
        ));
        let reloaded = cache.get(&req, "microsoft").unwrap();
        assert_eq!(
            reloaded.phonetic.as_deref(),
            Some("英 /ˌserənˈdɪpəti/ · 美 /ˌserənˈdɪpəti/")
        );
    }
}
