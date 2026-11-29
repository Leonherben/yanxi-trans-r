use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::Value;
use std::time::{Duration, Instant};

use crate::config::ProviderConfig;
use crate::models::{PromptPreset, TranslationRequest, TranslationResult};

pub struct OpenAICompatibleTranslator {
    config: ProviderConfig,
    client: Client,
    endpoint: String,
}

#[derive(Debug, PartialEq, Eq)]
enum SseEvent {
    Ignore,
    Done,
    Delta(String),
}

#[derive(Default)]
struct SseLineDecoder {
    buf: Vec<u8>,
}

impl SseLineDecoder {
    fn push_chunk(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut lines = Vec::new();
        let mut start = 0;
        for (idx, &b) in self.buf.iter().enumerate() {
            if b == b'\n' {
                let mut slice = &self.buf[start..idx];
                if slice.ends_with(b"\r") {
                    slice = &slice[..slice.len() - 1];
                }
                lines.push(String::from_utf8_lossy(slice).into_owned());
                start = idx + 1;
            }
        }
        if start > 0 {
            self.buf.drain(..start);
        }
        lines
    }

    fn finish(&mut self) -> Option<String> {
        if self.buf.is_empty() {
            return None;
        }
        let mut slice = self.buf.as_slice();
        if slice.ends_with(b"\r") {
            slice = &slice[..slice.len() - 1];
        }
        let line = String::from_utf8_lossy(slice).into_owned();
        self.buf.clear();
        Some(line)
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
            if let Some(piece) = val
                .get("choices")
                .and_then(|c| c.as_array())
                .and_then(|arr| arr.first())
                .and_then(|first| first.get("delta"))
                .and_then(|d| d.get("content"))
                .and_then(|c| c.as_str())
                .filter(|s| !s.is_empty())
            {
                SseEvent::Delta(piece.to_owned())
            } else {
                SseEvent::Ignore
            }
        }
        Err(e) => {
            eprintln!("[Yanxi SSE] 忽略畸形事件行: {e}");
            SseEvent::Ignore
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
        let clean = req.clean_text();
        let (system_prompt, mut prompt) = match req.preset {
            PromptPreset::Translate => (
                self.config.system_prompt.clone(),
                format!(
                    "Please translate the following text from {} into {}.\nOriginal text:\n{}",
                    req.source_lang, req.target_lang, clean
                ),
            ),
            PromptPreset::Academic => (
                "You are an academic translator and technical editor. Produce accurate, formal, concise scholarly prose in the requested target language while preserving domain terminology. Output ONLY the translated text without greetings or conversational filler.".to_string(),
                format!(
                    "Translate the following academic/technical text from {} into {} with precise terminology and formal scholarly register:\n\n{}",
                    req.source_lang, req.target_lang, clean
                ),
            ),
            PromptPreset::Polish => {
                let target_desc = if req.target_lang == "auto" {
                    "its original language".to_string()
                } else {
                    req.target_lang.clone()
                };
                (
                    "You are a native-level writing editor. Improve clarity, natural phrasing, and flow while preserving the exact original meaning. Output ONLY the polished text without explanations or quotes.".to_string(),
                    format!(
                        "Polish and refine the following text into natural, idiomatic {target_desc} (translate first if needed while preserving meaning):\n\n{clean}"
                    ),
                )
            }
            PromptPreset::Explain => (
                "You are a bilingual terminology and language tutor. Reply in the requested target language using concise Markdown (core meaning, brief etymology/domain context if helpful, and 1-2 short example sentences). Be concise and structured.".to_string(),
                format!(
                    "Explain the meaning, domain usage, and nuance of the following text in {}:\n\n{}",
                    req.target_lang, clean
                ),
            ),
        };

        if let Some(ref ctx) = req.context {
            prompt.push_str(&format!("\n\nContext information for reference:\n{ctx}"));
        }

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
        let mut done = false;

        while !done {
            let chunk = match response.chunk().await {
                Ok(Some(c)) => c,
                Ok(None) => break,
                Err(e) => return Ok(self.map_request_error(req, &e)),
            };
            for line in decoder.push_chunk(&chunk) {
                match parse_sse_data_line(&line) {
                    SseEvent::Ignore => {}
                    SseEvent::Done => {
                        done = true;
                        break;
                    }
                    SseEvent::Delta(piece) => {
                        accumulated.push_str(&piece);
                        on_delta(&piece);
                    }
                }
            }
        }

        if !done {
            if let Some(tail) = decoder.finish() {
                if let SseEvent::Delta(piece) = parse_sse_data_line(&tail) {
                    accumulated.push_str(&piece);
                    on_delta(&piece);
                }
            }
        }

        if accumulated.trim().is_empty() {
            Ok(TranslationResult::error(
                &req.text,
                "流式响应为空，未收到有效译文",
                &self.config.name,
            ))
        } else {
            Ok(self.build_success_result(req, &accumulated, start))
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

fn extract_message_content(body: &Value) -> Option<&str> {
    body.get("choices")
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|first| first.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
}

/// 截断错误响应体用于展示，按字符边界切割以避免多字节 UTF-8 造成 panic
fn truncate_error_body(err_text: &str) -> String {
    if err_text.chars().count() > 200 {
        format!("{}...", err_text.chars().take(200).collect::<String>())
    } else {
        err_text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                    SseEvent::Delta(piece) => out.push_str(&piece),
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
        assert_eq!(parse_sse_data_line(&tail), SseEvent::Delta("tail".into()));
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
