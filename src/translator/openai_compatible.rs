use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::Value;
use std::time::{Duration, Instant};

use crate::config::ProviderConfig;
use crate::models::{TranslationRequest, TranslationResult};
use crate::translator::prompts::build_llm_prompts;
use crate::translator::sse::{SseLineDecoder, truncate_error_body};
use crate::translator::{
    BoxFuture, DeltaCallback, EngineCapabilities, EngineError, TranslationEngine,
};

pub struct OpenAICompatibleTranslator {
    config: ProviderConfig,
    client: Client,
    endpoint: String,
}

#[derive(Debug, PartialEq, Eq)]
enum SseEvent {
    Ignore,
    Done,
    Delta {
        content: Option<String>,
        finish_reason: Option<String>,
    },
    Error(String),
}

fn extract_error_message(val: &Value) -> Option<String> {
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

fn parse_sse_data_line(line: &str) -> SseEvent {
    if line.trim().is_empty() || line.starts_with(':') {
        return SseEvent::Ignore;
    }
    let Some(rest) = line.strip_prefix("data:") else {
        return SseEvent::Ignore;
    };
    let payload = rest.strip_prefix(' ').unwrap_or(rest).trim();
    if payload.is_empty() {
        return SseEvent::Ignore;
    }
    if payload == "[DONE]" {
        return SseEvent::Done;
    }
    match serde_json::from_str::<Value>(payload) {
        Ok(val) => {
            if let Some(msg) = extract_error_message(&val) {
                return SseEvent::Error(msg);
            }
            let first = val
                .get("choices")
                .and_then(|c| c.as_array())
                .and_then(|arr| arr.first());
            let content = first
                .and_then(|f| f.get("delta"))
                .and_then(|d| d.get("content"))
                .and_then(|c| c.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let finish_reason = first
                .and_then(|f| f.get("finish_reason"))
                .and_then(|r| r.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if content.is_some() || finish_reason.is_some() {
                SseEvent::Delta {
                    content,
                    finish_reason,
                }
            } else {
                SseEvent::Ignore
            }
        }
        Err(e) => {
            eprintln!("[Yanxi SSE] 畸形事件行: {e}");
            SseEvent::Error(format!("流式响应事件 JSON 解析失败: {e}"))
        }
    }
}

impl OpenAICompatibleTranslator {
    pub fn new(config: ProviderConfig) -> Self {
        let base_url = config.base_url.trim_end_matches('/');
        let endpoint = if base_url.ends_with("/chat/completions") {
            base_url.to_string()
        } else {
            format!("{base_url}/chat/completions")
        };

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if !config.api_key.trim().is_empty() {
            if let Ok(auth_val) = HeaderValue::from_str(&format!("Bearer {}", config.api_key.trim()))
            {
                headers.insert(AUTHORIZATION, auth_val);
            }
        }

        let timeout = if config.timeout_seconds > 0.0 {
            Duration::from_secs_f64(config.timeout_seconds)
        } else {
            Duration::from_secs(15)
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

    fn build_messages(&self, req: &TranslationRequest) -> Vec<Value> {
        let (system_prompt, prompt) = build_llm_prompts(&self.config.system_prompt, req);
        vec![
            serde_json::json!({
                "role": "system",
                "content": system_prompt
            }),
            serde_json::json!({
                "role": "user",
                "content": prompt
            }),
        ]
    }

    fn build_payload(&self, req: &TranslationRequest, stream: bool) -> Value {
        serde_json::json!({
            "model": self.config.model,
            "messages": self.build_messages(req),
            "temperature": 0.3,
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
        if status.as_u16() == 401 {
            TranslationResult::error(
                &req.text,
                "认证失败 (401)：API 密钥无效或未授权",
                &self.config.name,
            )
        } else {
            let snippet = truncate_error_body(err_text);
            TranslationResult::error(
                &req.text,
                format!("API 请求失败 HTTP {}: {snippet}", status.as_u16()),
                &self.config.name,
            )
        }
    }

    fn map_request_error(
        &self,
        req: &TranslationRequest,
        e: &reqwest::Error,
    ) -> TranslationResult {
        if e.is_timeout() {
            TranslationResult::error(
                &req.text,
                format!("请求超时 ({}s)，请检查网络连接", self.config.timeout_seconds),
                &self.config.name,
            )
        } else {
            TranslationResult::error(
                &req.text,
                format!("网络请求异常: {e}"),
                &self.config.name,
            )
        }
    }

    fn parse_non_stream_body(
        &self,
        req: &TranslationRequest,
        body: &Value,
        start: Instant,
    ) -> TranslationResult {
        if let Some(msg) = extract_error_message(body) {
            return TranslationResult::error(
                &req.text,
                format!("API 返回错误: {msg}"),
                &self.config.name,
            );
        }
        let finish_reason = body
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|first| first.get("finish_reason"))
            .and_then(|r| r.as_str());
        if finish_reason == Some("length") {
            return TranslationResult::error(
                &req.text,
                "输出因达到最大长度限制被截断 (finish_reason=length)，未缓存",
                &self.config.name,
            );
        }
        if let Some(content) = extract_message_content(body) {
            self.build_success_result(req, content, start)
        } else {
            TranslationResult::error(
                &req.text,
                "响应数据解析失败，未找到有效 choices[0].message.content",
                &self.config.name,
            )
        }
    }

    pub async fn translate(
        &self,
        req: &TranslationRequest,
    ) -> Result<TranslationResult, Box<dyn std::error::Error + Send + Sync>> {
        if self.config.api_key.trim().is_empty() {
            return Ok(self.missing_key_error(req));
        }

        let payload = self.build_payload(req, false);
        let start = Instant::now();

        let resp = self
            .client
            .post(&self.endpoint)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.api_key.trim()))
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

    pub async fn translate_stream<F>(
        &self,
        req: &TranslationRequest,
        mut on_delta: F,
    ) -> Result<TranslationResult, Box<dyn std::error::Error + Send + Sync>>
    where
        F: FnMut(&str) + Send,
    {
        if !self.config.stream {
            return self.translate(req).await;
        }
        if self.config.api_key.trim().is_empty() {
            return Ok(self.missing_key_error(req));
        }

        let payload = self.build_payload(req, true);
        let start = Instant::now();

        let resp = self
            .client
            .post(&self.endpoint)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.api_key.trim()))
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
        let mut saw_done = false;
        let mut finish_reason: Option<String> = None;
        let mut stream_error: Option<String> = None;

        while !saw_done && stream_error.is_none() {
            let chunk = match response.chunk().await {
                Ok(Some(c)) => c,
                Ok(None) => break,
                Err(e) => return Ok(self.map_request_error(req, &e)),
            };
            for line in decoder.push_chunk(&chunk) {
                match parse_sse_data_line(&line) {
                    SseEvent::Ignore => {}
                    SseEvent::Done => {
                        saw_done = true;
                        break;
                    }
                    SseEvent::Delta {
                        content,
                        finish_reason: fr,
                    } => {
                        if let Some(piece) = content {
                            accumulated.push_str(&piece);
                            on_delta(&piece);
                        }
                        if let Some(reason) = fr {
                            finish_reason = Some(reason);
                        }
                    }
                    SseEvent::Error(msg) => {
                        stream_error = Some(msg);
                        break;
                    }
                }
            }
        }

        if !saw_done && stream_error.is_none() {
            if let Some(tail) = decoder.finish() {
                match parse_sse_data_line(&tail) {
                    SseEvent::Ignore => {}
                    SseEvent::Done => {
                        saw_done = true;
                    }
                    SseEvent::Delta {
                        content,
                        finish_reason: fr,
                    } => {
                        if let Some(piece) = content {
                            accumulated.push_str(&piece);
                            on_delta(&piece);
                        }
                        if let Some(reason) = fr {
                            finish_reason = Some(reason);
                        }
                    }
                    SseEvent::Error(msg) => {
                        stream_error = Some(msg);
                    }
                }
            }
        }

        Ok(self.finalize_stream(
            req,
            &accumulated,
            saw_done,
            finish_reason.as_deref(),
            stream_error.as_deref(),
            start,
        ))
    }

    fn finalize_stream(
        &self,
        req: &TranslationRequest,
        accumulated: &str,
        saw_done: bool,
        finish_reason: Option<&str>,
        stream_error: Option<&str>,
        start: Instant,
    ) -> TranslationResult {
        if let Some(err) = stream_error {
            return TranslationResult::error(
                &req.text,
                format!("流式响应错误: {err}"),
                &self.config.name,
            );
        }
        if finish_reason == Some("length") {
            return TranslationResult::error(
                &req.text,
                "流式输出因达到最大长度限制被截断 (finish_reason=length)，未缓存",
                &self.config.name,
            );
        }
        let completed = saw_done || finish_reason.is_some_and(|r| !r.is_empty());
        if !completed {
            return TranslationResult::error(
                &req.text,
                "流式响应意外中断（未收到完成信号），结果不完整",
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
                format!("连接成功！耗时: {}ms, 结果: {}", res.latency_ms, res.translated_text),
            ),
            Ok(res) => (false, res.translated_text),
            Err(e) => (false, format!("连接错误: {e}")),
        }
    }
}

impl TranslationEngine for OpenAICompatibleTranslator {
    fn provider_type(&self) -> &'static str {
        "openai_compatible"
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
        Box::pin(OpenAICompatibleTranslator::translate(self, req))
    }

    fn translate_stream<'a>(
        &'a self,
        req: &'a TranslationRequest,
        on_delta: DeltaCallback<'a>,
    ) -> BoxFuture<'a, Result<TranslationResult, EngineError>> {
        Box::pin(OpenAICompatibleTranslator::translate_stream(
            self, req, on_delta,
        ))
    }

    fn test_connection<'a>(&'a self) -> BoxFuture<'a, (bool, String)> {
        Box::pin(OpenAICompatibleTranslator::test_connection(self))
    }
}

fn extract_message_content(body: &Value) -> Option<&str> {
    body.get("choices")
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|first| first.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::PromptPreset;

    #[test]
    fn test_truncate_short_body_unchanged() {
        assert_eq!(truncate_error_body("invalid api key"), "invalid api key");
    }

    #[test]
    fn test_truncate_multibyte_body() {
        let body = "错".repeat(250);
        let out = truncate_error_body(&body);
        assert_eq!(out.chars().count(), 203);
        assert!(out.ends_with("..."));
    }

    #[test]
    fn sse_decoder_preserves_multibyte_utf8_across_chunks_and_handles_sticky_lines() {
        let raw = concat!(
            ": keep-alive\n",
            "data:{\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"你好\"}}]}\r\n",
            "data:{\"choices\":[{\"delta\":{\"content\":\"，世界\"}}]}\n",
            "data: [DONE]\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"ignored\"}}]}\n"
        )
        .as_bytes();

        // Split directly inside a 3-byte UTF-8 Chinese character ("好")
        let split_at = raw
            .windows("好".len())
            .position(|w| w == "好".as_bytes())
            .unwrap()
            + 1;

        let mut decoder = SseLineDecoder::default();
        let mut out = String::new();
        let mut done = false;

        for chunk in [&raw[..split_at], &raw[split_at..]] {
            for line in decoder.push_chunk(chunk) {
                match parse_sse_data_line(&line) {
                    SseEvent::Ignore => {}
                    SseEvent::Done => {
                        done = true;
                        break;
                    }
                    SseEvent::Delta {
                        content: Some(piece),
                        ..
                    } => out.push_str(&piece),
                    SseEvent::Delta { content: None, .. } | SseEvent::Error(_) => {}
                }
            }
            if done {
                break;
            }
        }

        assert!(done);
        assert_eq!(out, "你好，世界");
    }

    #[test]
    fn sse_decoder_flushes_trailing_line_without_newline() {
        let mut decoder = SseLineDecoder::default();
        let lines = decoder.push_chunk(br#"data: {"choices":[{"delta":{"content":"tail"}}]}"#);
        assert!(lines.is_empty());
        let tail = decoder.finish().expect("trailing line");
        assert_eq!(
            parse_sse_data_line(&tail),
            SseEvent::Delta {
                content: Some("tail".into()),
                finish_reason: None,
            }
        );
    }

    #[test]
    fn sse_rejects_early_eof_truncation_error_event_and_malformed_json() {
        let translator = OpenAICompatibleTranslator::new(ProviderConfig::default());
        let req = TranslationRequest::with_langs("Hello", "en", "zh-CN");

        // Early EOF without [DONE] or finish_reason
        let eof_res = translator.finalize_stream(&req, "半截译文", false, None, None, Instant::now());
        assert!(!eof_res.is_success());

        // Truncated via finish_reason == "length" even if [DONE] arrived
        let len_res = translator.finalize_stream(
            &req,
            "半截译文",
            true,
            Some("length"),
            None,
            Instant::now(),
        );
        assert!(!len_res.is_success());

        // Terminal finish_reason == "stop" without [DONE] is accepted
        let stop_res =
            translator.finalize_stream(&req, "完整译文", false, Some("stop"), None, Instant::now());
        assert!(stop_res.is_success());
        assert_eq!(stop_res.translated_text, "完整译文");

        // Malformed JSON and error event
        assert!(matches!(
            parse_sse_data_line("data: {broken json"),
            SseEvent::Error(_)
        ));
        assert!(matches!(
            parse_sse_data_line(r#"data: {"error":{"message":"rate limit"}}"#),
            SseEvent::Error(ref msg) if msg == "rate limit"
        ));

        // Non-stream finish_reason == "length"
        let non_stream_trunc = serde_json::json!({
            "choices": [{
                "message": { "content": "截断" },
                "finish_reason": "length"
            }]
        });
        assert!(!translator
            .parse_non_stream_body(&req, &non_stream_trunc, Instant::now())
            .is_success());
    }

    #[test]
    fn parse_non_stream_json_fallback_extracts_message_content() {
        let translator = OpenAICompatibleTranslator::new(ProviderConfig::default());
        let req = TranslationRequest::with_langs("Hello", "en", "zh-CN");
        let body = serde_json::json!({
            "choices": [{
                "message": { "content": " 你好 " }
            }]
        });
        let res = translator.parse_non_stream_body(&req, &body, Instant::now());
        assert!(res.is_success());
        assert_eq!(res.translated_text, "你好");
    }

    #[test]
    fn build_messages_routes_all_prompt_presets() {
        let translator = OpenAICompatibleTranslator::new(ProviderConfig {
            system_prompt: "Custom translate prompt".into(),
            ..ProviderConfig::default()
        });

        let translate_msgs = translator.build_messages(&TranslationRequest::with_langs(
            "Hello", "en", "zh-CN",
        ));
        assert_eq!(translate_msgs[0]["content"], "Custom translate prompt");

        let dev_msgs = translator.build_messages(
            &TranslationRequest::with_langs("unwrap_or_else panics", "en", "zh-CN")
                .with_preset(PromptPreset::Development),
        );
        assert!(dev_msgs[0]["content"]
            .as_str()
            .unwrap()
            .contains("software engineer"));

        let academic_msgs = translator.build_messages(
            &TranslationRequest::with_langs("Attention is all you need", "en", "zh-CN")
                .with_preset(PromptPreset::Academic),
        );
        assert!(academic_msgs[0]["content"]
            .as_str()
            .unwrap()
            .contains("academic translator"));

        let polish_auto_msgs = translator.build_messages(
            &TranslationRequest::with_langs("Text to polish", "auto", "auto")
                .with_preset(PromptPreset::Polish),
        );
        assert!(polish_auto_msgs[0]["content"]
            .as_str()
            .unwrap()
            .contains("native-level writing editor"));
        assert!(polish_auto_msgs[1]["content"]
            .as_str()
            .unwrap()
            .contains("its original language"));

        let explain_msgs = translator.build_messages(
            &TranslationRequest::with_langs("gradient descent", "en", "zh-CN")
                .with_preset(PromptPreset::Explain),
        );
        assert!(explain_msgs[0]["content"]
            .as_str()
            .unwrap()
            .contains("bilingual terminology"));
        assert!(explain_msgs[1]["content"]
            .as_str()
            .unwrap()
            .contains("Explain the meaning"));
    }
}
