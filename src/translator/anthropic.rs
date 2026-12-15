use reqwest::Client;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::Value;
use std::time::{Duration, Instant};

use crate::config::ProviderConfig;
use crate::models::{TranslationRequest, TranslationResult};
use crate::translator::prompts::build_llm_prompts;
use crate::translator::sse::{SseLineDecoder, truncate_error_body};
use crate::translator::{
    BoxFuture, DeltaCallback, EngineCapabilities, EngineError, TranslationEngine,
};

const ANTHROPIC_API_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 2048;

pub struct AnthropicTranslator {
    config: ProviderConfig,
    client: Client,
    endpoint: String,
}

#[derive(Debug, PartialEq, Eq)]
enum AnthropicSseEvent {
    Ignore,
    Done,
    Delta(String),
    StopReason(String),
    Error(String),
}

fn extract_anthropic_error(val: &Value) -> Option<String> {
    let err = val.get("error")?;
    if err.is_null() {
        return None;
    }
    if let Some(msg) = err.get("message").and_then(|m| m.as_str()) {
        Some(msg.to_string())
    } else if let Some(msg) = err.as_str() {
        Some(msg.to_string())
    } else {
        Some(truncate_error_body(&err.to_string()))
    }
}

fn parse_anthropic_sse_line(line: &str) -> AnthropicSseEvent {
    if line.trim().is_empty() || line.starts_with(':') || line.starts_with("event:") {
        return AnthropicSseEvent::Ignore;
    }
    let Some(rest) = line.strip_prefix("data:") else {
        return AnthropicSseEvent::Ignore;
    };
    let payload = rest.strip_prefix(' ').unwrap_or(rest).trim();
    if payload.is_empty() {
        return AnthropicSseEvent::Ignore;
    }
    match serde_json::from_str::<Value>(payload) {
        Ok(val) => match val.get("type").and_then(|t| t.as_str()) {
            Some("message_stop") => AnthropicSseEvent::Done,
            Some("error") => AnthropicSseEvent::Error(
                extract_anthropic_error(&val).unwrap_or_else(|| "Anthropic 流式错误事件".into()),
            ),
            Some("message_delta") => {
                if let Some(reason) = val
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(|r| r.as_str())
                    .filter(|s| !s.is_empty())
                {
                    AnthropicSseEvent::StopReason(reason.to_owned())
                } else {
                    AnthropicSseEvent::Ignore
                }
            }
            Some("content_block_delta") => {
                if let Some(piece) = val
                    .get("delta")
                    .and_then(|d| d.get("text"))
                    .and_then(|t| t.as_str())
                    .filter(|s| !s.is_empty())
                {
                    AnthropicSseEvent::Delta(piece.to_owned())
                } else {
                    AnthropicSseEvent::Ignore
                }
            }
            _ => {
                if let Some(msg) = extract_anthropic_error(&val) {
                    AnthropicSseEvent::Error(msg)
                } else {
                    AnthropicSseEvent::Ignore
                }
            }
        },
        Err(e) => {
            eprintln!("[Yanxi Anthropic SSE] 畸形事件行: {e}");
            AnthropicSseEvent::Error(format!("Anthropic 流式事件 JSON 解析失败: {e}"))
        }
    }
}

impl AnthropicTranslator {
    pub fn new(config: ProviderConfig) -> Self {
        let endpoint = resolve_anthropic_endpoint(&config.base_url);
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            "anthropic-version",
            HeaderValue::from_static(ANTHROPIC_API_VERSION),
        );

        let timeout = if config.timeout_seconds > 0.0 {
            Duration::from_secs_f64(config.timeout_seconds)
        } else {
            Duration::from_secs(20)
        };

        let client = Client::builder()
            .default_headers(headers)
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            config,
            client,
            endpoint,
        }
    }

    fn build_payload(&self, req: &TranslationRequest, stream: bool) -> Value {
        let (system_prompt, user_prompt) = build_llm_prompts(&self.config.system_prompt, req);
        serde_json::json!({
            "model": self.config.model,
            "max_tokens": DEFAULT_MAX_TOKENS,
            "temperature": 0.3,
            "system": system_prompt,
            "messages": [
                {
                    "role": "user",
                    "content": user_prompt
                }
            ],
            "stream": stream
        })
    }

    fn missing_key_error(&self, req: &TranslationRequest) -> TranslationResult {
        TranslationResult::error(
            &req.text,
            format!("未配置 API Key，请先在设置页填写 {} 的密钥", self.config.name),
            &self.config.name,
        )
    }

    fn build_success_result(
        &self,
        req: &TranslationRequest,
        translated: &str,
        start: Instant,
    ) -> TranslationResult {
        let latency = (start.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
        TranslationResult {
            original_text: req.clean_text(),
            translated_text: translated.trim().to_string(),
            source_lang: req.source_lang.clone(),
            target_lang: req.target_lang.clone(),
            provider: self.config.name.clone(),
            latency_ms: latency,
            from_cache: false,
            phonetic: None,
            detected_lang: None,
            preset: req.preset,
        }
    }

    fn map_http_error(
        &self,
        req: &TranslationRequest,
        status: reqwest::StatusCode,
        err_text: &str,
    ) -> TranslationResult {
        let msg = match status.as_u16() {
            401 => "Anthropic 认证失败 (401)：API Key 无效或未授权".into(),
            429 => "Anthropic 请求过于频繁 (429)，请稍后再试".into(),
            code => format!("Anthropic 请求失败 HTTP {code}: {}", truncate_error_body(err_text)),
        };
        TranslationResult::error(&req.text, msg, &self.config.name)
    }

    fn map_request_error(
        &self,
        req: &TranslationRequest,
        e: &reqwest::Error,
    ) -> TranslationResult {
        let msg = if e.is_timeout() {
            format!("请求超时 ({}s)，请检查网络连接", self.config.timeout_seconds)
        } else {
            format!("网络请求异常: {e}")
        };
        TranslationResult::error(&req.text, msg, &self.config.name)
    }

    fn parse_non_stream_body(
        &self,
        req: &TranslationRequest,
        body: &Value,
        start: Instant,
    ) -> TranslationResult {
        if body.get("type").and_then(|t| t.as_str()) == Some("error") || body.get("error").is_some()
        {
            let msg = extract_anthropic_error(body).unwrap_or_else(|| "Anthropic 返回错误".into());
            return TranslationResult::error(&req.text, msg, &self.config.name);
        }
        if body.get("stop_reason").and_then(|r| r.as_str()) == Some("max_tokens") {
            return TranslationResult::error(
                &req.text,
                "Anthropic 输出因达到 max_tokens 上限被截断，未缓存",
                &self.config.name,
            );
        }
        if let Some(content) = extract_anthropic_text(body) {
            self.build_success_result(req, &content, start)
        } else {
            TranslationResult::error(
                &req.text,
                "Anthropic 响应解析失败，未找到 content[].text",
                &self.config.name,
            )
        }
    }

    pub async fn translate(&self, req: &TranslationRequest) -> Result<TranslationResult, EngineError> {
        let key = self.config.api_key.trim();
        if key.is_empty() {
            return Ok(self.missing_key_error(req));
        }

        let payload = self.build_payload(req, false);
        let start = Instant::now();
        let resp = self
            .client
            .post(&self.endpoint)
            .header("x-api-key", key)
            .json(&payload)
            .send()
            .await;

        match resp {
            Ok(response) => {
                let status = response.status();
                if status.is_success() {
                    let body: Value = response.json().await?;
                    Ok(self.parse_non_stream_body(req, &body, start))
                } else {
                    let err_text = response.text().await.unwrap_or_default();
                    Ok(self.map_http_error(req, status, &err_text))
                }
            }
            Err(e) => Ok(self.map_request_error(req, &e)),
        }
    }

    pub async fn translate_stream(
        &self,
        req: &TranslationRequest,
        on_delta: DeltaCallback<'_>,
    ) -> Result<TranslationResult, EngineError> {
        if !self.config.stream {
            return self.translate(req).await;
        }
        let key = self.config.api_key.trim();
        if key.is_empty() {
            return Ok(self.missing_key_error(req));
        }

        let payload = self.build_payload(req, true);
        let start = Instant::now();
        let resp = self
            .client
            .post(&self.endpoint)
            .header("x-api-key", key)
            .header(ACCEPT, "text/event-stream")
            .json(&payload)
            .send()
            .await;

        let mut response = match resp {
            Ok(r) => r,
            Err(e) => return Ok(self.map_request_error(req, &e)),
        };

        let status = response.status();
        if !status.is_success() {
            let err_text = response.text().await.unwrap_or_default();
            return Ok(self.map_http_error(req, status, &err_text));
        }

        let is_json_fallback = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));
        if is_json_fallback {
            let body: Value = response.json().await?;
            let res = self.parse_non_stream_body(req, &body, start);
            if res.is_success() {
                on_delta(&res.translated_text);
            }
            return Ok(res);
        }

        let mut decoder = SseLineDecoder::default();
        let mut accumulated = String::new();
        let mut saw_message_stop = false;
        let mut stop_reason: Option<String> = None;
        let mut stream_error: Option<String> = None;

        while !saw_message_stop && stream_error.is_none() {
            let chunk = match response.chunk().await {
                Ok(Some(c)) => c,
                Ok(None) => break,
                Err(e) => return Ok(self.map_request_error(req, &e)),
            };
            for line in decoder.push_chunk(&chunk) {
                match parse_anthropic_sse_line(&line) {
                    AnthropicSseEvent::Ignore => {}
                    AnthropicSseEvent::Done => {
                        saw_message_stop = true;
                        break;
                    }
                    AnthropicSseEvent::Delta(piece) => {
                        accumulated.push_str(&piece);
                        on_delta(&piece);
                    }
                    AnthropicSseEvent::StopReason(reason) => {
                        stop_reason = Some(reason);
                    }
                    AnthropicSseEvent::Error(msg) => {
                        stream_error = Some(msg);
                        break;
                    }
                }
            }
        }

        if !saw_message_stop && stream_error.is_none() {
            if let Some(tail) = decoder.finish() {
                match parse_anthropic_sse_line(&tail) {
                    AnthropicSseEvent::Ignore => {}
                    AnthropicSseEvent::Done => {
                        saw_message_stop = true;
                    }
                    AnthropicSseEvent::Delta(piece) => {
                        accumulated.push_str(&piece);
                        on_delta(&piece);
                    }
                    AnthropicSseEvent::StopReason(reason) => {
                        stop_reason = Some(reason);
                    }
                    AnthropicSseEvent::Error(msg) => {
                        stream_error = Some(msg);
                    }
                }
            }
        }

        Ok(self.finalize_stream(
            req,
            &accumulated,
            saw_message_stop,
            stop_reason.as_deref(),
            stream_error.as_deref(),
            start,
        ))
    }

    fn finalize_stream(
        &self,
        req: &TranslationRequest,
        accumulated: &str,
        saw_message_stop: bool,
        stop_reason: Option<&str>,
        stream_error: Option<&str>,
        start: Instant,
    ) -> TranslationResult {
        if let Some(err) = stream_error {
            return TranslationResult::error(
                &req.text,
                format!("Anthropic 流式响应错误: {err}"),
                &self.config.name,
            );
        }
        if stop_reason == Some("max_tokens") {
            return TranslationResult::error(
                &req.text,
                "Anthropic 流式输出因达到 max_tokens 上限被截断，未缓存",
                &self.config.name,
            );
        }
        if !saw_message_stop {
            return TranslationResult::error(
                &req.text,
                "Anthropic 流式响应意外中断（未收到 message_stop），结果不完整",
                &self.config.name,
            );
        }
        if accumulated.trim().is_empty() {
            TranslationResult::error(
                &req.text,
                "流式响应为空，未收到有效译文",
                &self.config.name,
            )
        } else {
            self.build_success_result(req, accumulated, start)
        }
    }

    pub async fn test_connection(&self) -> (bool, String) {
        let req = TranslationRequest::with_langs("Hello", "en", "zh-CN");
        match self.translate(&req).await {
            Ok(res) if res.is_success() => (
                true,
                format!(
                    "Anthropic 连接成功！耗时: {}ms, 结果: {}",
                    res.latency_ms, res.translated_text
                ),
            ),
            Ok(res) => (false, res.translated_text),
            Err(e) => (false, format!("连接错误: {e}")),
        }
    }
}

impl TranslationEngine for AnthropicTranslator {
    fn provider_type(&self) -> &'static str {
        "anthropic"
    }

    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            streaming: true,
            llm_presets: true,
            requires_api_key: true,
        }
    }

    fn translate<'a>(
        &'a self,
        req: &'a TranslationRequest,
    ) -> BoxFuture<'a, Result<TranslationResult, EngineError>> {
        Box::pin(AnthropicTranslator::translate(self, req))
    }

    fn translate_stream<'a>(
        &'a self,
        req: &'a TranslationRequest,
        on_delta: DeltaCallback<'a>,
    ) -> BoxFuture<'a, Result<TranslationResult, EngineError>> {
        Box::pin(AnthropicTranslator::translate_stream(self, req, on_delta))
    }

    fn test_connection<'a>(&'a self) -> BoxFuture<'a, (bool, String)> {
        Box::pin(AnthropicTranslator::test_connection(self))
    }
}

fn resolve_anthropic_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        "https://api.anthropic.com/v1/messages".to_string()
    } else if trimmed.ends_with("/messages") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/messages")
    } else {
        format!("{trimmed}/v1/messages")
    }
}

fn extract_anthropic_text(body: &Value) -> Option<String> {
    let blocks = body.get("content")?.as_array()?;
    let mut joined = String::new();
    for block in blocks {
        if block.get("type").and_then(|t| t.as_str()) == Some("text") {
            if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                joined.push_str(t);
            }
        }
    }
    (!joined.is_empty()).then_some(joined)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_sse_parser_handles_text_deltas_and_stop() {
        let raw = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\"}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"你好\"}}\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"，世界\"}}\n",
            "data: {\"type\":\"message_stop\"}\n"
        );
        let mut decoder = SseLineDecoder::default();
        let mut out = String::new();
        let mut stopped = false;
        for line in decoder.push_chunk(raw.as_bytes()) {
            match parse_anthropic_sse_line(&line) {
                AnthropicSseEvent::Ignore => {}
                AnthropicSseEvent::Done => {
                    stopped = true;
                    break;
                }
                AnthropicSseEvent::Delta(piece) => out.push_str(&piece),
                AnthropicSseEvent::StopReason(_) | AnthropicSseEvent::Error(_) => {}
            }
        }
        assert!(stopped);
        assert_eq!(out, "你好，世界");
    }

    #[test]
    fn anthropic_rejects_early_eof_max_tokens_and_error_events() {
        let translator = AnthropicTranslator::new(ProviderConfig {
            name: "anthropic".into(),
            provider_type: "anthropic".into(),
            model: "claude-haiku-4-5".into(),
            ..ProviderConfig::default()
        });
        let req = TranslationRequest::with_langs("Hello", "en", "zh-CN");

        // Early EOF without message_stop
        assert!(!translator
            .finalize_stream(&req, "半截", false, Some("end_turn"), None, Instant::now())
            .is_success());

        // Truncated via max_tokens even with message_stop
        assert!(!translator
            .finalize_stream(&req, "半截", true, Some("max_tokens"), None, Instant::now())
            .is_success());

        // Valid completion
        let ok = translator.finalize_stream(
            &req,
            "完整",
            true,
            Some("end_turn"),
            None,
            Instant::now(),
        );
        assert!(ok.is_success());
        assert_eq!(ok.translated_text, "完整");

        // Error event & malformed JSON
        assert!(matches!(
            parse_anthropic_sse_line(r#"data: {"type":"error","error":{"message":"overloaded"}}"#),
            AnthropicSseEvent::Error(ref msg) if msg == "overloaded"
        ));
        assert!(matches!(
            parse_anthropic_sse_line("data: {bad"),
            AnthropicSseEvent::Error(_)
        ));
        assert_eq!(
            parse_anthropic_sse_line(
                r#"data: {"type":"message_delta","delta":{"stop_reason":"max_tokens"}}"#
            ),
            AnthropicSseEvent::StopReason("max_tokens".into())
        );

        // Non-stream max_tokens
        let trunc_body = serde_json::json!({
            "stop_reason": "max_tokens",
            "content": [{"type": "text", "text": "截断"}]
        });
        assert!(!translator
            .parse_non_stream_body(&req, &trunc_body, Instant::now())
            .is_success());
    }

    #[test]
    fn anthropic_non_stream_body_joins_text_blocks() {
        let translator = AnthropicTranslator::new(ProviderConfig {
            name: "anthropic".into(),
            provider_type: "anthropic".into(),
            model: "claude-haiku-4-5".into(),
            ..ProviderConfig::default()
        });
        let req = TranslationRequest::with_langs("Hello", "en", "zh-CN");
        let body = serde_json::json!({
            "content": [
                {"type": "text", "text": "你好"},
                {"type": "text", "text": "！"}
            ]
        });
        let res = translator.parse_non_stream_body(&req, &body, Instant::now());
        assert!(res.is_success());
        assert_eq!(res.translated_text, "你好！");
    }
}
