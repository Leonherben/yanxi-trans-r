#[cfg(not(windows))]
use std::io::Write;
#[cfg(not(windows))]
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accent {
    Uk,
    Us,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TtsVoice {
    EnUs,
    EnUk,
    ZhCn,
    Ja,
    Ko,
    Fr,
    De,
    Es,
}

impl From<Accent> for TtsVoice {
    fn from(value: Accent) -> Self {
        match value {
            Accent::Uk => TtsVoice::EnUk,
            Accent::Us => TtsVoice::EnUs,
        }
    }
}

pub fn has_english_text(text: &str) -> bool {
    text.chars().any(|c| c.is_ascii_alphabetic())
}

pub fn detect_tts_voice(text: &str, lang_hint: Option<&str>) -> TtsVoice {
    let has_kana = text.chars().any(|c| ('\u{3040}'..='\u{30FF}').contains(&c));
    let has_hangul = text.chars().any(|c| {
        ('\u{AC00}'..='\u{D7AF}').contains(&c)
            || ('\u{1100}'..='\u{11FF}').contains(&c)
            || ('\u{3130}'..='\u{318F}').contains(&c)
    });
    let has_han = text.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
    let has_cjk_script = has_kana || has_hangul || has_han;

    if let Some(hint) = lang_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = hint.to_ascii_lowercase();
        if lower != "auto" {
            if lower.starts_with("en") {
                return TtsVoice::EnUs;
            }
            if lower.starts_with("zh") && (has_cjk_script || !has_english_text(text)) {
                return TtsVoice::ZhCn;
            }
            if (lower == "ja" || lower == "jp") && (has_cjk_script || !has_english_text(text)) {
                return TtsVoice::Ja;
            }
            if lower.starts_with("ko") && (has_cjk_script || !has_english_text(text)) {
                return TtsVoice::Ko;
            }
            if lower.starts_with("fr") {
                return TtsVoice::Fr;
            }
            if lower.starts_with("de") {
                return TtsVoice::De;
            }
            if lower.starts_with("es") {
                return TtsVoice::Es;
            }
        }
    }

    if has_kana {
        return TtsVoice::Ja;
    }
    if has_hangul {
        return TtsVoice::Ko;
    }
    if has_han {
        return TtsVoice::ZhCn;
    }

    TtsVoice::EnUs
}

pub fn truncate_tts_text(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => &text[..idx],
        None => text,
    }
}

pub(crate) fn url_encode(input: &str) -> String {
    let mut encoded = String::new();
    for byte in input.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            b' ' => encoded.push_str("%20"),
            _ => {
                encoded.push_str(&format!("%{:02X}", byte));
            }
        }
    }
    encoded
}

pub fn build_tts_urls(clean: &str, voice: TtsVoice) -> Vec<String> {
    let bounded = truncate_tts_text(clean.trim(), 200);
    if bounded.is_empty() {
        return Vec::new();
    }
    let encoded = url_encode(bounded);
    let is_single_word = !bounded.contains(' ');
    let mut sources = Vec::new();

    match voice {
        TtsVoice::EnUs | TtsVoice::EnUk => {
            let accent_code = if voice == TtsVoice::EnUk { "1" } else { "2" };
            let tl = if voice == TtsVoice::EnUk {
                "en-GB"
            } else {
                "en-US"
            };
            if is_single_word {
                sources.push(format!(
                    "https://dict.youdao.com/dictvoice?audio={encoded}&type={accent_code}"
                ));
            }
            sources.push(format!(
                "https://fanyi.baidu.com/gettts?lan=en&text={encoded}&spd=3&source=web&voice={}",
                if voice == TtsVoice::EnUk { "2" } else { "1" }
            ));
            if is_single_word {
                sources.push(format!(
                    "https://dict.youdao.com/dictvoice?audio={encoded}&type={accent_code}"
                ));
            }
            sources.push(format!(
                "https://translate.google.com/translate_tts?ie=UTF-8&tl={tl}&client=tw-ob&q={encoded}"
            ));
        }
        TtsVoice::ZhCn => {
            sources.push(format!(
                "https://fanyi.baidu.com/gettts?lan=zh&text={encoded}&spd=4&source=web"
            ));
            sources.push(format!(
                "https://translate.google.com/translate_tts?ie=UTF-8&tl=zh-CN&client=tw-ob&q={encoded}"
            ));
        }
        TtsVoice::Ja => {
            sources.push(format!(
                "https://dict.youdao.com/dictvoice?audio={encoded}&le=jap"
            ));
            sources.push(format!(
                "https://fanyi.baidu.com/gettts?lan=jp&text={encoded}&spd=4&source=web"
            ));
            sources.push(format!(
                "https://translate.google.com/translate_tts?ie=UTF-8&tl=ja&client=tw-ob&q={encoded}"
            ));
        }
        TtsVoice::Ko => {
            sources.push(format!(
                "https://dict.youdao.com/dictvoice?audio={encoded}&le=ko"
            ));
            sources.push(format!(
                "https://fanyi.baidu.com/gettts?lan=kor&text={encoded}&spd=4&source=web"
            ));
            sources.push(format!(
                "https://translate.google.com/translate_tts?ie=UTF-8&tl=ko&client=tw-ob&q={encoded}"
            ));
        }
        TtsVoice::Fr => {
            sources.push(format!(
                "https://dict.youdao.com/dictvoice?audio={encoded}&le=fr"
            ));
            sources.push(format!(
                "https://fanyi.baidu.com/gettts?lan=fra&text={encoded}&spd=4&source=web"
            ));
            sources.push(format!(
                "https://translate.google.com/translate_tts?ie=UTF-8&tl=fr&client=tw-ob&q={encoded}"
            ));
        }
        TtsVoice::De => {
            sources.push(format!(
                "https://fanyi.baidu.com/gettts?lan=de&text={encoded}&spd=4&source=web"
            ));
            sources.push(format!(
                "https://translate.google.com/translate_tts?ie=UTF-8&tl=de&client=tw-ob&q={encoded}"
            ));
        }
        TtsVoice::Es => {
            sources.push(format!(
                "https://fanyi.baidu.com/gettts?lan=spa&text={encoded}&spd=4&source=web"
            ));
            sources.push(format!(
                "https://translate.google.com/translate_tts?ie=UTF-8&tl=es&client=tw-ob&q={encoded}"
            ));
        }
    }

    sources
}

pub(crate) fn is_valid_audio_payload(content_type: Option<&str>, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    if let Some(ct) = content_type {
        let mime = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if mime.starts_with("text/")
            || mime.starts_with("application/json")
            || mime.starts_with("application/xml")
            || mime.starts_with("application/xhtml")
            || mime.starts_with("application/javascript")
        {
            return false;
        }
    }
    let trimmed = bytes.trim_ascii_start();
    if trimmed.starts_with(b"<") || trimmed.starts_with(b"{") || trimmed.starts_with(b"[") {
        return false;
    }
    true
}

/// 播放指定语种文本的真人发音。
pub async fn play_speech(text: &str, voice: TtsVoice) {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return;
    }

    let sources = build_tts_urls(&clean, voice);
    if sources.is_empty() {
        return;
    }
    let Ok(client) = build_tts_client() else {
        return;
    };
    let user_agent = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

    let mut got_any_audio = false;
    for url in sources {
        let Some(bytes) = fetch_source_audio(&client, &url, user_agent).await else {
            continue;
        };
        got_any_audio = true;
        if tokio::task::spawn_blocking(move || play_bytes_sync(bytes))
            .await
            .unwrap_or(false)
        {
            return;
        }
    }

    if !got_any_audio {
        eprintln!("[Yanxi TTS] 无法从发音服务获取有效音频数据 ({voice:?})");
    } else {
        eprintln!("[Yanxi TTS] 所有发音服务的音频均无法解码或播放 ({voice:?})");
    }
}

/// 播放指定文本的英语发音（兼容旧签名）。
/// Linux 下优先经 gst-launch-1.0 的 stdin 内存管道流式播放，其余播放器（pw-play / paplay / mpv）
/// 使用 `/dev/shm` 临时文件播完即删；Windows 端使用 `%TEMP%` 临时文件经 `mciSendStringW` 播放并在结束后删除。
pub async fn play_pronunciation(text: &str, accent: Accent) {
    play_speech(text, accent.into()).await;
}

fn build_tts_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .connect_timeout(std::time::Duration::from_secs(5))
        .build()
}

async fn fetch_source_audio(
    client: &reqwest::Client,
    url: &str,
    user_agent: &str,
) -> Option<Vec<u8>> {
    for attempt in 0..2 {
        match client
            .get(url)
            .header(reqwest::header::USER_AGENT, user_agent)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                let content_type = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                if let Ok(bytes) = resp.bytes().await {
                    if is_valid_audio_payload(content_type.as_deref(), &bytes) {
                        return Some(bytes.to_vec());
                    }
                }
            }
            Ok(resp) if attempt == 0 && resp.status().is_server_error() => {}
            _ if attempt == 0 => {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            _ => break,
        }
    }
    None
}

/// Try the configured voice sources in order. A transient reset must not make
/// pronunciation fail outright, so every source gets a bounded retry.
#[cfg(test)]
async fn fetch_speech_audio(clean: &str, voice: TtsVoice) -> Option<Vec<u8>> {
    let sources = build_tts_urls(clean, voice);
    if sources.is_empty() {
        return None;
    }
    let client = build_tts_client().ok()?;
    let user_agent = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

    for url in sources {
        if let Some(bytes) = fetch_source_audio(&client, &url, user_agent).await {
            return Some(bytes);
        }
    }
    None
}

#[cfg(not(windows))]
static LINUX_TTS_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(not(windows))]
pub(crate) fn next_linux_tts_shm_path() -> std::path::PathBuf {
    let pid = std::process::id();
    let seq = LINUX_TTS_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::path::PathBuf::from(format!("/dev/shm/yanxi_tts_{pid}_{seq}.mp3"))
}

#[cfg(not(windows))]
struct TempAudioGuard(std::path::PathBuf);

#[cfg(not(windows))]
impl Drop for TempAudioGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Decode and play in RAM. Each player is tried by its real exit status, so a
/// player that starts but cannot open the audio device falls through to the next.
#[cfg(not(windows))]
fn play_bytes_sync(bytes: Vec<u8>) -> bool {
    // 1. GStreamer streaming from stdin: no file at all.
    if let Ok(mut child) = Command::new("gst-launch-1.0")
        .args([
            "-q",
            "fdsrc",
            "!",
            "decodebin",
            "!",
            "audioconvert",
            "!",
            "audioresample",
            "!",
            "autoaudiosink",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&bytes);
        }
        if child.wait().map(|status| status.success()).unwrap_or(false) {
            return true;
        }
    }

    // 2. Shared memory file in /dev/shm with unique per-playback name, removed on Drop.
    let shm_path = next_linux_tts_shm_path();
    let _cleanup = TempAudioGuard(shm_path.clone());
    if std::fs::write(&shm_path, &bytes).is_err() {
        eprintln!("[Yanxi TTS] 无法写入临时音频");
        return false;
    }
    let shm_str = shm_path.to_string_lossy().into_owned();
    let candidates: [(&str, Vec<&str>); 3] = [
        ("pw-play", vec![]),
        ("paplay", vec![]),
        ("mpv", vec!["--no-video", "--really-quiet"]),
    ];
    for (player, extra) in candidates {
        let mut args: Vec<&str> = extra;
        args.push(&shm_str);
        let ok = Command::new(player)
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if ok {
            return true;
        }
    }
    eprintln!(
        "[Yanxi TTS] 未能通过系统音频服务播放 (已尝试 gst-launch-1.0 / pw-play / paplay / mpv)"
    );
    false
}

#[cfg(windows)]
fn play_bytes_sync(bytes: Vec<u8>) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    use windows::Win32::Media::Multimedia::mciSendStringW;
    use windows::core::HSTRING;

    static TTS_SEQ: AtomicU64 = AtomicU64::new(0);

    let pid = std::process::id();
    let seq = TTS_SEQ.fetch_add(1, Ordering::Relaxed);
    let (ext, mci_type) = if bytes.starts_with(b"RIFF") {
        ("wav", "waveaudio")
    } else {
        ("mp3", "mpegvideo")
    };
    let temp_path = std::env::temp_dir().join(format!("yanxi_tts_{pid}_{seq}.{ext}"));
    if std::fs::write(&temp_path, &bytes).is_err() {
        eprintln!("[Yanxi TTS] 无法写入临时音频文件");
        return false;
    }

    let alias = format!("yanxi_tts_{pid}_{seq}");
    let send_mci = |cmd: &str| -> u32 {
        let wide = HSTRING::from(cmd);
        unsafe { mciSendStringW(&wide, None, None) }
    };

    let open_cmd = format!(
        "open \"{}\" type {mci_type} alias {alias}",
        temp_path.display()
    );
    let open_err = send_mci(&open_cmd);
    let mut played = false;
    if open_err == 0 {
        let play_err = send_mci(&format!("play {alias} wait"));
        if play_err == 0 {
            played = true;
        } else {
            eprintln!("[Yanxi TTS] Windows 音频播放失败 (MCI 错误码: {play_err})");
        }
        let _ = send_mci(&format!("close {alias}"));
    } else {
        eprintln!("[Yanxi TTS] Windows 音频打开失败 (MCI 错误码: {open_err})");
    }

    let _ = std::fs::remove_file(&temp_path);
    played
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_has_english_text() {
        assert!(has_english_text("hello"));
        assert!(has_english_text("Hello, 世界!"));
        assert!(!has_english_text("你好，世界！12345"));
        assert!(!has_english_text("   "));
    }

    #[test]
    #[ignore = "requires network access for the real voice services"]
    fn fetches_real_audio_for_word() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let bytes = runtime.block_on(fetch_speech_audio("Save", TtsVoice::EnUs));
        let bytes = bytes.expect("no voice source returned audio");
        assert!(bytes.len() > 500, "audio too small: {}", bytes.len());
    }

    #[test]
    #[ignore = "requires network and a real audio device"]
    fn plays_real_audio_end_to_end() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(play_pronunciation("Save", Accent::Us));
    }

    #[test]
    fn test_url_encode() {
        assert_eq!(url_encode("hello world"), "hello%20world");
        assert_eq!(url_encode("test&query=1"), "test%26query%3D1");
    }

    #[test]
    fn detects_multilingual_voices_and_honors_explicit_hints() {
        assert_eq!(detect_tts_voice("hello world", Some("auto")), TtsVoice::EnUs);
        assert_eq!(detect_tts_voice("こんにちは", Some("auto")), TtsVoice::Ja);
        assert_eq!(detect_tts_voice("안녕하세요", None), TtsVoice::Ko);
        assert_eq!(detect_tts_voice("你好世界", Some("auto")), TtsVoice::ZhCn);
        assert_eq!(detect_tts_voice("Bonjour", Some("fr")), TtsVoice::Fr);
        assert_eq!(detect_tts_voice("Hallo", Some("de")), TtsVoice::De);
        assert_eq!(detect_tts_voice("Hola", Some("es")), TtsVoice::Es);
    }

    #[test]
    fn builds_multilingual_urls_and_truncates_utf8_safely() {
        let long_cjk = "中".repeat(250);
        let truncated = truncate_tts_text(&long_cjk, 200);
        assert_eq!(truncated.chars().count(), 200);

        let uk_urls = build_tts_urls("hello", TtsVoice::EnUk);
        assert!(uk_urls.iter().any(|u| u.contains("dictvoice") && u.contains("type=1")));
        assert!(uk_urls.iter().any(|u| u.contains("lan=en") && u.contains("voice=2")));

        let ja_urls = build_tts_urls("東京", TtsVoice::Ja);
        assert!(ja_urls.iter().any(|u| u.contains("le=jap")));
        assert!(ja_urls.iter().any(|u| u.contains("lan=jp")));
        assert!(ja_urls.iter().any(|u| u.contains("tl=ja")));

        let fr_urls = build_tts_urls("bonjour", TtsVoice::Fr);
        assert!(fr_urls.iter().any(|u| u.contains("le=fr")));
        assert!(fr_urls.iter().any(|u| u.contains("lan=fra")));
        assert!(fr_urls.iter().any(|u| u.contains("tl=fr")));
    }

    #[test]
    fn rejects_non_audio_http_200_payloads() {
        assert!(!is_valid_audio_payload(Some("audio/mpeg"), b""));
        assert!(!is_valid_audio_payload(
            Some("text/html; charset=utf-8"),
            b"ID3fake"
        ));
        assert!(!is_valid_audio_payload(
            Some("application/json"),
            b"ID3fake"
        ));
        assert!(!is_valid_audio_payload(
            None,
            b"  \n<!DOCTYPE html><html>error</html>"
        ));
        assert!(!is_valid_audio_payload(None, br#"{"errno": 1}"#));
        assert!(is_valid_audio_payload(
            Some("audio/mpeg"),
            b"ID3\x03\x00\x00\x00"
        ));
        assert!(is_valid_audio_payload(None, b"RIFF\x24\x00\x00\x00WAVE"));
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_tts_shm_paths_are_unique_per_playback() {
        let p1 = next_linux_tts_shm_path();
        let p2 = next_linux_tts_shm_path();
        assert_ne!(p1, p2);
        assert!(p1.starts_with("/dev/shm"));
        assert!(p2.starts_with("/dev/shm"));
    }
}
