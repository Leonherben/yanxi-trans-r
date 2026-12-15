use crate::cache::HistoryEntry;
use crate::config::{AppConfig, ProviderConfig, SelectionMode, ThemeMode};
use crate::export::ExportFormat;
use crate::models::{PromptPreset, TranslationResult};
use crate::selection::AutoSelectionGate;
use crate::tts::{Accent, TtsVoice};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

pub const AUTO_SHOW_HOTKEY_GRACE: Duration = Duration::from_millis(1000);
pub const HOTKEY_AUTO_DEDUP_WINDOW: Duration = Duration::from_millis(1000);
const HOTKEY_HIDE_AUTO_SUPPRESS_WINDOW: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShowOrigin {
    AutoSelection,
    Hotkey,
    #[default]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveView {
    #[default]
    Translator,
    History,
    Settings,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TranslationStatus {
    Idle,
    Loading {
        original_text: String,
    },
    Streaming {
        original_text: String,
        partial_text: String,
        provider: String,
        attempt_id: u64,
    },
    Success(TranslationResult),
    Error {
        original_text: String,
        message: String,
    },
}

#[derive(Debug, Clone)]
pub enum GuiCommand {
    Translate {
        text: String,
        source_lang: String,
        target_lang: String,
        provider: String,
        preset: PromptPreset,
        request_id: u64,
    },
    CancelTranslation {
        request_id: u64,
    },
    TestProvider {
        provider_name: String,
        provider_config: ProviderConfig,
    },
    PlayTts {
        text: String,
        voice: TtsVoice,
    },
    SaveConfig(AppConfig),
    SaveConfigWithFeedback(AppConfig),
    CommitHotkey(String),
    SetSelectionMode(SelectionMode),
    OpenSettings,
    RefreshAutostart,
    SetAutostart(bool),
    LoadHistory {
        only_favorites: bool,
        query: String,
    },
    ToggleFavorite {
        hash_key: String,
    },
    DeleteHistoryEntry {
        hash_key: String,
    },
    ClearHistory {
        keep_favorites: bool,
    },
    ExportFavorites {
        format: ExportFormat,
    },
    CopyFavoritesMarkdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportFeedback {
    pub ok: bool,
    pub message: String,
    pub path: Option<String>,
}

/// Draft form state and feedback owned by the Settings view.
#[derive(Debug, Clone)]
pub struct SettingsDraft {
    pub provider: String,
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub stream: bool,
    pub hotkey: String,
    pub autostart: bool,
    pub autostart_feedback: Option<(bool, String)>,
    pub theme: ThemeMode,
    pub font_size: f32,
    pub fallback_to_microsoft: bool,
    pub test_feedback: Option<(bool, String)>,
    /// Set by the hotkey registration callback, independently of config saving.
    pub hotkey_feedback: Option<(bool, String)>,
    /// Last hotkey confirmed by the global hotkey registration thread.
    pub committed_hotkey: String,
    /// Pending hotkey awaiting registration confirmation before persistence.
    pub pending_hotkey: Option<String>,
}

/// View state owned by the History & Favorites view.
#[derive(Debug, Clone, Default)]
pub struct HistoryState {
    pub entries: Vec<HistoryEntry>,
    pub only_favorites: bool,
    pub query: String,
    pub confirm_clear: bool,
    pub export_feedback: Option<ExportFeedback>,
}

#[derive(Clone)]
pub struct SharedPopupState {
    pub is_visible: bool,
    pub is_pinned: bool,
    pub selection_mode: SelectionMode,
    pub auto_selection_gate: Arc<AutoSelectionGate>,
    pub status: TranslationStatus,
    pub cursor_pos: (i32, i32),
    pub window_pos: Option<(f32, f32)>,
    pub window_size: (f32, f32),
    pub should_update_pos: bool,

    // 原文编辑与查词
    pub edit_text: String,

    // 提供商与语言
    pub active_provider: String,
    pub active_preset: PromptPreset,
    pub source_lang: String,
    pub target_lang: String,
    pub available_providers: Vec<String>,

    // 视图切换与子域状态
    pub active_view: ActiveView,
    pub settings: SettingsDraft,
    /// Transient notice shown when the active engine failed and auto-fallback succeeded.
    pub fallback_notice: Option<String>,

    // 历史与收藏状态
    pub current_hash_key: Option<String>,
    pub current_is_favorite: bool,
    pub history: HistoryState,

    // 交互与显示
    pub splitter_ratio: f32,
    pub only_translation: bool,
    pub copy_feedback_time: Option<Instant>,
    pub ctx: Option<eframe::egui::Context>,
    pub tx_command: Option<UnboundedSender<GuiCommand>>,
    pub tx_hotkey: Option<std::sync::mpsc::Sender<String>>,
    pub x11_window: Option<u32>,
    pub win32_hwnd: Option<isize>,
    pub visibility_gen: u64,
    pub pending_win32_show: Option<(u64, bool)>,
    pub pending_win32_quit: bool,
    pub screen_origin: (f32, f32),
    pub screen_size: (f32, f32),
    pub request_seq: u64,
    pub last_shown_at: Option<Instant>,
    pub last_show_origin: ShowOrigin,
    pub last_auto_show: Option<(String, Instant)>,
    pub last_hotkey_trigger: Option<(String, Instant)>,
    pub last_hotkey_hide: Option<(String, Instant)>,
    pub last_outside_dismiss_at: Option<Instant>,
    pub outside_dismiss_seq: u64,
    pub is_popup_open_in_ui: bool,
    pub focus_source_requested: bool,
}

impl SharedPopupState {
    pub fn new(config: &AppConfig) -> Self {
        let active_p = config.active_provider.clone();
        let p_cfg = config.providers.get(&active_p).cloned().unwrap_or_default();

        let mut available: Vec<String> = crate::translator::BUILTIN_PROVIDERS
            .iter()
            .map(|d| d.id.to_string())
            .collect();
        for k in config.providers.keys() {
            if !available.contains(k) {
                available.push(k.clone());
            }
        }

        let is_visible = !config.ui.start_hidden;
        let window_pos = if config.ui.pinned {
            config.ui.pinned_pos
        } else {
            None
        };
        let window_size = if config.ui.pinned {
            config
                .ui
                .pinned_size
                .map(|(w, h)| (w.max(380.0), h.max(220.0)))
                .unwrap_or((500.0, 320.0))
        } else {
            (500.0, 320.0)
        };

        let selection_mode = config.selection.get_mode();
        let auto_selection_gate = Arc::new(AutoSelectionGate::new(
            selection_mode,
            is_visible,
            config.ui.pinned,
        ));

        Self {
            is_visible,
            is_pinned: config.ui.pinned,
            selection_mode,
            auto_selection_gate,
            status: TranslationStatus::Idle,
            cursor_pos: (0, 0),
            window_pos,
            window_size,
            should_update_pos: false,
            edit_text: String::new(),
            active_provider: active_p.clone(),
            active_preset: PromptPreset::Translate,
            source_lang: config.source_lang.clone(),
            target_lang: config.target_lang.clone(),
            available_providers: available,
            active_view: ActiveView::Translator,
            settings: SettingsDraft {
                provider: active_p,
                api_key: p_cfg.api_key,
                base_url: p_cfg.base_url,
                model: p_cfg.model,
                stream: p_cfg.stream,
                hotkey: config.selection.hotkey.clone(),
                autostart: false,
                autostart_feedback: None,
                theme: config.ui.theme,
                font_size: config.ui.effective_font_size(),
                fallback_to_microsoft: config.fallback_provider.as_deref() == Some("microsoft"),
                test_feedback: None,
                hotkey_feedback: None,
                committed_hotkey: config.selection.hotkey.clone(),
                pending_hotkey: None,
            },
            fallback_notice: None,
            current_hash_key: None,
            current_is_favorite: false,
            history: HistoryState::default(),
            splitter_ratio: config.ui.splitter_ratio.clamp(0.2, 0.8),
            only_translation: false,
            copy_feedback_time: None,
            ctx: None,
            tx_command: None,
            tx_hotkey: None,
            x11_window: None,
            win32_hwnd: None,
            visibility_gen: 0,
            pending_win32_show: None,
            pending_win32_quit: false,
            screen_origin: (0.0, 0.0),
            screen_size: (1920.0, 1080.0),
            request_seq: 0,
            last_shown_at: is_visible.then(Instant::now),
            last_show_origin: ShowOrigin::Other,
            last_auto_show: None,
            last_hotkey_trigger: None,
            last_hotkey_hide: None,
            last_outside_dismiss_at: None,
            outside_dismiss_seq: 0,
            is_popup_open_in_ui: false,
            focus_source_requested: false,
        }
    }

    pub fn advance_request_seq(&mut self) -> u64 {
        self.request_seq = self.request_seq.wrapping_add(1);
        self.request_seq
    }

    pub fn cancel_in_flight_translation(&mut self) -> u64 {
        let was_in_flight = matches!(
            self.status,
            TranslationStatus::Loading { .. } | TranslationStatus::Streaming { .. }
        );
        let seq = self.advance_request_seq();
        if was_in_flight {
            if let Some(ref tx) = self.tx_command {
                let _ = tx.send(GuiCommand::CancelTranslation { request_id: seq });
            }
        }
        seq
    }

    pub fn clear_translation(&mut self) {
        self.cancel_in_flight_translation();
        self.edit_text.clear();
        self.current_hash_key = None;
        self.current_is_favorite = false;
        self.fallback_notice = None;
        self.status = TranslationStatus::Idle;
        self.request_repaint();
    }

    pub fn trigger_translate(&mut self, text: &str) {
        let provider = self.active_provider.clone();
        self.trigger_translate_with_provider(text, &provider);
    }

    pub fn trigger_translate_with_provider(&mut self, text: &str, provider: &str) {
        self.fallback_notice = None;
        let trimmed = match crate::selection::validate_selection_text(text) {
            Ok(text) => text,
            Err(message) => {
                self.cancel_in_flight_translation();
                self.current_hash_key = None;
                self.current_is_favorite = false;
                self.status = TranslationStatus::Error {
                    original_text: text.to_string(),
                    message,
                };
                self.request_repaint();
                return;
            }
        };

        let request_id = self.advance_request_seq();
        self.current_hash_key = None;
        self.current_is_favorite = false;
        self.status = TranslationStatus::Loading {
            original_text: trimmed.to_string(),
        };
        self.request_repaint();

        if let Some(ref tx) = self.tx_command {
            let _ = tx.send(GuiCommand::Translate {
                text: trimmed.to_string(),
                source_lang: self.source_lang.clone(),
                target_lang: self.target_lang.clone(),
                provider: provider.to_string(),
                preset: self.active_preset,
                request_id,
            });
        }
    }

    /// Reverse the actual translation direction, including automatic detection.
    /// A current successful translation becomes the input for the reverse query.
    pub fn swap_languages(&mut self) {
        let result = match &self.status {
            TranslationStatus::Success(result)
                if result.original_text.trim() == self.edit_text.trim() =>
            {
                Some(result.clone())
            }
            _ => None,
        };
        let source = if self.source_lang != "auto" {
            self.source_lang.clone()
        } else {
            result
                .as_ref()
                .and_then(|r| r.detected_lang.as_deref())
                .filter(|language| !language.is_empty() && *language != "auto")
                .map(normalize_language)
                .unwrap_or_else(|| infer_source_language(&self.edit_text, &self.target_lang))
        };
        let target = result
            .as_ref()
            .map(|r| r.target_lang.clone())
            .unwrap_or_else(|| {
                if self.target_lang == "auto" {
                    if source == "zh-CN" {
                        "en".into()
                    } else {
                        "zh-CN".into()
                    }
                } else if self.source_lang == "auto"
                    && self.target_lang == "zh-CN"
                    && source == "zh-CN"
                {
                    "en".into()
                } else {
                    self.target_lang.clone()
                }
            });
        self.source_lang = target;
        self.target_lang = source;
        if let Some(result) = result {
            if !result.translated_text.trim().is_empty() {
                self.edit_text = result.translated_text;
            }
        }
        self.request_repaint();
    }

    pub fn set_selection_mode(&mut self, mode: SelectionMode) {
        self.selection_mode = mode;
        self.auto_selection_gate.set_mode(mode);
    }

    pub fn set_hidden_initial(&mut self) {
        self.is_visible = false;
        self.visibility_gen = self.visibility_gen.wrapping_add(1);
        self.last_shown_at = None;
        self.last_auto_show = None;
        self.pending_win32_show = None;
        self.auto_selection_gate.set_visible(false);
        self.auto_selection_gate.clear_recent_dismiss();
    }

    pub fn queue_win32_show(&mut self, activate: bool) {
        self.pending_win32_show = Some((self.visibility_gen, activate));
    }

    pub fn apply_hotkey_registration_status(
        &mut self,
        ok: bool,
        hotkey: &str,
        message: String,
    ) -> Option<String> {
        self.settings.hotkey_feedback = Some((ok, message));
        if ok {
            if !hotkey.is_empty() {
                self.settings.committed_hotkey = hotkey.to_string();
            }
            if self.settings.pending_hotkey.as_deref() == Some(hotkey) {
                self.settings.pending_hotkey = None;
                return Some(hotkey.to_string());
            }
        } else if self.settings.pending_hotkey.as_deref() == Some(hotkey) {
            self.settings.pending_hotkey = None;
        }
        None
    }

    pub fn should_coalesce_tray_toggle(&self, now: Instant) -> bool {
        !self.is_visible
            && self
                .last_outside_dismiss_at
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(250))
    }

    pub fn toggle_pin(&mut self) {
        self.is_pinned = !self.is_pinned;
        // Discard any earlier automatic follow request. Manual movement remains available.
        self.should_update_pos = false;
        self.last_outside_dismiss_at = None;
        self.outside_dismiss_seq = self.outside_dismiss_seq.wrapping_add(1);
        self.auto_selection_gate.set_pinned(self.is_pinned);
        self.auto_selection_gate.clear_recent_dismiss();
        println!(
            "[Yanxi] {}",
            if self.is_pinned {
                "窗口已固定在最上方"
            } else {
                "窗口已取消固定"
            }
        );
        self.request_repaint();
    }

    pub fn mark_shown(&mut self, now: Instant) {
        self.mark_shown_with_origin(now, ShowOrigin::Other);
    }

    pub fn mark_shown_with_origin(&mut self, now: Instant, origin: ShowOrigin) {
        self.is_visible = true;
        self.visibility_gen = self.visibility_gen.wrapping_add(1);
        self.last_shown_at = Some(now);
        self.last_show_origin = origin;
        if origin != ShowOrigin::AutoSelection {
            self.last_auto_show = None;
        }
        self.last_outside_dismiss_at = None;
        self.outside_dismiss_seq = self.outside_dismiss_seq.wrapping_add(1);
        self.auto_selection_gate.set_visible(true);
        self.auto_selection_gate.clear_recent_dismiss();
    }

    pub fn record_auto_show(&mut self, text: &str, now: Instant) {
        self.last_auto_show = Some((text.to_owned(), now));
    }

    pub fn record_hotkey_trigger(&mut self, text: &str, now: Instant) {
        self.last_hotkey_trigger = Some((text.to_owned(), now));
        self.last_auto_show = None;
    }

    pub fn is_recent_auto_show(&self, text: &str, now: Instant) -> bool {
        self.last_show_origin == ShowOrigin::AutoSelection
            && self.last_auto_show.as_ref().is_some_and(|(shown_text, at)| {
                shown_text == text && now.saturating_duration_since(*at) < AUTO_SHOW_HOTKEY_GRACE
            })
    }

    pub fn should_skip_late_auto_selection(&self, text: &str, now: Instant) -> bool {
        if self.is_visible
            && self.edit_text == text
            && !matches!(
                self.status,
                TranslationStatus::Idle | TranslationStatus::Error { .. }
            )
            && self
                .last_hotkey_trigger
                .as_ref()
                .is_some_and(|(hk_text, at)| {
                    hk_text == text
                        && now.saturating_duration_since(*at) < HOTKEY_AUTO_DEDUP_WINDOW
                })
        {
            return true;
        }
        !self.is_visible
            && self
                .last_hotkey_hide
                .as_ref()
                .is_some_and(|(hidden_text, at)| {
                    hidden_text == text
                        && now.saturating_duration_since(*at) < HOTKEY_HIDE_AUTO_SUPPRESS_WINDOW
                })
    }

    pub fn hide_explicit(&mut self) {
        self.is_visible = false;
        self.visibility_gen = self.visibility_gen.wrapping_add(1);
        self.pending_win32_show = None;
        self.active_view = ActiveView::Translator;
        self.history.confirm_clear = false;
        self.last_auto_show = None;
        self.last_outside_dismiss_at = None;
        self.outside_dismiss_seq = self.outside_dismiss_seq.wrapping_add(1);
        self.auto_selection_gate.set_visible(false);
        self.auto_selection_gate.clear_recent_dismiss();
        self.request_repaint();
    }

    pub fn dismiss_from_outside(&mut self, now: Instant) {
        self.is_visible = false;
        self.visibility_gen = self.visibility_gen.wrapping_add(1);
        self.pending_win32_show = None;
        self.active_view = ActiveView::Translator;
        self.history.confirm_clear = false;
        self.last_auto_show = None;
        self.last_outside_dismiss_at = Some(now);
        self.outside_dismiss_seq = self.outside_dismiss_seq.wrapping_add(1);
        self.auto_selection_gate.set_visible(false);
        self.auto_selection_gate.mark_outside_dismiss(now);
        self.request_repaint();
    }

    pub fn should_dismiss_outside_click(
        &self,
        pos: (i32, i32),
        window_rect: Option<((f32, f32), (f32, f32))>,
        now: Instant,
    ) -> bool {
        if !self.is_visible
            || self.is_pinned
            || self.active_view != ActiveView::Translator
            || self.is_popup_open_in_ui
        {
            return false;
        }
        if self
            .last_shown_at
            .is_some_and(|shown| now.saturating_duration_since(shown) < Duration::from_millis(200))
        {
            return false;
        }
        let rect = window_rect.or_else(|| self.window_pos.map(|p| (p, self.window_size)));
        if let Some(((wx, wy), (ww, wh))) = rect {
            let px = pos.0 as f32;
            let py = pos.1 as f32;
            if px >= wx - 2.0 && px <= wx + ww + 2.0 && py >= wy - 2.0 && py <= wy + wh + 2.0 {
                return false;
            }
        }
        true
    }

    /// Returns true if an outside click dismissed an unpinned popup.
    pub fn handle_outside_click(
        &mut self,
        pos: (i32, i32),
        window_rect: Option<((f32, f32), (f32, f32))>,
        now: Instant,
    ) -> bool {
        if !self.should_dismiss_outside_click(pos, window_rect, now) {
            return false;
        }
        self.dismiss_from_outside(now);
        true
    }

    /// Schedule a deferred outside-click dismiss; any new selection before the
    /// timer fires bumps `outside_dismiss_seq` and cancels the hide seamlessly.
    pub fn schedule_outside_dismiss(
        &mut self,
        pos: (i32, i32),
        window_rect: Option<((f32, f32), (f32, f32))>,
        now: Instant,
    ) -> Option<u64> {
        if !self.should_dismiss_outside_click(pos, window_rect, now) {
            return None;
        }
        self.outside_dismiss_seq = self.outside_dismiss_seq.wrapping_add(1);
        Some(self.outside_dismiss_seq)
    }

    pub fn complete_scheduled_outside_dismiss(&mut self, seq: u64, now: Instant) -> bool {
        if self.outside_dismiss_seq != seq
            || !self.is_visible
            || self.is_pinned
            || self.active_view != ActiveView::Translator
            || self.is_popup_open_in_ui
        {
            return false;
        }
        self.dismiss_from_outside(now);
        true
    }

    pub fn request_history_load(&self) {
        if let Some(ref tx) = self.tx_command {
            let _ = tx.send(GuiCommand::LoadHistory {
                only_favorites: self.history.only_favorites,
                query: self.history.query.clone(),
            });
        }
    }

    pub fn restore_history_entry(&mut self, entry: &HistoryEntry) {
        self.cancel_in_flight_translation();
        self.edit_text = entry.original_text.clone();
        self.source_lang = entry.source_lang.clone();
        self.target_lang = entry.target_lang.clone();
        self.active_preset = entry.preset;
        self.status = TranslationStatus::Success(TranslationResult {
            original_text: entry.original_text.clone(),
            translated_text: entry.translated_text.clone(),
            source_lang: entry.source_lang.clone(),
            target_lang: entry.target_lang.clone(),
            provider: entry.provider.clone(),
            latency_ms: 0.0,
            from_cache: true,
            phonetic: entry.phonetic.clone(),
            detected_lang: entry.detected_lang.clone(),
            preset: entry.preset,
        });
        self.current_hash_key = Some(entry.hash_key.clone());
        self.current_is_favorite = entry.is_favorite;
        self.fallback_notice = None;
        self.active_view = ActiveView::Translator;
        self.history.confirm_clear = false;
        self.request_repaint();
    }

    pub fn clamp_window_to_bounds(
        pos: (f32, f32),
        size: (f32, f32),
        bounds: (f32, f32, f32, f32),
    ) -> ((f32, f32), (f32, f32)) {
        let (bx, by, bw, bh) = bounds;
        let max_w = (bw - 20.0).max(380.0);
        let max_h = (bh - 20.0).max(220.0);
        let w = size.0.clamp(380.0, max_w);
        let h = size.1.clamp(220.0, max_h);
        let x = pos.0.clamp(bx + 10.0, (bx + bw - w - 10.0).max(bx + 10.0));
        let y = pos.1.clamp(by + 10.0, (by + bh - h - 10.0).max(by + 10.0));
        ((x, y), (w, h))
    }

    pub fn play_tts(&self, text: &str, accent: Accent) {
        self.play_tts_voice(text, accent.into());
    }

    pub fn play_tts_voice(&self, text: &str, voice: TtsVoice) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(ref tx) = self.tx_command {
            let _ = tx.send(GuiCommand::PlayTts {
                text: trimmed.to_string(),
                voice,
            });
        }
    }

    pub fn update_hotkey(&mut self, new_hotkey: &str) {
        let trimmed = new_hotkey.trim().to_lowercase();
        self.settings.hotkey_feedback = None;
        self.settings.hotkey = trimmed.clone();
        if let Some(ref tx) = self.tx_hotkey {
            let _ = tx.send(trimmed);
        }
    }

    pub fn load_provider_settings(&mut self, config: &AppConfig, provider_name: &str) {
        self.settings.provider = provider_name.to_string();
        if let Some(cfg) = config.providers.get(provider_name) {
            self.settings.api_key = cfg.api_key.clone();
            self.settings.base_url = cfg.base_url.clone();
            self.settings.model = cfg.model.clone();
            self.settings.stream = cfg.stream;
        } else {
            self.settings.api_key.clear();
            self.settings.base_url.clear();
            self.settings.model.clear();
            self.settings.stream = true;
        }
        self.settings.hotkey = config.selection.hotkey.clone();
        self.settings.theme = config.ui.theme;
        self.settings.font_size = config.ui.effective_font_size();
        self.settings.fallback_to_microsoft = config.fallback_provider.as_deref() == Some("microsoft");
        self.settings.autostart_feedback = None;
        self.settings.test_feedback = None;
    }

    pub fn request_repaint(&self) {
        if let Some(ref c) = self.ctx {
            c.request_repaint();
        }
    }

    /// 根据光标绝对坐标计算浮窗最佳显示位置，并做屏幕防溢出碰撞检测
    pub fn compute_target_pos(
        cursor_x: i32,
        cursor_y: i32,
        win_w: f32,
        win_h: f32,
        screen_w: f32,
        screen_h: f32,
    ) -> (f32, f32) {
        Self::compute_target_pos_in_bounds(
            cursor_x,
            cursor_y,
            win_w,
            win_h,
            (0.0, 0.0, screen_w, screen_h),
        )
    }

    /// 在指定显示区域工作区边界 `(bounds_x, bounds_y, bounds_w, bounds_h)` 内计算弹窗位置
    pub fn compute_target_pos_in_bounds(
        cursor_x: i32,
        cursor_y: i32,
        win_w: f32,
        win_h: f32,
        bounds: (f32, f32, f32, f32),
    ) -> (f32, f32) {
        let (bounds_x, bounds_y, bounds_w, bounds_h) = bounds;
        let mut x = cursor_x as f32 + 12.0;
        let mut y = cursor_y as f32 + 16.0;
        let max_x = bounds_x + bounds_w - 20.0;
        let max_y = bounds_y + bounds_h - 40.0;

        if x + win_w > max_x {
            x = (cursor_x as f32 - win_w - 12.0).max(bounds_x + 10.0);
        }

        if y + win_h > max_y {
            y = (cursor_y as f32 - win_h - 16.0).max(bounds_y + 10.0);
        }

        (x, y)
    }
}

fn normalize_language(language: &str) -> String {
    match language.to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" | "zh-hans" => "zh-CN".into(),
        "zh-tw" | "zh-hant" => "zh-TW".into(),
        "en-us" | "en-gb" => "en".into(),
        _ => language.to_owned(),
    }
}

fn infer_source_language(text: &str, target: &str) -> String {
    // Cached results from upstream do not include detected_lang. Cover the
    // scripts we can identify directly; Latin text defaults to English.
    let language = if text.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c)) {
        "ja"
    } else if text.chars().any(|c| ('\u{ac00}'..='\u{d7af}').contains(&c)) {
        "ko"
    } else if text.chars().any(|c| ('\u{0400}'..='\u{04ff}').contains(&c)) {
        "ru"
    } else if text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
        || (text.trim().is_empty() && target == "en")
    {
        "zh-CN"
    } else {
        "en"
    };
    language.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translated_state(
        source: &str,
        target: &str,
        input: &str,
        output: &str,
        detected: Option<&str>,
    ) -> SharedPopupState {
        let mut state = SharedPopupState::new(&AppConfig::default());
        state.source_lang = source.into();
        state.target_lang = target.into();
        state.edit_text = input.into();
        state.status = TranslationStatus::Success(TranslationResult {
            original_text: input.into(),
            translated_text: output.into(),
            source_lang: source.into(),
            target_lang: target.into(),
            provider: "microsoft".into(),
            latency_ms: 0.0,
            from_cache: detected.is_none(),
            phonetic: None,
            detected_lang: detected.map(str::to_owned),
            preset: PromptPreset::Translate,
        });
        state
    }

    #[test]
    fn swap_auto_translation_reverses_text_and_request_direction() {
        let mut state = translated_state("auto", "zh-CN", "Hello world", "你好，世界", Some("en"));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        state.swap_languages();
        let text = state.edit_text.clone();
        state.trigger_translate(&text);
        assert!(matches!(rx.try_recv().unwrap(), GuiCommand::Translate {
            text, source_lang, target_lang, ..
        } if text == "你好，世界" && source_lang == "zh-CN" && target_lang == "en"));
    }

    #[test]
    fn swap_cached_chinese_translation_uses_actual_result_target() {
        let mut state = translated_state("auto", "en", "你好，世界", "Hello, world", None);
        state.target_lang = "zh-CN".into(); // UI auto-direction, actual API result is English.
        state.swap_languages();
        assert_eq!(
            (&*state.source_lang, &*state.target_lang, &*state.edit_text),
            ("en", "zh-CN", "Hello, world")
        );
    }

    #[test]
    fn swap_without_a_result_is_enabled_and_keeps_input() {
        let mut state = SharedPopupState::new(&AppConfig::default());
        state.swap_languages();
        assert_eq!((&*state.source_lang, &*state.target_lang), ("zh-CN", "en"));
        assert!(state.edit_text.is_empty());
        state.edit_text = "你好".into();
        state.swap_languages();
        assert_eq!(
            (&*state.source_lang, &*state.target_lang, &*state.edit_text),
            ("en", "zh-CN", "你好")
        );
    }

    #[test]
    fn pin_discards_pending_follow_and_preserves_geometry_through_toggle() {
        let mut state = SharedPopupState::new(&AppConfig::default());
        state.window_pos = Some((120.0, 260.0));
        state.window_size = (760.0, 560.0);
        state.should_update_pos = true;
        state.toggle_pin();
        assert!(state.is_pinned);
        assert!(!state.should_update_pos);
        assert_eq!(state.window_pos, Some((120.0, 260.0)));
        state.toggle_pin();
        assert!(!state.is_pinned);
        assert_eq!(state.window_size, (760.0, 560.0));
    }

    #[test]
    fn startup_visibility_follows_preference() {
        let mut config = AppConfig::default();
        assert!(SharedPopupState::new(&config).is_visible);
        config.ui.start_hidden = true;
        assert!(!SharedPopupState::new(&config).is_visible);
    }

    #[test]
    fn oversized_input_reports_error_without_dispatching_translation() {
        let mut state = SharedPopupState::new(&AppConfig::default());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.tx_command = Some(tx);
        state.trigger_translate(&"字".repeat(crate::selection::MAX_SELECTION_CHARS + 1));
        assert!(matches!(state.status, TranslationStatus::Error { .. }));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn new_hotkey_clears_registration_feedback() {
        let mut state = SharedPopupState::new(&AppConfig::default());
        assert!(state.settings.hotkey_feedback.is_none());
        state.settings.hotkey_feedback = Some((true, "old registration".into()));
        let (tx, rx) = std::sync::mpsc::channel();
        state.tx_hotkey = Some(tx);
        state.update_hotkey(" CTRL+ALT+T ");
        assert!(state.settings.hotkey_feedback.is_none());
        assert_eq!(rx.recv().unwrap(), "ctrl+alt+t");
    }

    #[test]
    fn target_pos_respects_negative_monitor_work_area_bounds() {
        // Secondary monitor to the left of primary: x in [-1920, 0), y in [0, 1040).
        let (x, y) = SharedPopupState::compute_target_pos_in_bounds(
            -100,
            950,
            500.0,
            320.0,
            (-1920.0, 0.0, 1920.0, 1040.0),
        );
        assert!(x >= -1910.0 && x + 500.0 <= -20.0, "x out of bounds: {x}");
        assert!(y >= 10.0 && y + 320.0 <= 1000.0, "y out of bounds: {y}");

        let (lx, ly) = SharedPopupState::compute_target_pos_in_bounds(
            -1900,
            20,
            500.0,
            320.0,
            (-1920.0, 0.0, 1920.0, 1040.0),
        );
        assert_eq!((lx, ly), (-1888.0, 36.0));
    }

    #[test]
    fn outside_click_hides_unpinned_after_grace_and_respects_exemptions() {
        let now = Instant::now();
        let mut state = SharedPopupState::new(&AppConfig::default());
        state.window_pos = Some((100.0, 100.0));
        state.window_size = (400.0, 300.0);
        state.mark_shown(now);

        // Grace period prevents immediate dismissal right after popup opens.
        assert!(!state.handle_outside_click((50, 50), None, now + Duration::from_millis(50)));
        assert!(state.is_visible);

        // Click inside popup bounds never dismisses.
        assert!(!state.handle_outside_click((200, 200), None, now + Duration::from_millis(300)));
        assert!(state.is_visible);

        // Settings view exempts outside clicks.
        state.active_view = ActiveView::Settings;
        assert!(!state.handle_outside_click((20, 20), None, now + Duration::from_millis(300)));
        state.active_view = ActiveView::Translator;

        // Open UI popup (e.g., language dropdown) exempts outside clicks.
        state.is_popup_open_in_ui = true;
        assert!(!state.handle_outside_click((20, 20), None, now + Duration::from_millis(300)));
        state.is_popup_open_in_ui = false;

        // Pinned window stays visible on outside clicks.
        state.toggle_pin();
        assert!(!state.handle_outside_click((20, 20), None, now + Duration::from_millis(300)));
        assert!(state.is_visible);

        // Unpinned outside click dismisses and records timestamp.
        state.toggle_pin();
        assert!(state.handle_outside_click((20, 20), None, now + Duration::from_millis(300)));
        assert!(!state.is_visible);
        assert!(state.last_outside_dismiss_at.is_some());
    }

    #[test]
    fn clamp_window_to_bounds_keeps_restored_pinned_window_on_screen() {
        let (pos, size) = SharedPopupState::clamp_window_to_bounds(
            (3000.0, 1800.0),
            (600.0, 400.0),
            (0.0, 0.0, 1920.0, 1080.0),
        );
        assert_eq!(size, (600.0, 400.0));
        assert!(pos.0 + size.0 <= 1910.0);
        assert!(pos.1 + size.1 <= 1070.0);
    }

    #[test]
    fn scheduled_outside_dismiss_is_cancelled_by_new_selection_and_fires_on_blank_click() {
        let now = Instant::now();
        let mut state = SharedPopupState::new(&AppConfig::default());
        state.window_pos = Some((100.0, 100.0));
        state.window_size = (400.0, 300.0);
        state.mark_shown(now);

        // First click in a double-click schedules dismissal.
        let seq1 = state
            .schedule_outside_dismiss((20, 20), None, now + Duration::from_millis(300))
            .expect("should schedule dismiss");

        // Second click produces a selection before the timer fires -> cancels seq1.
        state.mark_shown(now + Duration::from_millis(450));
        assert!(!state.complete_scheduled_outside_dismiss(seq1, now + Duration::from_millis(650)));
        assert!(state.is_visible);

        // Clicking blank space schedules seq2 and dismisses once the delay elapses.
        let seq2 = state
            .schedule_outside_dismiss((20, 20), None, now + Duration::from_millis(900))
            .expect("should schedule blank dismiss");
        assert!(state.complete_scheduled_outside_dismiss(seq2, now + Duration::from_millis(1250)));
        assert!(!state.is_visible);
    }

    #[test]
    fn state_transitions_keep_auto_selection_gate_in_sync() {
        let mut config = AppConfig::default();
        config.selection.set_mode(SelectionMode::Companion);
        config.ui.start_hidden = true;
        let mut state = SharedPopupState::new(&config);
        let gate = Arc::clone(&state.auto_selection_gate);
        let now = Instant::now();

        assert!(!gate.should_capture_auto_selection(now));

        state.mark_shown(now);
        assert!(gate.should_capture_auto_selection(now));

        state.hide_explicit();
        assert!(!gate.should_capture_auto_selection(now));

        state.mark_shown(now);
        state.dismiss_from_outside(now);
        assert!(gate.should_capture_auto_selection(now + Duration::from_millis(100)));
        assert!(!gate.should_capture_auto_selection(now + Duration::from_millis(800)));

        state.set_selection_mode(SelectionMode::Automatic);
        assert!(gate.should_capture_auto_selection(now + Duration::from_millis(800)));

        state.set_selection_mode(SelectionMode::Manual);
        assert!(!gate.should_capture_auto_selection(now + Duration::from_millis(800)));
    }

    #[test]
    fn hotkey_commit_only_after_registration_succeeds_and_allows_retry() {
        let config = AppConfig::default();
        let mut state = SharedPopupState::new(&config);
        assert_eq!(state.settings.committed_hotkey, "alt+q");

        // Request a new hotkey; committed_hotkey stays "alt+q" until confirmed.
        state.settings.pending_hotkey = Some("ctrl+alt+z".into());
        assert_eq!(
            state.apply_hotkey_registration_status(
                false,
                "ctrl+alt+z",
                "快捷键注册失败".into()
            ),
            None
        );
        assert_eq!(state.settings.committed_hotkey, "alt+q");
        assert_eq!(state.settings.pending_hotkey, None);
        assert_eq!(
            state.settings.hotkey_feedback,
            Some((false, "快捷键注册失败".into()))
        );

        // Retry the exact same combo after conflict is resolved.
        state.settings.pending_hotkey = Some("ctrl+alt+z".into());
        assert_eq!(
            state.apply_hotkey_registration_status(
                true,
                "ctrl+alt+z",
                "快捷键已就绪：ctrl+alt+z".into()
            ),
            Some("ctrl+alt+z".into())
        );
        assert_eq!(state.settings.committed_hotkey, "ctrl+alt+z");
        assert_eq!(state.settings.pending_hotkey, None);
    }

    #[test]
    fn tray_toggle_coalesces_immediately_after_outside_dismiss() {
        let mut config = AppConfig::default();
        config.ui.start_hidden = false;
        let mut state = SharedPopupState::new(&config);
        let t0 = Instant::now();
        state.mark_shown(t0);
        state.dismiss_from_outside(t0 + Duration::from_millis(200));

        assert!(state.should_coalesce_tray_toggle(t0 + Duration::from_millis(220)));
        assert!(!state.should_coalesce_tray_toggle(t0 + Duration::from_millis(500)));
    }
}
