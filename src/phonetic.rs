use std::time::Duration;

use reqwest::header::USER_AGENT;
use serde_json::Value;

const PHONETIC_TIMEOUT_SECS: u64 = 3;

/// Returns true only when the source language is English or `auto` without contrary
/// detected-language evidence (so explicit non-English words like `de` -> `zh-CN` "Gift"
/// are never hijacked by the English dictionary or IPA lookup).
pub fn is_english_source_eligible(source_lang: &str, detected_lang: Option<&str>) -> bool {
    let src = source_lang.trim().to_ascii_lowercase();
    if src == "en" || src.starts_with("en-") || src.starts_with("en_") {
        return true;
    }
    if src == "auto" || src.is_empty() {
        if let Some(det) = detected_lang {
            let d = det.trim().to_ascii_lowercase();
            if !d.is_empty() && d != "auto" && !(d == "en" || d.starts_with("en-") || d.starts_with("en_")) {
                return false;
            }
        }
        return true;
    }
    false
}

/// Normalize a single English word lookup candidate; returns `None` for phrases, CJK, or noise.
pub fn normalize_english_word(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 48 || trimmed.chars().any(char::is_whitespace) {
        return None;
    }

    let mut chars = trimmed.chars();
    let first = chars.next()?;
    let last = trimmed.chars().next_back()?;
    if !first.is_ascii_alphabetic() || !last.is_ascii_alphabetic() {
        return None;
    }

    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphabetic() || c == '-' || c == '\'')
    {
        return None;
    }

    Some(trimmed.to_ascii_lowercase())
}

fn format_ipa(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('/') || trimmed.starts_with('[') {
        Some(trimmed.to_string())
    } else {
        Some(format!("/{trimmed}/"))
    }
}

/// Extract an IPA phonetic string from Free Dictionary API JSON (`api.dictionaryapi.dev`).
pub fn parse_free_dict_phonetic(json: &Value) -> Option<String> {
    let entry = json.as_array()?.first()?;

    if let Some(phonetics) = entry.get("phonetics").and_then(|v| v.as_array()) {
        // Prefer an entry that has both IPA text and an audio link when available.
        let with_audio = phonetics.iter().find_map(|item| {
            let audio = item.get("audio")?.as_str()?.trim();
            let text = item.get("text")?.as_str()?;
            if audio.is_empty() {
                None
            } else {
                format_ipa(text)
            }
        });
        if with_audio.is_some() {
            return with_audio;
        }

        let any_text = phonetics
            .iter()
            .find_map(|item| item.get("text").and_then(|v| v.as_str()).and_then(format_ipa));
        if any_text.is_some() {
            return any_text;
        }
    }

    entry
        .get("phonetic")
        .and_then(|v| v.as_str())
        .and_then(format_ipa)
}

/// Extract UK/US IPA phonetic string from Youdao dictionary JSON (`dict.youdao.com/jsonapi`).
pub fn parse_youdao_phonetic(json: &Value) -> Option<String> {
    let word_entry = json.get("ec")?.get("word")?.as_array()?.first()?;
    let uk = word_entry
        .get("ukphone")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let us = word_entry
        .get("usphone")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (uk, us) {
        (Some(uk), Some(us)) if uk != us => Some(format!("英 /{uk}/ · 美 /{us}/")),
        (_, Some(us)) => format_ipa(us),
        (Some(uk), None) => format_ipa(uk),
        (None, None) => None,
    }
}

/// Fetch English word IPA asynchronously (Free Dictionary API -> Youdao JSON fallback).
pub async fn fetch_english_phonetic(text: &str) -> Option<String> {
    let word = normalize_english_word(text)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(PHONETIC_TIMEOUT_SECS))
        .build()
        .ok()?;

    let encoded = crate::tts::url_encode(&word);
    let free_url = format!("https://api.dictionaryapi.dev/api/v2/entries/en/{encoded}");
    if let Ok(resp) = client
        .get(&free_url)
        .header(USER_AGENT, "yanxi-trans-r/0.8")
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(json) = resp.json::<Value>().await {
                if let Some(phonetic) = parse_free_dict_phonetic(&json) {
                    return Some(phonetic);
                }
            }
        }
    }

    let youdao_url = format!("https://dict.youdao.com/jsonapi?q={encoded}");
    if let Ok(resp) = client
        .get(&youdao_url)
        .header(USER_AGENT, "Mozilla/5.0")
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(json) = resp.json::<Value>().await {
                return parse_youdao_phonetic(&json);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_english_word_accepts_single_words_and_rejects_phrases() {
        assert_eq!(normalize_english_word("  Hello  ").as_deref(), Some("hello"));
        assert_eq!(
            normalize_english_word("well-known").as_deref(),
            Some("well-known")
        );
        assert_eq!(normalize_english_word("don't").as_deref(), Some("don't"));
        assert_eq!(normalize_english_word("hello world"), None);
        assert_eq!(normalize_english_word(""), None);
        assert_eq!(normalize_english_word("你好"), None);
        assert_eq!(normalize_english_word("hello!"), None);
        assert_eq!(normalize_english_word(&"a".repeat(49)), None);
    }

    #[test]
    fn parses_free_dictionary_phonetic_with_audio_preference_and_fallback() {
        let with_audio = serde_json::json!([{
            "phonetic": "/həˈloʊ/",
            "phonetics": [
                { "text": "/hɛˈləʊ/", "audio": "" },
                { "text": "həˈloʊ", "audio": "https://example.com/hello.mp3" }
            ]
        }]);
        assert_eq!(
            parse_free_dict_phonetic(&with_audio).as_deref(),
            Some("/həˈloʊ/")
        );

        let fallback_top = serde_json::json!([{
            "phonetic": "/tɛst/",
            "phonetics": []
        }]);
        assert_eq!(
            parse_free_dict_phonetic(&fallback_top).as_deref(),
            Some("/tɛst/")
        );
    }

    #[test]
    fn parses_youdao_uk_and_us_phonetics() {
        let dual = serde_json::json!({
            "ec": {
                "word": [{
                    "ukphone": "həˈləʊ",
                    "usphone": "həˈloʊ"
                }]
            }
        });
        assert_eq!(
            parse_youdao_phonetic(&dual).as_deref(),
            Some("英 /həˈləʊ/ · 美 /həˈloʊ/")
        );

        let single = serde_json::json!({
            "ec": {
                "word": [{
                    "ukphone": "test",
                    "usphone": "test"
                }]
            }
        });
        assert_eq!(parse_youdao_phonetic(&single).as_deref(), Some("/test/"));
    }

    #[test]
    fn english_source_eligibility_rejects_explicit_or_detected_non_english() {
        assert!(is_english_source_eligible("en", None));
        assert!(is_english_source_eligible("en-US", None));
        assert!(is_english_source_eligible("auto", None));
        assert!(is_english_source_eligible("auto", Some("en")));
        assert!(!is_english_source_eligible("de", None));
        assert!(!is_english_source_eligible("fr", Some("en")));
        assert!(!is_english_source_eligible("auto", Some("de")));
    }
}
