use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::cache::SQLiteCache;
use crate::config::{AppConfig, provider_display_name};
use crate::dictionary::DictionaryService;
use crate::gui::state::{SharedPopupState, TranslationStatus};
use crate::models::{PromptPreset, TranslationRequest};
use crate::translator::{
    EnginePool, capabilities_for_type, find_configured_llm_provider, provider_supports_llm_presets,
};

const CIRCUIT_BREAKER_THRESHOLD: u32 = 2;
const CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
struct ProviderHealthState {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
}

/// Lightweight per-engine circuit breaker that temporarily deprioritizes
/// repeatedly failing or rate-limited providers during fallback routing.
#[derive(Clone, Default)]
pub(crate) struct ProviderHealthTracker {
    entries: Arc<Mutex<HashMap<String, ProviderHealthState>>>,
}

impl ProviderHealthTracker {
    pub fn record_success(&self, provider: &str) {
        if let Ok(mut map) = self.entries.lock() {
            map.remove(provider);
        }
    }

    pub fn record_failure(&self, provider: &str) {
        self.record_failure_at(provider, Instant::now());
    }

    fn record_failure_at(&self, provider: &str, now: Instant) {
        if let Ok(mut map) = self.entries.lock() {
            let entry = map.entry(provider.to_string()).or_default();
            entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
            if entry.consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
                entry.cooldown_until = Some(now + CIRCUIT_BREAKER_COOLDOWN);
            }
        }
    }

    pub fn is_in_cooldown(&self, provider: &str) -> bool {
        self.is_in_cooldown_at(provider, Instant::now())
    }

    fn is_in_cooldown_at(&self, provider: &str, now: Instant) -> bool {
        self.entries
            .lock()
            .ok()
            .and_then(|map| map.get(provider).and_then(|e| e.cooldown_until))
            .is_some_and(|until| now < until)
    }
}

/// Persistent translation router shared across the worker lifecycle.
/// Keeps HTTP/2 clients and provider sessions warm while routing across fallback chains.
#[derive(Clone)]
pub(crate) struct TranslationRouter {
    pool: EnginePool,
    health: ProviderHealthTracker,
    dictionary: DictionaryService,
}

impl Default for TranslationRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl TranslationRouter {
    pub fn new() -> Self {
        Self {
            pool: EnginePool::new(),
            health: ProviderHealthTracker::default(),
            dictionary: DictionaryService::disabled(),
        }
    }

    pub fn with_system_dictionary() -> Self {
        Self {
            pool: EnginePool::new(),
            health: ProviderHealthTracker::default(),
            dictionary: DictionaryService::system(),
        }
    }

    #[cfg(test)]
    pub fn with_dictionary(dictionary: DictionaryService) -> Self {
        Self {
            pool: EnginePool::new(),
            health: ProviderHealthTracker::default(),
            dictionary,
        }
    }

    pub fn engine_pool(&self) -> &EnginePool {
        &self.pool
    }

    #[cfg(test)]
    pub fn health(&self) -> &ProviderHealthTracker {
        &self.health
    }
}

pub(crate) struct TranslationJob {
    pub text: String,
    pub source_lang: String,
    pub target_lang: String,
    pub provider_name: String,
    pub preset: PromptPreset,
    pub request_id: u64,
}

struct ExecutionContext<'a> {
    config: &'a AppConfig,
    cache: &'a SQLiteCache,
    state: &'a Arc<Mutex<SharedPopupState>>,
    request_id: u64,
    attempt_id: u64,
}

enum ProviderAttemptOutcome {
    Cached {
        result: crate::models::TranslationResult,
        hash_key: String,
        is_favorite: bool,
    },
    Fresh(crate::models::TranslationResult),
}

impl TranslationRouter {
    async fn try_provider(
        &self,
        provider_name: &str,
        req: &TranslationRequest,
        raw_text: &str,
        ctx: &ExecutionContext<'_>,
    ) -> Result<ProviderAttemptOutcome, String> {
        if let Some((cached, hash_key, is_fav)) = ctx.cache.get_entry(req, provider_name) {
            println!("[Yanxi] 本地缓存命中: \"{}\"", cached.translated_text);
            return Ok(ProviderAttemptOutcome::Cached {
                result: cached,
                hash_key,
                is_favorite: is_fav,
            });
        }

        let provider_cfg = ctx
            .config
            .providers
            .get(provider_name)
            .ok_or_else(|| format!("找不到服务商 [{provider_name}] 配置"))?;

        let translator = self.pool.get_or_create(provider_cfg);
        let mut on_delta = |delta: &str| {
            append_streaming_delta(
                ctx.state,
                ctx.request_id,
                ctx.attempt_id,
                raw_text,
                provider_name,
                delta,
            );
        };
        let outcome = translator.translate_stream(req, &mut on_delta).await;

        if !is_latest(ctx.state, ctx.request_id) {
            return Err("cancelled".into());
        }

        match outcome {
            Ok(res) if res.is_success() && !res.translated_text.trim().is_empty() => {
                self.health.record_success(provider_name);
                println!(
                    "[Yanxi] 翻译完成 [{:.0}ms]: \"{}\"",
                    res.latency_ms, res.translated_text
                );
                Ok(ProviderAttemptOutcome::Fresh(res))
            }
            Ok(res) => {
                self.health.record_failure(provider_name);
                eprintln!("[Yanxi] 翻译失败: {}", res.translated_text);
                Err(res.translated_text)
            }
            Err(e) => {
                self.health.record_failure(provider_name);
                eprintln!("[Yanxi] 请求异常: {e}");
                Err(e.to_string())
            }
        }
    }
}

#[cfg(test)]
pub(crate) async fn perform_translation(
    job: TranslationJob,
    config: AppConfig,
    cache: SQLiteCache,
    state: Arc<Mutex<SharedPopupState>>,
) {
    let router = TranslationRouter::new();
    perform_translation_with_router(job, config, cache, state, router).await;
}

/// Determine whether input text is predominantly Chinese (ignoring Japanese kana / Korean Hangul
/// and tolerating inline English code identifiers inside Chinese developer sentences).
pub(crate) fn is_predominantly_chinese(text: &str) -> bool {
    let mut cjk_count = 0usize;
    let mut latin_count = 0usize;
    for c in text.chars() {
        if ('\u{3040}'..='\u{30ff}').contains(&c) || ('\u{ac00}'..='\u{d7af}').contains(&c) {
            return false;
        }
        if ('\u{4e00}'..='\u{9fff}').contains(&c) || ('\u{3400}'..='\u{4dbf}').contains(&c) {
            cjk_count += 1;
        } else if c.is_ascii_alphabetic() {
            latin_count += 1;
        }
    }
    cjk_count > 0 && cjk_count.saturating_mul(4) >= latin_count
}

/// Resolve the effective `(source_lang, target_lang)` pair from the text content:
/// - Explicit Chinese/English pairs (`en <-> zh-CN` or `zh-CN <-> en`) automatically orient
///   themselves so Chinese always translates to English and English always translates to Chinese.
/// - Default auto pairs (`target == "auto"` or legacy `auto -> zh-CN`) also auto-route
///   Chinese -> English (`en`) and English/other -> Chinese (`zh-CN`).
/// - Any other explicit language pair (`ja`, `fr`, `de`, `ko`, etc.) is honored as-is.
pub(crate) fn resolve_effective_lang_pair<'a>(
    text: &str,
    source_lang: &'a str,
    target_lang: &'a str,
) -> (&'a str, &'a str, bool) {
    let is_explicit_zh_en = matches!(
        (source_lang, target_lang),
        ("en", "zh-CN") | ("zh-CN", "en")
    );
    if is_explicit_zh_en {
        let (eff_src, eff_tgt) = if is_predominantly_chinese(text) {
            ("zh-CN", "en")
        } else {
            ("en", "zh-CN")
        };
        let flipped = eff_src != source_lang || eff_tgt != target_lang;
        return (eff_src, eff_tgt, flipped);
    }

    let use_default_bilingual = target_lang == "auto"
        || ((source_lang == "auto" || source_lang == "zh-CN") && target_lang == "zh-CN");
    if use_default_bilingual {
        let eff_tgt = if is_predominantly_chinese(text) {
            "en"
        } else {
            "zh-CN"
        };
        let eff_src = if source_lang == "zh-CN" && eff_tgt == "zh-CN" {
            "auto"
        } else {
            source_lang
        };
        (eff_src, eff_tgt, false)
    } else {
        (source_lang, target_lang, false)
    }
}

pub(crate) async fn perform_translation_with_router(
    job: TranslationJob,
    config: AppConfig,
    cache: SQLiteCache,
    state: Arc<Mutex<SharedPopupState>>,
    router: TranslationRouter,
) {
    let TranslationJob {
        text,
        source_lang,
        target_lang,
        provider_name,
        preset,
        request_id,
    } = job;
    let (effective_source, effective_target, flipped_zh_en) =
        resolve_effective_lang_pair(&text, &source_lang, &target_lang);

    if flipped_zh_en {
        if let Ok(mut lock) = state.lock() {
            if lock.request_seq == request_id {
                lock.source_lang = effective_source.to_string();
                lock.target_lang = effective_target.to_string();
                lock.request_repaint();
            }
        }
    }

    // If the user switched to an LLM scenario (Development/Academic/Polish/Explain) while the
    // active provider is a non-LLM engine (Microsoft/DeepL), auto-route to a configured LLM if
    // available; otherwise run standard translation with a clear non-blocking notice.
    let mut effective_provider = provider_name;
    let mut effective_preset = preset;
    let mut initial_notice: Option<String> = None;

    if preset.requires_llm() && !provider_supports_llm_presets(&config.providers, &effective_provider)
    {
        if let Some(llm_id) = find_configured_llm_provider(&config.providers) {
            initial_notice = Some(format!(
                "已自动使用 {} 执行「{}」场景",
                provider_display_name(&llm_id),
                preset.label()
            ));
            effective_provider = llm_id;
        } else {
            initial_notice = Some(format!(
                "「{}」场景需要大模型，当前使用{}输出（设置页可配置 DeepSeek / OpenAI / Claude）",
                preset.label(),
                provider_display_name(&effective_provider)
            ));
            effective_preset = PromptPreset::Translate;
        }
    }

    let req = TranslationRequest::with_langs(&text, effective_source, effective_target)
        .with_preset(effective_preset);

    if !is_latest(&state, request_id) {
        return;
    }

    // Single English word -> Chinese in standard Translate mode:
    // use the hybrid offline/online dictionary for multi-sense definitions + IPA.
    let should_use_dictionary = config.enable_word_dictionary
        && router.dictionary.is_enabled()
        && effective_preset == PromptPreset::Translate
        && crate::phonetic::is_english_source_eligible(effective_source, None)
        && matches!(effective_target, "zh-CN" | "zh-TW")
        && crate::phonetic::normalize_english_word(&text).is_some();

    if should_use_dictionary {
        if let Some((cached, hash_key, is_fav)) = cache.get_entry(&req, "dictionary") {
            println!("[Yanxi Dict] 本地缓存命中: \"{}\"", cached.original_text);
            finish_translation_outcome(
                &state,
                &cache,
                request_id,
                ProviderAttemptOutcome::Cached {
                    result: cached,
                    hash_key,
                    is_favorite: is_fav,
                },
                initial_notice,
            );
            return;
        }
        if let Some((entry, latency_ms)) = router.dictionary.lookup_english_word(&text, true).await
        {
            if !is_latest(&state, request_id) {
                return;
            }
            println!(
                "[Yanxi Dict] 词典命中 [{} {:.1}ms]: \"{}\"",
                entry.source, latency_ms, entry.word
            );
            let res = entry.into_translation_result(
                &text,
                effective_source,
                effective_target,
                latency_ms,
            );
            finish_translation_outcome(
                &state,
                &cache,
                request_id,
                ProviderAttemptOutcome::Fresh(res),
                initial_notice,
            );
            return;
        }
    }

    let primary_ctx = ExecutionContext {
        config: &config,
        cache: &cache,
        state: &state,
        request_id,
        attempt_id: 0,
    };

    let primary_err = match router
        .try_provider(&effective_provider, &req, &text, &primary_ctx)
        .await
    {
        Ok(outcome) => {
            finish_translation_outcome(&state, &cache, request_id, outcome, initial_notice);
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

    // Build capability-filtered fallback candidates, preferring healthy engines before cooled-down ones.
    // Always check against the user's ORIGINAL preset (`preset`), never the degraded `effective_preset`.
    let mut eligible_fallbacks: Vec<String> = config
        .fallback_chain_for(&effective_provider)
        .into_iter()
        .filter(|fb_name| {
            let Some(fb_cfg) = config.providers.get(fb_name) else {
                return false;
            };
            let caps = capabilities_for_type(&fb_cfg.provider_type);
            if preset.requires_llm() && !caps.llm_presets {
                eprintln!(
                    "[Yanxi] 当前为 [{}] 场景，跳过回退至非大模型引擎 [{fb_name}]",
                    preset.label()
                );
                return false;
            }
            true
        })
        .collect();

    // Order healthy fallback providers ahead of those currently in circuit-breaker cooldown.
    eligible_fallbacks.sort_by_key(|name| router.health.is_in_cooldown(name));

    let mut last_fb_error: Option<(String, String)> = None;
    for (attempt_id, fb_name) in (1_u64..).zip(eligible_fallbacks) {
        eprintln!(
            "[Yanxi] 主引擎 [{effective_provider}] 失败，尝试自动回退至 [{fb_name}]: {primary_err}"
        );
        if let Ok(mut lock) = state.lock() {
            if lock.request_seq != request_id {
                return;
            }
            lock.status = TranslationStatus::Loading {
                original_text: text.clone(),
            };
            lock.request_repaint();
        }
        let fb_ctx = ExecutionContext {
            config: &config,
            cache: &cache,
            state: &state,
            request_id,
            attempt_id,
        };
        match router.try_provider(&fb_name, &req, &text, &fb_ctx).await {
            Ok(outcome) => {
                let fb_notice = format!(
                    "{} 失败，已自动回退至 {}",
                    provider_display_name(&effective_provider),
                    provider_display_name(&fb_name),
                );
                let combined_notice = match initial_notice.as_deref() {
                    Some(init) => Some(format!("{init}；{fb_notice}")),
                    None => Some(fb_notice),
                };
                finish_translation_outcome(&state, &cache, request_id, outcome, combined_notice);
                return;
            }
            Err(fb_err) => {
                if !is_latest(&state, request_id) {
                    println!("[Yanxi] 丢弃过期回退结果 (请求 #{request_id})");
                    return;
                }
                last_fb_error = Some((fb_name, fb_err));
            }
        }
    }

    let final_message = match last_fb_error {
        Some((fb_name, fb_err)) => format!(
            "{primary_err}（自动回退至 {} 亦失败：{fb_err}）",
            provider_display_name(&fb_name)
        ),
        None => primary_err,
    };

    publish_status(
        &state,
        request_id,
        TranslationStatus::Error {
            original_text: text,
            message: final_message,
        },
    );
}

pub(super) fn spawn_translation_task(
    job: TranslationJob,
    config: &AppConfig,
    cache: &SQLiteCache,
    state: &Arc<Mutex<SharedPopupState>>,
    router: &TranslationRouter,
) -> tokio::task::AbortHandle {
    let state_task = Arc::clone(state);
    let cache_task = cache.clone();
    let config_task = config.clone();
    let router_task = router.clone();
    tokio::spawn(async move {
        perform_translation_with_router(job, config_task, cache_task, state_task, router_task)
            .await;
    })
    .abort_handle()
}

fn append_streaming_delta(
    state: &Arc<Mutex<SharedPopupState>>,
    request_id: u64,
    attempt_id: u64,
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
                TranslationStatus::Streaming {
                    partial_text,
                    attempt_id: active_attempt,
                    ..
                } if *active_attempt == attempt_id => {
                    partial_text.push_str(delta);
                }
                _ => {
                    lock.status = TranslationStatus::Streaming {
                        original_text: original_text.to_owned(),
                        partial_text: delta.to_owned(),
                        provider: provider.to_owned(),
                        attempt_id,
                    };
                }
            }
            lock.request_repaint();
        }
    }
}

fn finish_translation_outcome(
    state: &Arc<Mutex<SharedPopupState>>,
    cache: &SQLiteCache,
    request_id: u64,
    outcome: ProviderAttemptOutcome,
    fallback_notice: Option<String>,
) {
    let ipa_target = {
        let Ok(mut lock) = state.lock() else {
            return;
        };
        if lock.request_seq != request_id {
            return;
        }
        let (res, hash_key, is_favorite) = match outcome {
            ProviderAttemptOutcome::Cached {
                result,
                hash_key,
                is_favorite,
            } => (result, hash_key, is_favorite),
            ProviderAttemptOutcome::Fresh(res) => {
                let hash_key = cache.put(&res).unwrap_or_else(|| {
                    SQLiteCache::compute_hash_with_preset(
                        &res.original_text,
                        &res.source_lang,
                        &res.target_lang,
                        &res.provider,
                        res.preset,
                    )
                });
                let is_fav = cache.is_favorite(&hash_key);
                (res, hash_key, is_fav)
            }
        };

        let should_lookup_phonetic = res.phonetic.is_none()
            && crate::phonetic::is_english_source_eligible(
                &res.source_lang,
                res.detected_lang.as_deref(),
            )
            && crate::phonetic::normalize_english_word(&res.original_text).is_some();
        let ipa_target = should_lookup_phonetic
            .then(|| (hash_key.clone(), res.original_text.clone()));

        lock.current_hash_key = Some(hash_key);
        lock.current_is_favorite = is_favorite;
        lock.fallback_notice = fallback_notice;
        lock.status = TranslationStatus::Success(res);
        lock.request_repaint();
        ipa_target
    };

    if let Some((hash_for_ipa, original_for_ipa)) = ipa_target {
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
    if let Ok(mut lock) = state.lock() {
        if lock.request_seq == request_id {
            if let TranslationStatus::Success(ref mut current) = lock.status {
                if current.original_text == original_text && current.phonetic.is_none() {
                    let _ = cache.update_phonetic(hash_key, &phonetic);
                    current.phonetic = Some(phonetic);
                    lock.request_repaint();
                }
            }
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
    use crate::selection::SelectionCapture;

    #[test]
    fn shortcut_translates_selection_then_hides_and_reopens_same_word() {
        let mut config = AppConfig::default();
        config.ui.start_hidden = true;
        let mut state = SharedPopupState::new(&config);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        apply_hotkey_selection(&mut state, SelectionCapture::Selected(" Hello world ".into()));
        assert!(state.is_visible);
        assert_eq!(state.edit_text, "Hello world");
        assert!(
            matches!(rx.try_recv().unwrap(), GuiCommand::Translate { text, .. } if text == "Hello world")
        );
        apply_hotkey_selection(&mut state, SelectionCapture::Selected("Hello world".into()));
        assert!(!state.is_visible);
        assert!(rx.try_recv().is_err());
        apply_hotkey_selection(&mut state, SelectionCapture::Selected("Hello world".into()));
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
        apply_hotkey_selection(&mut state, SelectionCapture::Empty);
        assert!(state.is_visible);
        assert!(state.edit_text.is_empty());
        assert!(rx.try_recv().is_err());
        apply_hotkey_selection(
            &mut state,
            SelectionCapture::Selected("中".repeat(crate::selection::MAX_SELECTION_CHARS + 1)),
        );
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

    #[test]
    fn health_tracker_triggers_cooldown_after_threshold_and_resets_on_success() {
        let tracker = ProviderHealthTracker::default();
        let t0 = Instant::now();
        assert!(!tracker.is_in_cooldown_at("deepseek", t0));

        tracker.record_failure_at("deepseek", t0);
        assert!(!tracker.is_in_cooldown_at("deepseek", t0));

        tracker.record_failure_at("deepseek", t0);
        assert!(tracker.is_in_cooldown_at("deepseek", t0 + Duration::from_secs(1)));
        assert!(!tracker.is_in_cooldown_at("deepseek", t0 + CIRCUIT_BREAKER_COOLDOWN + Duration::from_secs(1)));

        tracker.record_success("deepseek");
        assert!(!tracker.is_in_cooldown_at("deepseek", t0 + Duration::from_secs(1)));
    }

    #[test]
    fn router_prefers_healthy_fallback_over_cooled_down_engine_in_chain() {
        use crate::config::ProviderConfig;
        use rusqlite::Connection;

        let fail_url = spawn_mock_http_server("500 Internal Server Error", r#"{"error":"boom"}"#);
        let ok_url = spawn_mock_http_server(
            "200 OK",
            r#"{"choices":[{"message":{"content":"健康回退译文"}}]}"#,
        );

        let mut config = AppConfig {
            active_provider: "deepseek".into(),
            fallback_provider: Some("openai".into()),
            fallback_providers: vec!["custom".into()],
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
            "openai".into(),
            ProviderConfig {
                name: "openai".into(),
                provider_type: "openai_compatible".into(),
                base_url: "http://127.0.0.1:1/v1".into(),
                api_key: "sk-down".into(),
                model: "m-down".into(),
                timeout_seconds: 1.0,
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

        let router = TranslationRouter::new();
        // Mark `openai` as unhealthy so router prioritizes `custom` first.
        router.health().record_failure("openai");
        router.health().record_failure("openai");
        assert!(router.health().is_in_cooldown("openai"));

        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let state = Arc::new(Mutex::new(SharedPopupState::new(&config)));
        state.lock().unwrap().request_seq = 1;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(perform_translation_with_router(
            TranslationJob {
                text: "resilient".into(),
                source_lang: "en".into(),
                target_lang: "zh-CN".into(),
                provider_name: "deepseek".into(),
                preset: PromptPreset::Translate,
                request_id: 1,
            },
            config,
            cache,
            Arc::clone(&state),
            router,
        ));

        let locked = state.lock().unwrap();
        assert!(matches!(
            &locked.status,
            TranslationStatus::Success(res)
                if res.provider == "custom" && res.translated_text == "健康回退译文"
        ));
    }

    #[test]
    fn default_bilingual_routing_detects_chinese_english_and_honors_explicit_targets() {
        // Default target = "auto": Chinese -> English, English -> Chinese.
        assert_eq!(
            resolve_effective_lang_pair("你好，世界", "auto", "auto"),
            ("auto", "en", false)
        );
        assert_eq!(
            resolve_effective_lang_pair("在 Rust 中使用 HashMap 缓存", "auto", "auto"),
            ("auto", "en", false)
        );
        assert_eq!(
            resolve_effective_lang_pair("Hello world", "auto", "auto"),
            ("auto", "zh-CN", false)
        );
        assert_eq!(
            resolve_effective_lang_pair("The word 你好 means hello in English", "auto", "auto"),
            ("auto", "zh-CN", false)
        );
        assert_eq!(
            resolve_effective_lang_pair("東京タワー", "auto", "auto"),
            ("auto", "zh-CN", false)
        );

        // Explicit en <-> zh-CN pairs auto-flip when input matches the target side.
        assert_eq!(
            resolve_effective_lang_pair("你好", "en", "zh-CN"),
            ("zh-CN", "en", true)
        );
        assert_eq!(
            resolve_effective_lang_pair("hello", "zh-CN", "en"),
            ("en", "zh-CN", true)
        );
        assert_eq!(
            resolve_effective_lang_pair("hello", "en", "zh-CN"),
            ("en", "zh-CN", false)
        );
        assert_eq!(
            resolve_effective_lang_pair("你好", "zh-CN", "en"),
            ("zh-CN", "en", false)
        );

        // Legacy default ("auto" -> "zh-CN") behaves identically.
        assert_eq!(
            resolve_effective_lang_pair("中文测试", "auto", "zh-CN"),
            ("auto", "en", false)
        );
        assert_eq!(
            resolve_effective_lang_pair("English text", "auto", "zh-CN"),
            ("auto", "zh-CN", false)
        );

        // Explicit non-zh/en target language is strictly preserved.
        assert_eq!(
            resolve_effective_lang_pair("你好", "auto", "ja"),
            ("auto", "ja", false)
        );
        assert_eq!(
            resolve_effective_lang_pair("Hello", "auto", "fr"),
            ("auto", "fr", false)
        );
        assert_eq!(
            resolve_effective_lang_pair("Bonjour", "auto", "en"),
            ("auto", "en", false)
        );
    }

    #[test]
    fn development_preset_on_microsoft_auto_routes_to_configured_llm_provider() {
        use crate::config::ProviderConfig;
        use rusqlite::Connection;

        let ok_url = spawn_mock_http_server(
            "200 OK",
            r#"{"choices":[{"message":{"content":"互斥锁死锁检测"}}]}"#,
        );

        let mut config = AppConfig {
            active_provider: "microsoft".into(),
            ..AppConfig::default()
        };
        config.providers.insert(
            "deepseek".into(),
            ProviderConfig {
                name: "deepseek".into(),
                provider_type: "openai_compatible".into(),
                base_url: ok_url,
                api_key: "sk-configured".into(),
                model: "deepseek-chat".into(),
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
                text: "Mutex deadlock detection".into(),
                source_lang: "auto".into(),
                target_lang: "auto".into(),
                provider_name: "microsoft".into(),
                preset: PromptPreset::Development,
                request_id: 1,
            },
            config,
            cache,
            Arc::clone(&state),
        ));

        let locked = state.lock().unwrap();
        assert!(
            locked
                .fallback_notice
                .as_deref()
                .unwrap_or("")
                .contains("开发")
        );
        assert!(matches!(
            &locked.status,
            TranslationStatus::Success(res)
                if res.provider == "deepseek"
                    && res.preset == PromptPreset::Development
                    && res.target_lang == "zh-CN"
                    && res.translated_text == "互斥锁死锁检测"
        ));
    }

    #[test]
    fn single_english_word_uses_dictionary_while_phrases_and_llm_presets_use_engine() {
        use crate::config::ProviderConfig;
        use rusqlite::{Connection, params};

        let dir = std::env::temp_dir().join(format!("yanxi_router_dict_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db_path = dir.join("dict.db");
        let _ = std::fs::remove_file(&db_path);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE stardict (
                    word TEXT PRIMARY KEY,
                    phonetic TEXT,
                    definition TEXT,
                    translation TEXT,
                    tag TEXT,
                    exchange TEXT
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO stardict (word, phonetic, definition, translation, tag, exchange)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    "bank",
                    "bæŋk",
                    "",
                    "n. 银行；河岸\nv. 把…存入银行；信赖",
                    "cet4",
                    "s:banks"
                ],
            )
            .unwrap();
        }

        let phrase_url = spawn_mock_http_server(
            "200 OK",
            r#"{"choices":[{"message":{"content":"银行账户"}}]}"#,
        );
        let mut config = AppConfig {
            active_provider: "custom".into(),
            ..AppConfig::default()
        };
        config.providers.insert(
            "custom".into(),
            ProviderConfig {
                name: "custom".into(),
                provider_type: "openai_compatible".into(),
                base_url: phrase_url,
                api_key: "sk-local".into(),
                model: "m1".into(),
                timeout_seconds: 5.0,
                system_prompt: "Translate".into(),
                stream: false,
            },
        );

        let router = TranslationRouter::with_dictionary(DictionaryService::from_local_path(
            db_path.clone(),
        ));
        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let state = Arc::new(Mutex::new(SharedPopupState::new(&config)));
        let rt = tokio::runtime::Runtime::new().unwrap();

        // 1. Single English word hits dictionary with multi-sense meanings + IPA.
        state.lock().unwrap().request_seq = 1;
        rt.block_on(perform_translation_with_router(
            TranslationJob {
                text: "bank".into(),
                source_lang: "auto".into(),
                target_lang: "auto".into(),
                provider_name: "custom".into(),
                preset: PromptPreset::Translate,
                request_id: 1,
            },
            config.clone(),
            cache.clone(),
            Arc::clone(&state),
            router.clone(),
        ));
        assert!(matches!(
            &state.lock().unwrap().status,
            TranslationStatus::Success(res)
                if res.provider == "dictionary"
                    && res.phonetic.as_deref() == Some("/bæŋk/")
                    && res.translated_text.contains("**n.** 银行；河岸")
                    && res.translated_text.contains("**v.** 把…存入银行")
        ));

        // 2. Multi-word phrase bypasses dictionary and uses the translation engine.
        state.lock().unwrap().request_seq = 2;
        rt.block_on(perform_translation_with_router(
            TranslationJob {
                text: "bank account".into(),
                source_lang: "auto".into(),
                target_lang: "auto".into(),
                provider_name: "custom".into(),
                preset: PromptPreset::Translate,
                request_id: 2,
            },
            config,
            cache,
            Arc::clone(&state),
            router,
        ));
        assert!(matches!(
            &state.lock().unwrap().status,
            TranslationStatus::Success(res)
                if res.provider == "custom" && res.translated_text == "银行账户"
        ));

        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_dir(&dir);
    }

    fn spawn_mock_sse_server(chunks: Vec<&'static str>) -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 2048];
                let _ = stream.read(&mut req_buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                );
                for chunk in chunks {
                    let _ = stream.write_all(chunk.as_bytes());
                    let _ = stream.flush();
                }
            }
        });
        format!("http://{addr}/v1")
    }

    #[test]
    fn early_sse_eof_does_not_cache_and_fallback_resets_streaming_buffer_with_attempt_id() {
        use crate::config::ProviderConfig;
        use rusqlite::Connection;

        // Primary streams "半截" then closes without [DONE] or finish_reason
        let eof_sse_url = spawn_mock_sse_server(vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"半截\"}}]}\n\n",
        ]);
        // Fallback streams "完整译文" and finishes with [DONE]
        let ok_sse_url = spawn_mock_sse_server(vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"完整\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"译文\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ]);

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
                base_url: eof_sse_url,
                api_key: "sk-1".into(),
                model: "m1".into(),
                timeout_seconds: 5.0,
                system_prompt: "Translate".into(),
                stream: true,
            },
        );
        config.providers.insert(
            "custom".into(),
            ProviderConfig {
                name: "custom".into(),
                provider_type: "openai_compatible".into(),
                base_url: ok_sse_url,
                api_key: "sk-2".into(),
                model: "m2".into(),
                timeout_seconds: 5.0,
                system_prompt: "Translate".into(),
                stream: true,
            },
        );

        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let state = Arc::new(Mutex::new(SharedPopupState::new(&config)));
        state.lock().unwrap().request_seq = 1;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(perform_translation(
            TranslationJob {
                text: "stream test".into(),
                source_lang: "en".into(),
                target_lang: "zh-CN".into(),
                provider_name: "deepseek".into(),
                preset: PromptPreset::Translate,
                request_id: 1,
            },
            config,
            cache.clone(),
            Arc::clone(&state),
        ));

        // Primary partial output must NOT be cached
        assert!(cache
            .get(
                &TranslationRequest::with_langs("stream test", "en", "zh-CN"),
                "deepseek",
            )
            .is_none());

        // Fallback output must NOT contain primary's "半截"
        let locked = state.lock().unwrap();
        assert!(matches!(
            &locked.status,
            TranslationStatus::Success(res)
                if res.provider == "custom" && res.translated_text == "完整译文"
        ));

        // Also verify attempt_id isolation directly on append_streaming_delta
        drop(locked);
        append_streaming_delta(&state, 1, 0, "x", "deepseek", "old-chunk");
        assert!(matches!(
            &state.lock().unwrap().status,
            TranslationStatus::Streaming { partial_text, provider, attempt_id: 0, .. }
                if partial_text == "old-chunk" && provider == "deepseek"
        ));
        append_streaming_delta(&state, 1, 1, "x", "custom", "fresh-chunk");
        assert!(matches!(
            &state.lock().unwrap().status,
            TranslationStatus::Streaming { partial_text, provider, attempt_id: 1, .. }
                if partial_text == "fresh-chunk" && provider == "custom"
        ));
    }

    #[test]
    fn degraded_llm_preset_still_refuses_microsoft_fallback_and_preserves_notice() {
        use crate::config::ProviderConfig;
        use rusqlite::Connection;

        let fail_url = spawn_mock_http_server("500 Internal Server Error", r#"{"error":"boom"}"#);
        let mut config = AppConfig {
            active_provider: "deepl".into(),
            fallback_provider: Some("microsoft".into()),
            ..AppConfig::default()
        };
        config.providers.insert(
            "deepl".into(),
            ProviderConfig {
                name: "deepl".into(),
                provider_type: "deepl".into(),
                base_url: fail_url,
                api_key: "deepl-key".into(),
                model: String::new(),
                timeout_seconds: 5.0,
                system_prompt: String::new(),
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
                provider_name: "deepl".into(),
                preset: PromptPreset::Academic,
                request_id: 1,
            },
            config,
            cache,
            Arc::clone(&state),
        ));

        // Even though effective_preset degraded to Translate, original preset was Academic,
        // so it must NOT fall back to microsoft.
        assert!(matches!(
            state.lock().unwrap().status,
            TranslationStatus::Error { .. }
        ));
    }

    #[test]
    fn explicit_non_english_source_bypasses_english_dictionary() {
        use crate::config::ProviderConfig;
        use rusqlite::{Connection, params};

        let dir = std::env::temp_dir().join(format!("yanxi_dict_bypass_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db_path = dir.join("dict.db");
        let _ = std::fs::remove_file(&db_path);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE stardict (
                    word TEXT PRIMARY KEY,
                    phonetic TEXT,
                    definition TEXT,
                    translation TEXT,
                    tag TEXT,
                    exchange TEXT
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO stardict (word, phonetic, definition, translation, tag, exchange)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params!["gift", "ɡɪft", "", "n. 礼物", "", ""],
            )
            .unwrap();
        }

        let ok_url = spawn_mock_http_server(
            "200 OK",
            r#"{"choices":[{"message":{"content":"毒药"}}]}"#,
        );
        let mut config = AppConfig {
            active_provider: "custom".into(),
            ..AppConfig::default()
        };
        config.providers.insert(
            "custom".into(),
            ProviderConfig {
                name: "custom".into(),
                provider_type: "openai_compatible".into(),
                base_url: ok_url,
                api_key: "sk-ok".into(),
                model: "m1".into(),
                timeout_seconds: 5.0,
                system_prompt: "Translate".into(),
                stream: false,
            },
        );

        let router = TranslationRouter::with_dictionary(DictionaryService::from_local_path(
            db_path.clone(),
        ));
        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let state = Arc::new(Mutex::new(SharedPopupState::new(&config)));
        state.lock().unwrap().request_seq = 1;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(perform_translation_with_router(
            TranslationJob {
                text: "Gift".into(),
                source_lang: "de".into(),
                target_lang: "zh-CN".into(),
                provider_name: "custom".into(),
                preset: PromptPreset::Translate,
                request_id: 1,
            },
            config,
            cache,
            Arc::clone(&state),
            router,
        ));

        assert!(matches!(
            &state.lock().unwrap().status,
            TranslationStatus::Success(res)
                if res.provider == "custom"
                    && res.translated_text == "毒药"
                    && res.phonetic.is_none()
        ));

        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn clear_history_restore_and_oversized_input_advance_request_seq_and_block_stale_cache_put() {
        use crate::cache::HistoryEntry;
        use crate::models::TranslationResult;
        use rusqlite::Connection;

        let config = AppConfig::default();
        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let state = Arc::new(Mutex::new(SharedPopupState::new(&config)));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.lock().unwrap().tx_command = Some(tx);

        // 1. Trigger translate assigns request_id immediately
        state.lock().unwrap().trigger_translate("hello");
        let seq1 = state.lock().unwrap().request_seq;
        assert_eq!(seq1, 1);
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::Translate { request_id: 1, .. }
        ));

        // 2. Clear advances request_seq and sends CancelTranslation
        state.lock().unwrap().clear_translation();
        let seq2 = state.lock().unwrap().request_seq;
        assert_eq!(seq2, 2);
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::CancelTranslation { request_id: 2 }
        ));

        // 3. Stale outcome with request_id=1 must NOT write to cache or overwrite UI
        let stale_res = TranslationResult {
            original_text: "hello".into(),
            translated_text: "陈旧结果".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            provider: "custom".into(),
            latency_ms: 1.0,
            from_cache: false,
            phonetic: None,
            detected_lang: None,
            preset: PromptPreset::Translate,
        };
        finish_translation_outcome(
            &state,
            &cache,
            1,
            ProviderAttemptOutcome::Fresh(stale_res),
            None,
        );
        assert_eq!(state.lock().unwrap().status, TranslationStatus::Idle);
        assert!(cache
            .get(&TranslationRequest::with_langs("hello", "en", "zh-CN"), "custom")
            .is_none());

        // 4. History restore also cancels in-flight translation (advances request_seq)
        state.lock().unwrap().restore_history_entry(&HistoryEntry {
            hash_key: "k1".into(),
            original_text: "hist".into(),
            translated_text: "历史".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            provider: "custom".into(),
            latency_ms: 1.0,
            is_favorite: false,
            access_count: 1,
            last_accessed_at: "2026-01-01".into(),
            phonetic: None,
            detected_lang: Some("en".into()),
            preset: PromptPreset::Translate,
        });
        assert_eq!(state.lock().unwrap().request_seq, 3);
        assert!(rx.try_recv().is_err());

        // 5. Oversized input error after an active Loading state cancels in-flight translation
        state.lock().unwrap().trigger_translate("active");
        assert_eq!(state.lock().unwrap().request_seq, 4);
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::Translate { request_id: 4, .. }
        ));
        state
            .lock()
            .unwrap()
            .trigger_translate(&"a".repeat(crate::selection::MAX_SELECTION_CHARS + 1));
        assert_eq!(state.lock().unwrap().request_seq, 5);
        assert!(matches!(
            rx.try_recv().unwrap(),
            GuiCommand::CancelTranslation { request_id: 5 }
        ));
    }
}
