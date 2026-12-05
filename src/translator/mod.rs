pub mod anthropic;
pub mod deepl;
pub mod microsoft;
pub mod openai_compatible;
pub mod prompts;
pub mod sse;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crate::config::ProviderConfig;
use crate::models::{TranslationRequest, TranslationResult};

pub use anthropic::AnthropicTranslator;
pub use deepl::DeepLTranslator;
pub use microsoft::MicrosoftTranslator;
pub use openai_compatible::OpenAICompatibleTranslator;

pub type EngineError = Box<dyn std::error::Error + Send + Sync>;
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type DeltaCallback<'a> = &'a mut (dyn FnMut(&str) + Send);

/// Static capability flags declared by each translation engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineCapabilities {
    pub streaming: bool,
    pub llm_presets: bool,
    pub requires_api_key: bool,
}

/// Declarative metadata for a built-in provider entry.
/// Adding a new provider requires implementing `TranslationEngine` and adding one entry here.
#[derive(Debug, Clone, Copy)]
pub struct ProviderDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub provider_type: &'static str,
    pub default_base_url: &'static str,
    pub default_api_key: &'static str,
    pub default_model: &'static str,
    pub default_timeout_secs: f64,
    pub default_system_prompt: &'static str,
    pub capabilities: EngineCapabilities,
    pub hint: Option<&'static str>,
}

const DEFAULT_LLM_PROMPT: &str =
    "You are a professional translator. Translate into the target language naturally, concisely and accurately without any markdown wrappers or quotes.";

/// Single source of truth for all built-in translation providers.
pub const BUILTIN_PROVIDERS: &[ProviderDescriptor] = &[
    ProviderDescriptor {
        id: "microsoft",
        display_name: "微软翻译",
        provider_type: "microsoft",
        default_base_url: "https://cn.bing.com",
        default_api_key: "",
        default_model: "",
        default_timeout_secs: 8.0,
        default_system_prompt: "",
        capabilities: EngineCapabilities {
            streaming: false,
            llm_presets: false,
            requires_api_key: false,
        },
        hint: Some("微软官方通道默认无需填写 API Key，开箱即用；如有 Azure Key 可填入下方。"),
    },
    ProviderDescriptor {
        id: "deepl",
        display_name: "DeepL",
        provider_type: "deepl",
        default_base_url: "https://api-free.deepl.com/v2",
        default_api_key: "",
        default_model: "",
        default_timeout_secs: 12.0,
        default_system_prompt: "",
        capabilities: EngineCapabilities {
            streaming: false,
            llm_presets: false,
            requires_api_key: true,
        },
        hint: Some("支持 DeepL Free（Key 以 :fx 结尾自动走免费端点）与 DeepL Pro API。"),
    },
    ProviderDescriptor {
        id: "deepseek",
        display_name: "DeepSeek",
        provider_type: "openai_compatible",
        default_base_url: "https://api.deepseek.com/v1",
        default_api_key: "",
        default_model: "deepseek-chat",
        default_timeout_secs: 15.0,
        default_system_prompt: DEFAULT_LLM_PROMPT,
        capabilities: EngineCapabilities {
            streaming: true,
            llm_presets: true,
            requires_api_key: true,
        },
        hint: None,
    },
    ProviderDescriptor {
        id: "openai",
        display_name: "OpenAI",
        provider_type: "openai_compatible",
        default_base_url: "https://api.openai.com/v1",
        default_api_key: "",
        default_model: "gpt-4o-mini",
        default_timeout_secs: 15.0,
        default_system_prompt:
            "You are a professional translator. Translate into the target language accurately and concisely.",
        capabilities: EngineCapabilities {
            streaming: true,
            llm_presets: true,
            requires_api_key: true,
        },
        hint: None,
    },
    ProviderDescriptor {
        id: "anthropic",
        display_name: "Claude",
        provider_type: "anthropic",
        default_base_url: "https://api.anthropic.com/v1",
        default_api_key: "",
        default_model: "claude-haiku-4-5",
        default_timeout_secs: 18.0,
        default_system_prompt: DEFAULT_LLM_PROMPT,
        capabilities: EngineCapabilities {
            streaming: true,
            llm_presets: true,
            requires_api_key: true,
        },
        hint: Some("原生 Anthropic Messages API，支持流式输出与全部场景预设。"),
    },
    ProviderDescriptor {
        id: "zhipu",
        display_name: "智谱GLM",
        provider_type: "openai_compatible",
        default_base_url: "https://open.bigmodel.cn/api/paas/v4",
        default_api_key: "",
        default_model: "glm-4-flash",
        default_timeout_secs: 15.0,
        default_system_prompt:
            "You are a professional translator. Translate naturally and concisely.",
        capabilities: EngineCapabilities {
            streaming: true,
            llm_presets: true,
            requires_api_key: true,
        },
        hint: None,
    },
    ProviderDescriptor {
        id: "custom",
        display_name: "本地Ollama",
        provider_type: "openai_compatible",
        default_base_url: "http://localhost:11434/v1",
        default_api_key: "ollama",
        default_model: "qwen2.5:1.5b",
        default_timeout_secs: 20.0,
        default_system_prompt:
            "You are a professional translator. Translate naturally and concisely.",
        capabilities: EngineCapabilities {
            streaming: true,
            llm_presets: true,
            requires_api_key: false,
        },
        hint: None,
    },
];

impl ProviderDescriptor {
    pub fn to_default_config(&self) -> ProviderConfig {
        ProviderConfig {
            name: self.id.to_string(),
            provider_type: self.provider_type.to_string(),
            base_url: self.default_base_url.to_string(),
            api_key: self.default_api_key.to_string(),
            model: self.default_model.to_string(),
            timeout_seconds: self.default_timeout_secs,
            system_prompt: self.default_system_prompt.to_string(),
            stream: self.capabilities.streaming,
        }
    }
}

pub fn provider_descriptor(id: &str) -> Option<&'static ProviderDescriptor> {
    BUILTIN_PROVIDERS.iter().find(|d| d.id == id)
}

pub fn capabilities_for_type(provider_type: &str) -> EngineCapabilities {
    match provider_type {
        "microsoft" => EngineCapabilities {
            streaming: false,
            llm_presets: false,
            requires_api_key: false,
        },
        "deepl" => EngineCapabilities {
            streaming: false,
            llm_presets: false,
            requires_api_key: true,
        },
        "anthropic" => EngineCapabilities {
            streaming: true,
            llm_presets: true,
            requires_api_key: true,
        },
        _ => EngineCapabilities {
            streaming: true,
            llm_presets: true,
            requires_api_key: true,
        },
    }
}

/// Returns whether the given provider ID supports LLM-only scene presets (Development/Academic/Polish/Explain).
pub fn provider_supports_llm_presets(
    providers: &HashMap<String, ProviderConfig>,
    provider_id: &str,
) -> bool {
    if let Some(cfg) = providers.get(provider_id) {
        capabilities_for_type(&cfg.provider_type).llm_presets
    } else if let Some(desc) = provider_descriptor(provider_id) {
        desc.capabilities.llm_presets
    } else {
        provider_id != "microsoft" && provider_id != "deepl"
    }
}

/// Find the highest-priority LLM-capable provider that has a real user-configured API key.
/// Used to seamlessly run LLM scene presets (Development/Academic/Polish/Explain) when the
/// active default provider is a non-LLM engine such as Microsoft or DeepL.
pub fn find_configured_llm_provider(
    providers: &HashMap<String, ProviderConfig>,
) -> Option<String> {
    let has_real_key = |cfg: &ProviderConfig| -> bool {
        let key = cfg.api_key.trim();
        !key.is_empty() && key != "ollama" && capabilities_for_type(&cfg.provider_type).llm_presets
    };

    for desc in BUILTIN_PROVIDERS {
        if desc.capabilities.llm_presets {
            if let Some(cfg) = providers.get(desc.id) {
                if has_real_key(cfg) {
                    return Some(desc.id.to_string());
                }
            }
        }
    }

    let mut extra: Vec<&String> = providers
        .iter()
        .filter(|(_, cfg)| has_real_key(cfg))
        .map(|(id, _)| id)
        .collect();
    extra.sort();
    extra.first().map(|id| (*id).clone())
}

/// Unified, object-safe translation engine interface.
pub trait TranslationEngine: Send + Sync {
    fn provider_type(&self) -> &'static str;
    fn capabilities(&self) -> EngineCapabilities;
    fn translate<'a>(
        &'a self,
        req: &'a TranslationRequest,
    ) -> BoxFuture<'a, Result<TranslationResult, EngineError>>;
    fn translate_stream<'a>(
        &'a self,
        req: &'a TranslationRequest,
        on_delta: DeltaCallback<'a>,
    ) -> BoxFuture<'a, Result<TranslationResult, EngineError>> {
        let _ = on_delta;
        self.translate(req)
    }
    fn test_connection<'a>(&'a self) -> BoxFuture<'a, (bool, String)>;
}

pub fn create_translator(config: &ProviderConfig) -> Arc<dyn TranslationEngine> {
    match config.provider_type.as_str() {
        "microsoft" => Arc::new(MicrosoftTranslator::new(config.clone())),
        "deepl" => Arc::new(DeepLTranslator::new(config.clone())),
        "anthropic" => Arc::new(AnthropicTranslator::new(config.clone())),
        _ => Arc::new(OpenAICompatibleTranslator::new(config.clone())),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct EngineCacheKey {
    name: String,
    provider_type: String,
    base_url: String,
    api_key: String,
    model: String,
    timeout_ms: u64,
    system_prompt: String,
    stream: bool,
}

impl EngineCacheKey {
    fn from_config(cfg: &ProviderConfig) -> Self {
        Self {
            name: cfg.name.clone(),
            provider_type: cfg.provider_type.clone(),
            base_url: cfg.base_url.clone(),
            api_key: cfg.api_key.clone(),
            model: cfg.model.clone(),
            timeout_ms: (cfg.timeout_seconds.max(0.0) * 1000.0).round() as u64,
            system_prompt: cfg.system_prompt.clone(),
            stream: cfg.stream,
        }
    }
}

/// Persistent engine pool that reuses warm HTTP/2 TLS connection pools and provider
/// session tokens (such as Bing's dynamic IG/IID/token) across translations.
/// Any change to a provider's configuration automatically instantiates a fresh engine.
#[derive(Clone, Default)]
pub struct EnginePool {
    engines: Arc<Mutex<HashMap<EngineCacheKey, Arc<dyn TranslationEngine>>>>,
}

impl EnginePool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_or_create(&self, config: &ProviderConfig) -> Arc<dyn TranslationEngine> {
        let key = EngineCacheKey::from_config(config);
        if let Ok(guard) = self.engines.lock() {
            if let Some(existing) = guard.get(&key) {
                return Arc::clone(existing);
            }
        }
        let engine = create_translator(config);
        if let Ok(mut guard) = self.engines.lock() {
            // Keep memory bounded if the user tweaks settings repeatedly.
            if guard.len() >= 16 {
                guard.retain(|k, _| k.name != config.name);
            }
            guard.insert(key, Arc::clone(&engine));
        }
        engine
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.engines.lock().map(|g| g.len()).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_pool_reuses_same_instance_and_rebuilds_on_config_change() {
        let pool = EnginePool::new();
        let mut cfg = ProviderConfig::default();
        let a = pool.get_or_create(&cfg);
        let b = pool.get_or_create(&cfg);
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(pool.len(), 1);

        cfg.api_key = "azure-key".into();
        let c = pool.get_or_create(&cfg);
        assert!(!Arc::ptr_eq(&a, &c));
    }

    #[test]
    fn builtin_descriptors_declare_accurate_capabilities() {
        assert!(!capabilities_for_type("microsoft").llm_presets);
        assert!(!capabilities_for_type("deepl").llm_presets);
        assert!(capabilities_for_type("anthropic").llm_presets);
        assert!(capabilities_for_type("anthropic").streaming);
        assert!(capabilities_for_type("openai_compatible").llm_presets);
        assert!(provider_descriptor("deepl").is_some());
        assert!(provider_descriptor("anthropic").is_some());
    }
}
