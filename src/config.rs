use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub name: String,
    pub provider_type: String, // "microsoft" | "openai_compatible"
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub timeout_seconds: f64,
    pub system_prompt: String,
    #[serde(default = "default_stream_enabled")]
    pub stream: bool,
}

fn default_stream_enabled() -> bool {
    true
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            name: "microsoft".into(),
            provider_type: "microsoft".into(),
            base_url: "".into(),
            api_key: "".into(),
            model: "".into(),
            timeout_seconds: 10.0,
            system_prompt: "You are a professional, accurate translator. Translate the input text naturally into the requested target language. Output ONLY the translated result without any quotes, conversational filler, or commentary.".into(),
            stream: default_stream_enabled(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SelectionMode {
    Automatic, // 划选即翻译：任意划选自动弹窗显示在词下方
    #[default]
    Companion, // 按需划词 (默认)：平时静默仅热键唤醒，弹窗打开后选词自动连续翻译
    Manual,    // 手动模式：划选不弹窗
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectionConfig {
    pub enable_x11_primary: bool,
    pub auto_popup_on_selection: bool,
    #[serde(default)]
    pub auto_popup_only_when_visible: bool,
    #[serde(default)]
    pub mode: SelectionMode,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    pub debounce_ms: u64,
}

fn default_hotkey() -> String {
    "alt+q".into()
}

impl Default for SelectionConfig {
    fn default() -> Self {
        Self {
            enable_x11_primary: true,
            auto_popup_on_selection: true,
            auto_popup_only_when_visible: true,
            mode: SelectionMode::Companion,
            hotkey: default_hotkey(),
            debounce_ms: 150,
        }
    }
}

impl SelectionConfig {
    pub fn get_mode(&self) -> SelectionMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: SelectionMode) {
        self.mode = mode;
        match mode {
            SelectionMode::Manual => {
                self.auto_popup_on_selection = false;
                self.auto_popup_only_when_visible = false;
            }
            SelectionMode::Companion => {
                self.auto_popup_on_selection = true;
                self.auto_popup_only_when_visible = true;
            }
            SelectionMode::Automatic => {
                self.auto_popup_on_selection = true;
                self.auto_popup_only_when_visible = false;
            }
        }
    }
}

pub fn provider_display_name(provider: &str) -> &'static str {
    match provider {
        "microsoft" => "微软翻译",
        "deepseek" => "DeepSeek",
        "openai" => "OpenAI",
        "zhipu" => "智谱GLM",
        "custom" => "本地Ollama",
        _ => "自定义",
    }
}

pub const CONFIG_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UIConfig {
    #[serde(default = "default_splitter_ratio")]
    pub splitter_ratio: f32,
    #[serde(default)]
    pub start_hidden: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub pinned_pos: Option<(f32, f32)>,
    #[serde(default)]
    pub pinned_size: Option<(f32, f32)>,
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
}

fn default_splitter_ratio() -> f32 {
    0.33
}

fn default_font_size() -> f32 {
    16.0
}

impl UIConfig {
    pub fn effective_font_size(&self) -> f32 {
        self.font_size.clamp(12.0, 20.0)
    }
}

impl Default for UIConfig {
    fn default() -> Self {
        Self {
            splitter_ratio: default_splitter_ratio(),
            start_hidden: false,
            pinned: false,
            pinned_pos: None,
            pinned_size: None,
            theme: ThemeMode::default(),
            font_size: default_font_size(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub schema_version: u32,
    pub active_provider: String,
    #[serde(default = "default_source_lang")]
    pub source_lang: String,
    pub target_lang: String,
    pub providers: HashMap<String, ProviderConfig>,
    pub selection: SelectionConfig,
    #[serde(default)]
    pub ui: UIConfig,
    #[serde(default)]
    pub fallback_provider: Option<String>,
}

fn default_source_lang() -> String {
    "auto".into()
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut providers = HashMap::new();

        // 1. 微软官方 Edge/Bing 免 Key 极速通道 (默认推荐)
        providers.insert(
            "microsoft".into(),
            ProviderConfig {
                name: "microsoft".into(),
                provider_type: "microsoft".into(),
                base_url: "https://cn.bing.com".into(),
                api_key: "".into(),
                model: "".into(),
                timeout_seconds: 8.0,
                system_prompt: "".into(),
                stream: false,
            },
        );

        // 2. DeepSeek 大模型翻译
        providers.insert(
            "deepseek".into(),
            ProviderConfig {
                name: "deepseek".into(),
                provider_type: "openai_compatible".into(),
                base_url: "https://api.deepseek.com/v1".into(),
                api_key: "".into(),
                model: "deepseek-chat".into(),
                timeout_seconds: 15.0,
                system_prompt: "You are a professional translator. Translate into the target language naturally, concisely and accurately without any markdown wrappers or quotes.".into(),
                stream: true,
            },
        );

        // 3. OpenAI 兼容协议
        providers.insert(
            "openai".into(),
            ProviderConfig {
                name: "openai".into(),
                provider_type: "openai_compatible".into(),
                base_url: "https://api.openai.com/v1".into(),
                api_key: "".into(),
                model: "gpt-4o-mini".into(),
                timeout_seconds: 15.0,
                system_prompt: "You are a professional translator. Translate into the target language accurately and concisely.".into(),
                stream: true,
            },
        );

        // 4. 智谱 GLM 大模型
        providers.insert(
            "zhipu".into(),
            ProviderConfig {
                name: "zhipu".into(),
                provider_type: "openai_compatible".into(),
                base_url: "https://open.bigmodel.cn/api/paas/v4".into(),
                api_key: "".into(),
                model: "glm-4-flash".into(),
                timeout_seconds: 15.0,
                system_prompt:
                    "You are a professional translator. Translate naturally and concisely.".into(),
                stream: true,
            },
        );

        // 5. 本地 Ollama 模型
        providers.insert(
            "custom".into(),
            ProviderConfig {
                name: "custom".into(),
                provider_type: "openai_compatible".into(),
                base_url: "http://localhost:11434/v1".into(),
                api_key: "ollama".into(),
                model: "qwen2.5:1.5b".into(),
                timeout_seconds: 20.0,
                system_prompt:
                    "You are a professional translator. Translate naturally and concisely.".into(),
                stream: true,
            },
        );

        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            active_provider: "microsoft".into(),
            source_lang: "auto".into(),
            target_lang: "zh-CN".into(),
            providers,
            selection: SelectionConfig::default(),
            ui: UIConfig::default(),
            fallback_provider: None,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        let dir = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("yanxi");
        let _ = fs::create_dir_all(&dir);
        dir.join("config.json")
    }

    pub fn parse_and_migrate(content: &str) -> Result<(Self, bool), serde_json::Error> {
        let raw: serde_json::Value = serde_json::from_str(content)?;
        let mut config: Self = serde_json::from_value(raw.clone())?;
        let mut needs_save = false;

        if config.schema_version < CONFIG_SCHEMA_VERSION {
            needs_save = true;
            let has_explicit_mode = raw
                .get("selection")
                .and_then(|s| s.get("mode"))
                .is_some_and(|v| !v.is_null());
            let resolved_mode = if has_explicit_mode {
                config.selection.mode
            } else if !config.selection.auto_popup_on_selection {
                SelectionMode::Manual
            } else if !config.selection.auto_popup_only_when_visible {
                SelectionMode::Automatic
            } else {
                SelectionMode::Companion
            };
            config.selection.set_mode(resolved_mode);
            config.ui.font_size = config.ui.effective_font_size();
            config.schema_version = CONFIG_SCHEMA_VERSION;
        } else {
            let clamped = config.ui.effective_font_size();
            if (clamped - config.ui.font_size).abs() > f32::EPSILON {
                config.ui.font_size = clamped;
                needs_save = true;
            }
        }

        let default_cfg = Self::default();
        for (k, v) in default_cfg.providers {
            if let std::collections::hash_map::Entry::Vacant(entry) = config.providers.entry(k) {
                entry.insert(v);
                needs_save = true;
            }
        }

        Ok((config, needs_save))
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if path.exists() {
            if let Ok(content) = fs::read_to_string(&path) {
                match Self::parse_and_migrate(&content) {
                    Ok((config, needs_save)) => {
                        if needs_save {
                            let _ = config.save();
                        }
                        return config;
                    }
                    Err(e) => {
                        let backup = path.with_extension("json.bak");
                        let _ = fs::copy(&path, &backup);
                        eprintln!(
                            "⚠️ 配置文件解析失败: {e}；原文件已备份至 {}，本次将使用默认配置且不会覆盖原文件。",
                            backup.display()
                        );
                        return Self::default();
                    }
                }
            }
        }
        let default_config = Self::default();
        let _ = default_config.save();
        default_config
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn get_active_provider_config(&self) -> ProviderConfig {
        self.providers
            .get(&self.active_provider)
            .cloned()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = AppConfig::default();
        assert_eq!(config.selection.hotkey, "alt+q");
        assert_eq!(config.selection.get_mode(), SelectionMode::Companion);
        assert!(config.selection.auto_popup_only_when_visible);
        assert_eq!(config.ui.splitter_ratio, 0.33);
        assert!(!config.ui.start_hidden);
        assert_eq!(config.active_provider, "microsoft");
        assert_eq!(config.source_lang, "auto");
        assert_eq!(config.target_lang, "zh-CN");
    }
}

#[cfg(test)]
mod ui_compatibility_tests {
    use super::*;

    #[test]
    fn legacy_configs_keep_their_ratio_and_start_visible() {
        let mut value = serde_json::to_value(AppConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("ui");
        let config: AppConfig = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(config.ui.splitter_ratio, 0.33);
        assert!(!config.ui.start_hidden);
        value["ui"] = serde_json::json!({"splitter_ratio": 0.61});
        let config: AppConfig = serde_json::from_value(value).unwrap();
        assert_eq!(config.ui.splitter_ratio, 0.61);
        assert!(!config.ui.start_hidden);
    }

    #[test]
    fn hidden_preference_round_trips() {
        let mut config = AppConfig::default();
        config.ui.start_hidden = true;
        let loaded: AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert!(loaded.ui.start_hidden);
    }

    #[test]
    fn pin_preference_defaults_for_legacy_and_round_trips() {
        let mut value = serde_json::to_value(AppConfig::default()).unwrap();
        value["ui"].as_object_mut().unwrap().remove("pinned");
        value["ui"].as_object_mut().unwrap().remove("pinned_pos");
        value["ui"].as_object_mut().unwrap().remove("pinned_size");
        let legacy: AppConfig = serde_json::from_value(value).unwrap();
        assert!(!legacy.ui.pinned);
        assert!(legacy.ui.pinned_pos.is_none());
        assert!(legacy.ui.pinned_size.is_none());

        let mut config = AppConfig::default();
        config.ui.pinned = true;
        config.ui.pinned_pos = Some((120.0, 240.0));
        config.ui.pinned_size = Some((520.0, 360.0));
        let loaded: AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert!(loaded.ui.pinned);
        assert_eq!(loaded.ui.pinned_pos, Some((120.0, 240.0)));
        assert_eq!(loaded.ui.pinned_size, Some((520.0, 360.0)));
    }

    #[test]
    fn legacy_provider_config_defaults_stream_to_true() {
        let legacy_json = serde_json::json!({
            "name": "deepseek",
            "provider_type": "openai_compatible",
            "base_url": "https://api.deepseek.com/v1",
            "api_key": "sk-test",
            "model": "deepseek-chat",
            "timeout_seconds": 15.0,
            "system_prompt": "Translate"
        });
        let parsed: ProviderConfig = serde_json::from_value(legacy_json).unwrap();
        assert!(parsed.stream);
    }

    #[test]
    fn migrates_v0_config_infers_mode_from_legacy_booleans_and_clamps_font_size() {
        let cases = [
            (false, false, SelectionMode::Manual),
            (true, false, SelectionMode::Automatic),
            (true, true, SelectionMode::Companion),
        ];
        for (auto_popup, only_visible, expected_mode) in cases {
            let legacy = serde_json::json!({
                "active_provider": "microsoft",
                "target_lang": "zh-CN",
                "providers": AppConfig::default().providers,
                "selection": {
                    "enable_x11_primary": true,
                    "auto_popup_on_selection": auto_popup,
                    "auto_popup_only_when_visible": only_visible,
                    "hotkey": "alt+q",
                    "debounce_ms": 150
                },
                "ui": {
                    "splitter_ratio": 0.4,
                    "font_size": 30.0
                }
            });
            let raw = serde_json::to_string(&legacy).unwrap();
            let (migrated, needs_save) = AppConfig::parse_and_migrate(&raw).unwrap();
            assert!(needs_save);
            assert_eq!(migrated.schema_version, CONFIG_SCHEMA_VERSION);
            assert_eq!(migrated.selection.get_mode(), expected_mode);
            assert_eq!(migrated.ui.theme, ThemeMode::System);
            assert_eq!(migrated.ui.font_size, 20.0);
            assert!(migrated.fallback_provider.is_none());
        }

        let small = serde_json::json!({
            "active_provider": "microsoft",
            "target_lang": "zh-CN",
            "providers": AppConfig::default().providers,
            "selection": {
                "enable_x11_primary": true,
                "auto_popup_on_selection": true,
                "debounce_ms": 150
            },
            "ui": { "font_size": 6.0 }
        });
        let (migrated_small, _) =
            AppConfig::parse_and_migrate(&serde_json::to_string(&small).unwrap()).unwrap();
        assert_eq!(migrated_small.ui.font_size, 12.0);
    }

    #[test]
    fn v1_config_loads_idempotently_without_dirty_save() {
        let cfg = AppConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let (parsed, needs_save) = AppConfig::parse_and_migrate(&json).unwrap();
        assert!(!needs_save);
        assert_eq!(parsed.schema_version, CONFIG_SCHEMA_VERSION);
        assert_eq!(parsed.ui.font_size, 16.0);
        assert_eq!(parsed.ui.theme, ThemeMode::System);
        assert!(parsed.fallback_provider.is_none());
    }
}
