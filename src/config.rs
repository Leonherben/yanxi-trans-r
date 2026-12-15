use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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
    if provider == "dictionary" {
        return "英汉词典";
    }
    crate::translator::provider_descriptor(provider)
        .map(|d| d.display_name)
        .unwrap_or("自定义")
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
    /// Optional ordered fallback chain (evaluated after `fallback_provider` if both are set).
    #[serde(default)]
    pub fallback_providers: Vec<String>,
    /// Use the hybrid local/online English dictionary when translating a single English word.
    #[serde(default = "default_word_dictionary")]
    pub enable_word_dictionary: bool,
    /// Set when `config.json` failed to read or parse so routine auto-saves never overwrite it.
    #[serde(skip)]
    pub read_only_fallback: bool,
}

fn default_word_dictionary() -> bool {
    true
}

fn default_source_lang() -> String {
    "auto".into()
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut providers = HashMap::new();
        for desc in crate::translator::BUILTIN_PROVIDERS {
            providers.insert(desc.id.to_string(), desc.to_default_config());
        }

        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            active_provider: "microsoft".into(),
            source_lang: "auto".into(),
            target_lang: "auto".into(),
            providers,
            selection: SelectionConfig::default(),
            ui: UIConfig::default(),
            fallback_provider: None,
            fallback_providers: Vec::new(),
            enable_word_dictionary: default_word_dictionary(),
            read_only_fallback: false,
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
        Self::load_from_path(&path)
    }

    pub fn load_from_path(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(content) => {
                if let Err(err) = ensure_unix_0600(path) {
                    eprintln!("⚠️ 无法收紧配置文件权限为 0600 ({}): {err}", path.display());
                }
                match Self::parse_and_migrate(&content) {
                    Ok((config, needs_save)) => {
                        if needs_save {
                            let _ = config.save_to_path(path);
                        }
                        config
                    }
                    Err(e) => {
                        let backup = path.with_extension("json.bak");
                        match fs::copy(path, &backup) {
                            Ok(_) => eprintln!(
                                "⚠️ 配置文件解析失败: {e}；原文件已备份至 {}，本次将使用只读默认配置且不会覆盖原文件。",
                                backup.display()
                            ),
                            Err(copy_err) => eprintln!(
                                "⚠️ 配置文件解析失败: {e}；备份至 {} 失败 ({copy_err})，本次将使用只读默认配置且不会覆盖原文件。",
                                backup.display()
                            ),
                        }
                        Self {
                            read_only_fallback: true,
                            ..Self::default()
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let default_config = Self::default();
                let _ = default_config.save_to_path(path);
                default_config
            }
            Err(e) => {
                let backup = path.with_extension("json.bak");
                if fs::copy(path, &backup).is_ok() {
                    eprintln!(
                        "⚠️ 配置文件读取失败: {e}；原文件已备份至 {}，本次将使用只读默认配置且不会覆盖原文件。",
                        backup.display()
                    );
                } else {
                    eprintln!(
                        "⚠️ 配置文件读取失败: {e}；本次将使用只读默认配置且不会覆盖原文件。"
                    );
                }
                Self {
                    read_only_fallback: true,
                    ..Self::default()
                }
            }
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::config_path();
        self.save_to_path(&path)
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if self.read_only_fallback {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "配置文件处于只读回退模式，已阻止自动覆盖损坏的原文件",
            ));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;

        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let base_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("config.json");
        let tmp_path = path.with_file_name(format!(".{base_name}.tmp.{}.{seq}", std::process::id()));

        let write_result = (|| -> std::io::Result<()> {
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            drop(file);
            ensure_unix_0600(&tmp_path)?;
            replace_file_atomically(&tmp_path, path)?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(())
    }

    pub fn get_active_provider_config(&self) -> ProviderConfig {
        self.providers
            .get(&self.active_provider)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns the deduplicated, ordered list of fallback provider IDs for a given primary provider.
    pub fn fallback_chain_for(&self, primary: &str) -> Vec<String> {
        let mut chain = Vec::new();
        if let Some(ref single) = self.fallback_provider {
            if !single.is_empty() && single != primary {
                chain.push(single.clone());
            }
        }
        for p in &self.fallback_providers {
            if !p.is_empty() && p != primary && !chain.contains(p) {
                chain.push(p.clone());
            }
        }
        chain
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
        assert_eq!(config.target_lang, "auto");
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

    #[test]
    fn atomic_save_sets_0600_and_broken_or_non_utf8_config_is_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("yanxi_cfg_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");

        // 1. Atomic save creates valid config with 0o600 permissions on Unix
        let cfg = AppConfig {
            fallback_provider: Some("openai".into()),
            ..AppConfig::default()
        };
        cfg.save_to_path(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            // Relax permissions, then verify load tightens them back to 0o600
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let loaded = AppConfig::load_from_path(&path);
        assert!(!loaded.read_only_fallback);
        assert_eq!(loaded.fallback_provider.as_deref(), Some("openai"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // 2. Broken JSON enters read_only_fallback and routine save refuses to overwrite
        fs::write(&path, "{ broken json").unwrap();
        let broken_loaded = AppConfig::load_from_path(&path);
        assert!(broken_loaded.read_only_fallback);
        assert!(broken_loaded.save_to_path(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ broken json");
        assert!(path.with_extension("json.bak").exists());

        // 3. Invalid UTF-8 also enters read_only_fallback and is not overwritten
        let raw_bad_utf8 = [0xff_u8, 0xfe, 0x00, 0x01];
        fs::write(&path, raw_bad_utf8).unwrap();
        let bad_utf8_loaded = AppConfig::load_from_path(&path);
        assert!(bad_utf8_loaded.read_only_fallback);
        assert!(bad_utf8_loaded.save_to_path(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), raw_bad_utf8);

        let _ = fs::remove_dir_all(&dir);
    }
}

fn replace_file_atomically(tmp_path: &Path, dest_path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};
        use windows::core::PCWSTR;

        let src_wide: Vec<u16> = tmp_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dst_wide: Vec<u16> = dest_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: both buffers are NUL-terminated UTF-16 paths valid for the duration of the call.
        unsafe {
            MoveFileExW(
                PCWSTR(src_wide.as_ptr()),
                PCWSTR(dst_wide.as_ptr()),
                MOVEFILE_REPLACE_EXISTING,
            )
        }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))
    }
    #[cfg(not(windows))]
    {
        fs::rename(tmp_path, dest_path)
    }
}

fn ensure_unix_0600(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}
