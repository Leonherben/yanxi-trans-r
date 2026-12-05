use serde::{Deserialize, Serialize};

/// Pure-Rust replacement for `([a-zA-Z]+)-\s*\n\s*([a-zA-Z]+)` to heal PDF
/// column line-wrap hyphenation without pulling in the `regex` crate.
fn repair_pdf_hyphenation(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'-' && i > 0 && bytes[i - 1].is_ascii_alphabetic() {
            let mut j = i + 1;
            let mut saw_newline = false;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                if bytes[j] == b'\n' {
                    saw_newline = true;
                }
                j += 1;
            }
            if saw_newline && j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                i = j;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// 对话/翻译场景预设（支持自由切换；非翻译场景优先路由至已配置的大模型引擎）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PromptPreset {
    #[default]
    Translate,
    Development,
    Academic,
    Polish,
    Explain,
}

impl PromptPreset {
    pub const ALL: [Self; 5] = [
        Self::Translate,
        Self::Development,
        Self::Academic,
        Self::Polish,
        Self::Explain,
    ];

    pub fn as_key(self) -> &'static str {
        match self {
            Self::Translate => "translate",
            Self::Development => "development",
            Self::Academic => "academic",
            Self::Polish => "polish",
            Self::Explain => "explain",
        }
    }

    pub fn from_key(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "development" | "dev" => Self::Development,
            "academic" => Self::Academic,
            "polish" => Self::Polish,
            "explain" => Self::Explain,
            _ => Self::Translate,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Translate => "翻译",
            Self::Development => "开发",
            Self::Academic => "学术",
            Self::Polish => "润色",
            Self::Explain => "解释",
        }
    }

    pub fn requires_llm(self) -> bool {
        !matches!(self, Self::Translate)
    }
}

/// 翻译请求实体
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslationRequest {
    pub text: String,
    pub source_lang: String,
    pub target_lang: String,
    pub context: Option<String>,
    #[serde(default)]
    pub preset: PromptPreset,
}

impl TranslationRequest {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            source_lang: "auto".into(),
            target_lang: "zh-CN".into(),
            context: None,
            preset: PromptPreset::Translate,
        }
    }

    pub fn with_langs(
        text: impl Into<String>,
        source_lang: impl Into<String>,
        target_lang: impl Into<String>,
    ) -> Self {
        Self {
            text: text.into(),
            source_lang: source_lang.into(),
            target_lang: target_lang.into(),
            context: None,
            preset: PromptPreset::Translate,
        }
    }

    pub fn with_preset(mut self, preset: PromptPreset) -> Self {
        self.preset = preset;
        self
    }

    /// 清洗待翻译文本：
    /// 1. 统一换行符
    /// 2. 自动修复学术论文双栏 PDF 跨行连字符截断 (例如 convo-\n lutional -> convolutional)
    /// 3. 合并多余换行符与空行
    pub fn clean_text(&self) -> String {
        if self.text.is_empty() {
            return String::new();
        }

        // 统一换行符
        let text = self.text.replace("\r\n", "\n").replace('\r', "\n");

        // 修复 PDF 英文跨行断词连字符
        let fixed = repair_pdf_hyphenation(&text);

        // 合并多余换行
        let lines: Vec<&str> = fixed
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();

        lines.join(" ")
    }
}

/// 翻译结果实体
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslationResult {
    pub original_text: String,
    pub translated_text: String,
    pub source_lang: String,
    pub target_lang: String,
    pub provider: String,
    pub latency_ms: f64,
    pub from_cache: bool,
    #[serde(default)]
    pub phonetic: Option<String>,
    #[serde(default)]
    pub detected_lang: Option<String>,
    #[serde(default)]
    pub preset: PromptPreset,
}

impl TranslationResult {
    pub fn is_success(&self) -> bool {
        !self.translated_text.is_empty() && !self.translated_text.starts_with("[Error]")
    }

    pub fn error(
        original_text: impl Into<String>,
        err_msg: impl Into<String>,
        provider: impl Into<String>,
    ) -> Self {
        Self {
            original_text: original_text.into(),
            translated_text: format!("[Error] {}", err_msg.into()),
            source_lang: "auto".into(),
            target_lang: "zh-CN".into(),
            provider: provider.into(),
            latency_ms: 0.0,
            from_cache: false,
            phonetic: None,
            detected_lang: None,
            preset: PromptPreset::Translate,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_preset_round_trips_keys_and_llm_requirements() {
        for preset in PromptPreset::ALL {
            assert_eq!(PromptPreset::from_key(preset.as_key()), preset);
            assert_eq!(preset.requires_llm(), preset != PromptPreset::Translate);
        }
        assert_eq!(PromptPreset::from_key("unknown"), PromptPreset::Translate);
        let legacy: TranslationResult = serde_json::from_str(
            r#"{"original_text":"hi","translated_text":"你好","source_lang":"en","target_lang":"zh-CN","provider":"microsoft","latency_ms":1.0,"from_cache":false}"#,
        )
        .unwrap();
        assert_eq!(legacy.preset, PromptPreset::Translate);
    }

    #[test]
    fn clean_text_repairs_pdf_hyphenation_without_breaking_compounds() {
        let req = TranslationRequest::new("convo-\n  lutional well-known\r\nneural net-\nworks");
        assert_eq!(req.clean_text(), "convolutional well-known neural networks");

        let unicode = TranslationRequest::new("中文测试-\n继续 English-\nword");
        assert_eq!(unicode.clean_text(), "中文测试- 继续 Englishword");
    }
}
