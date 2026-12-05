use reqwest::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde_json::Value;
use std::time::{Duration, Instant};

use crate::config::ProviderConfig;
use crate::models::{TranslationRequest, TranslationResult};
use crate::translator::sse::truncate_error_body;
use crate::translator::{BoxFuture, EngineCapabilities, EngineError, TranslationEngine};

pub const DEEPL_FREE_ENDPOINT: &str = "https://api-free.deepl.com/v2/translate";
pub const DEEPL_PRO_ENDPOINT: &str = "https://api.deepl.com/v2/translate";

pub struct DeepLTranslator {
    config: ProviderConfig,
    client: Client,
    endpoint: String,
}

impl DeepLTranslator {
    pub fn new(config: ProviderConfig) -> Self {
        let endpoint = resolve_deepl_endpoint(&config.base_url, &config.api_key);
        let timeout = if config.timeout_seconds > 0.0 {
            Duration::from_secs_f64(config.timeout_seconds)
        } else {
            Duration::from_secs(12)
        };

        let client = Client::builder()
            .connect_timeout(timeout)
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            config,
            client,
            endpoint,
        }
    }

    fn map_target_lang(lang: &str) -> &str {
        match lang.to_ascii_lowercase().as_str() {
            "zh-cn" | "zh" | "zh-hans" => "ZH-HANS",
            "zh-tw" | "zh-hk" | "zh-hant" => "ZH-HANT",
            "en" | "en-us" => "EN-US",
            "en-gb" => "EN-GB",
            "ja" => "JA",
            "ko" => "KO",
            "fr" => "FR",
            "de" => "DE",
            "es" => "ES",
            "ru" => "RU",
            "pt" | "pt-br" => "PT-BR",
            "it" => "IT",
            _ => lang,
        }
    }

    fn map_source_lang(lang: &str) -> Option<&str> {
        match lang.to_ascii_lowercase().as_str() {
            "" | "auto" => None,
            "zh-cn" | "zh-tw" | "zh-hk" | "zh" | "zh-hans" | "zh-hant" => Some("ZH"),
            "en" | "en-us" | "en-gb" => Some("EN"),
            "ja" => Some("JA"),
            "ko" => Some("KO"),
            "fr" => Some("FR"),
            "de" => Some("DE"),
            "es" => Some("ES"),
            "ru" => Some("RU"),
            "pt" | "pt-br" => Some("PT"),
            "it" => Some("IT"),
            _ => Some(lang),
        }
    }

    fn normalize_detected_lang(code: &str) -> String {
        match code.to_ascii_uppercase().as_str() {
            "ZH" | "ZH-HANS" => "zh-CN".into(),
            "ZH-HANT" => "zh-TW".into(),
            "EN" | "EN-US" | "EN-GB" => "en".into(),
            other => other.to_ascii_lowercase(),
        }
    }

    fn parse_response_body(
        &self,
        req: &TranslationRequest,
        body: &Value,
        start: Instant,
    ) -> TranslationResult {
        if let Some(first) = body
            .get("translations")
            .and_then(|t| t.as_array())
            .and_then(|arr| arr.first())
        {
            if let Some(text) = first.get("text").and_then(|t| t.as_str()) {
                let detected = first
                    .get("detected_source_language")
                    .and_then(|d| d.as_str())
                    .map(Self::normalize_detected_lang);
                let latency = (start.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
                return TranslationResult {
                    original_text: req.clean_text(),
                    translated_text: text.trim().to_string(),
                    source_lang: req.source_lang.clone(),
                    target_lang: req.target_lang.clone(),
                    provider: self.config.name.clone(),
                    latency_ms: latency,
                    from_cache: false,
                    phonetic: None,
                    detected_lang: detected,
                    preset: req.preset,
                };
            }
        }
        TranslationResult::error(
            &req.text,
            "DeepL 响应结构无法解析，未找到 translations[0].text",
            &self.config.name,
        )
    }

    pub async fn translate(&self, req: &TranslationRequest) -> Result<TranslationResult, EngineError> {
        let key = self.config.api_key.trim();
        if key.is_empty() {
            return Ok(TranslationResult::error(
                &req.text,
                format!("未配置 DeepL API Key，请先在设置页填写 {} 的密钥", self.config.name),
                &self.config.name,
            ));
        }

        let clean = req.clean_text();
        let mut payload = serde_json::json!({
            "text": [clean],
            "target_lang": Self::map_target_lang(&req.target_lang),
        });
        if let Some(src) = Self::map_source_lang(&req.source_lang) {
            payload["source_lang"] = Value::String(src.to_string());
        }

        let start = Instant::now();
        let resp = self
            .client
            .post(&self.endpoint)
            .header(AUTHORIZATION, format!("DeepL-Auth-Key {key}"))
            .header(CONTENT_TYPE, "application/json")
            .json(&payload)
            .send()
            .await;

        match resp {
            Ok(response) => {
                let status = response.status();
                if status.is_success() {
                    let body: Value = response.json().await?;
                    Ok(self.parse_response_body(req, &body, start))
                } else {
                    let err_text = response.text().await.unwrap_or_default();
                    let msg = match status.as_u16() {
                        403 => "DeepL 认证失败 (403)：API Key 无效或与 Free/Pro 接口地址不匹配".into(),
                        456 => "DeepL 字符额度已用尽 (456)".into(),
                        429 => "DeepL 请求过于频繁 (429)，请稍后再试".into(),
                        code => format!("DeepL 请求失败 HTTP {code}: {}", truncate_error_body(&err_text)),
                    };
                    Ok(TranslationResult::error(&req.text, msg, &self.config.name))
                }
            }
            Err(e) => {
                let msg = if e.is_timeout() {
                    format!("DeepL 请求超时 ({}s)", self.config.timeout_seconds)
                } else {
                    format!("DeepL 网络请求异常: {e}")
                };
                Ok(TranslationResult::error(&req.text, msg, &self.config.name))
            }
        }
    }

    pub async fn test_connection(&self) -> (bool, String) {
        let req = TranslationRequest::with_langs("Hello", "en", "zh-CN");
        match self.translate(&req).await {
            Ok(res) if res.is_success() => (
                true,
                format!(
                    "DeepL 连通成功！耗时: {}ms, 结果: {}",
                    res.latency_ms, res.translated_text
                ),
            ),
            Ok(res) => (false, res.translated_text),
            Err(e) => (false, format!("连接错误: {e}")),
        }
    }
}

impl TranslationEngine for DeepLTranslator {
    fn provider_type(&self) -> &'static str {
        "deepl"
    }

    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            streaming: false,
            llm_presets: false,
            requires_api_key: true,
        }
    }

    fn translate<'a>(
        &'a self,
        req: &'a TranslationRequest,
    ) -> BoxFuture<'a, Result<TranslationResult, EngineError>> {
        Box::pin(DeepLTranslator::translate(self, req))
    }

    fn test_connection<'a>(&'a self) -> BoxFuture<'a, (bool, String)> {
        Box::pin(DeepLTranslator::test_connection(self))
    }
}

/// Resolve the DeepL endpoint automatically: keys ending in `:fx` use the Free API
/// unless the user explicitly configures a custom proxy URL.
pub fn resolve_deepl_endpoint(base_url: &str, api_key: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let is_free_key = api_key.trim().ends_with(":fx");
    if trimmed.is_empty()
        || trimmed == "https://api-free.deepl.com"
        || trimmed == "https://api-free.deepl.com/v2"
        || trimmed == DEEPL_FREE_ENDPOINT
        || trimmed == "https://api.deepl.com"
        || trimmed == "https://api.deepl.com/v2"
        || trimmed == DEEPL_PRO_ENDPOINT
    {
        if is_free_key || (trimmed.contains("api-free.deepl.com") && api_key.trim().is_empty()) {
            DEEPL_FREE_ENDPOINT.to_string()
        } else {
            DEEPL_PRO_ENDPOINT.to_string()
        }
    } else if trimmed.ends_with("/v2/translate") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v2") {
        format!("{trimmed}/translate")
    } else {
        format!("{trimmed}/v2/translate")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deepl_endpoint_switches_between_free_pro_and_custom() {
        assert_eq!(
            resolve_deepl_endpoint("https://api-free.deepl.com/v2", "abc-123:fx"),
            DEEPL_FREE_ENDPOINT
        );
        assert_eq!(
            resolve_deepl_endpoint("https://api-free.deepl.com/v2", "pro-key-no-suffix"),
            DEEPL_PRO_ENDPOINT
        );
        assert_eq!(
            resolve_deepl_endpoint("https://proxy.example.com/deepl", "abc:fx"),
            "https://proxy.example.com/deepl/v2/translate"
        );
    }

    #[test]
    fn deepl_parses_translation_and_detected_language() {
        let translator = DeepLTranslator::new(ProviderConfig {
            name: "deepl".into(),
            provider_type: "deepl".into(),
            ..ProviderConfig::default()
        });
        let req = TranslationRequest::with_langs("Hello", "auto", "zh-CN");
        let body = serde_json::json!({
            "translations": [{
                "detected_source_language": "EN",
                "text": "你好"
            }]
        });
        let res = translator.parse_response_body(&req, &body, Instant::now());
        assert!(res.is_success());
        assert_eq!(res.translated_text, "你好");
        assert_eq!(res.detected_lang.as_deref(), Some("en"));
        assert_eq!(res.provider, "deepl");
    }
}
