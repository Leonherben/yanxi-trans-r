use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use reqwest::Client;
use reqwest::header::USER_AGENT;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;

use crate::models::{PromptPreset, TranslationResult};
use crate::phonetic::{normalize_english_word, parse_free_dict_phonetic, parse_youdao_phonetic};

const ONLINE_DICT_TIMEOUT_SECS: u64 = 3;

static HTTP_CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .connect_timeout(Duration::from_secs(ONLINE_DICT_TIMEOUT_SECS))
        .timeout(Duration::from_secs(ONLINE_DICT_TIMEOUT_SECS))
        .build()
        .unwrap_or_else(|_| Client::new())
});

/// Structured bilingual dictionary entry returned for single English word lookups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictionaryEntry {
    pub word: String,
    pub phonetic: Option<String>,
    pub senses: Vec<String>,
    pub exchange: Option<String>,
    pub tags: Option<String>,
    pub source: &'static str,
}

impl DictionaryEntry {
    /// Format multi-sense meanings as compact Markdown rendered by the popup's Markdown layout.
    pub fn format_markdown(&self) -> String {
        let mut lines = Vec::with_capacity(self.senses.len() + 2);
        for sense in &self.senses {
            lines.push(format_sense_markdown(sense));
        }

        let mut meta = Vec::new();
        if let Some(ref ex) = self.exchange {
            if !ex.is_empty() {
                meta.push(format!("`{ex}`"));
            }
        }
        if let Some(ref tags) = self.tags {
            if !tags.is_empty() {
                meta.push(format!("`{tags}`"));
            }
        }
        if !meta.is_empty() {
            lines.push(String::new());
            lines.push(meta.join("  "));
        }

        lines.join("\n")
    }

    pub fn into_translation_result(
        self,
        original_text: &str,
        source_lang: &str,
        target_lang: &str,
        latency_ms: f64,
    ) -> TranslationResult {
        let formatted = self.format_markdown();
        TranslationResult {
            original_text: original_text.trim().to_string(),
            translated_text: formatted,
            source_lang: source_lang.to_string(),
            target_lang: target_lang.to_string(),
            provider: "dictionary".into(),
            latency_ms: (latency_ms * 10.0).round() / 10.0,
            from_cache: false,
            phonetic: self.phonetic,
            detected_lang: Some("en".into()),
            preset: PromptPreset::Translate,
        }
    }
}

/// Default location for the optional offline SQLite dictionary (`~/.local/share/yanxi/dict.db`).
pub fn default_dict_paths() -> Vec<PathBuf> {
    let dir = dirs::data_dir()
        .or_else(dirs::config_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("yanxi");
    vec![
        dir.join("dict.db"),
        dir.join("ecdict.db"),
        dir.join("stardict.db"),
    ]
}

/// Lazy-opened read-only SQLite dictionary reader (0 KB idle RAM until first word lookup).
struct LocalSqliteDict {
    paths: Vec<PathBuf>,
    conn: OnceLock<Option<Mutex<Connection>>>,
}

impl LocalSqliteDict {
    fn new(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            conn: OnceLock::new(),
        }
    }

    fn open_connection(&self) -> Option<&Mutex<Connection>> {
        self.conn
            .get_or_init(|| {
                for path in &self.paths {
                    if !path.is_file() {
                        continue;
                    }
                    if let Ok(conn) = open_readonly_dict(path) {
                        println!("[Yanxi Dict] 已加载本地离线词典: {}", path.display());
                        return Some(Mutex::new(conn));
                    }
                }
                None
            })
            .as_ref()
    }

    fn lookup(&self, word: &str) -> Option<DictionaryEntry> {
        let conn_mutex = self.open_connection()?;
        let conn = conn_mutex.lock().ok()?;
        lookup_word_in_conn(&conn, word)
    }
}

fn open_readonly_dict(path: &Path) -> Result<Connection, rusqlite::Error> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // Cap SQLite page cache at ~1 MB so offline lookups remain featherweight.
    let _ = conn.execute_batch("PRAGMA cache_size = -1024; PRAGMA query_only = ON;");
    Ok(conn)
}

fn lookup_word_in_conn(conn: &Connection, word: &str) -> Option<DictionaryEntry> {
    let row = query_stardict_exact(conn, word)?;
    let senses = parse_ecdict_senses(
        row.translation
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(row.definition.as_deref())?,
    );
    if senses.is_empty() {
        return None;
    }

    let phonetic = row
        .phonetic
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|p| {
            if p.starts_with('/') || p.starts_with('[') {
                p.to_string()
            } else {
                format!("/{p}/")
            }
        });

    let exchange = row
        .exchange
        .as_deref()
        .and_then(format_ecdict_exchange);
    let tags = row.tag.as_deref().and_then(format_ecdict_tags);

    Some(DictionaryEntry {
        word: row.word,
        phonetic,
        senses,
        exchange,
        tags,
        source: "local_dict",
    })
}

struct RawDictRow {
    word: String,
    phonetic: Option<String>,
    translation: Option<String>,
    definition: Option<String>,
    tag: Option<String>,
    exchange: Option<String>,
}

fn query_stardict_exact(conn: &Connection, word: &str) -> Option<RawDictRow> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT word, phonetic, translation, definition, tag, exchange
             FROM stardict
             WHERE word = ?1
             LIMIT 1",
        )
        .ok()?;

    if let Ok(row) = stmt.query_row(params![word], map_raw_dict_row) {
        return Some(row);
    }

    // Fallback to case-insensitive match if capitalized forms exist (e.g. "Rust", "HTTP").
    let mut stmt_ci = conn
        .prepare_cached(
            "SELECT word, phonetic, translation, definition, tag, exchange
             FROM stardict
             WHERE word = ?1 COLLATE NOCASE
             LIMIT 1",
        )
        .ok()?;
    stmt_ci.query_row(params![word], map_raw_dict_row).ok()
}

fn map_raw_dict_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawDictRow> {
    Ok(RawDictRow {
        word: row.get(0)?,
        phonetic: row.get(1)?,
        translation: row.get(2)?,
        definition: row.get(3)?,
        tag: row.get(4)?,
        exchange: row.get(5)?,
    })
}

/// Hybrid English single-word dictionary:
/// 1. Local indexed SQLite dictionary (`~/.local/share/yanxi/dict.db`, <1ms, offline, lazy-opened).
/// 2. Online Youdao bilingual JSON API (multi-sense POS + UK/US IPA + word forms).
/// 3. Online Free Dictionary API fallback (English POS definitions + IPA).
#[derive(Clone)]
pub struct DictionaryService {
    local: Option<Arc<LocalSqliteDict>>,
    enable_online: bool,
}

impl DictionaryService {
    pub fn system() -> Self {
        Self {
            local: Some(Arc::new(LocalSqliteDict::new(default_dict_paths()))),
            enable_online: true,
        }
    }

    pub fn disabled() -> Self {
        Self {
            local: None,
            enable_online: false,
        }
    }

    #[cfg(test)]
    pub fn from_local_path(path: PathBuf) -> Self {
        Self {
            local: Some(Arc::new(LocalSqliteDict::new(vec![path]))),
            enable_online: false,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.local.is_some() || self.enable_online
    }

    /// Lookup a single English word, returning `None` for phrases, non-English text, or misses.
    pub async fn lookup_english_word(
        &self,
        text: &str,
        prefer_chinese: bool,
    ) -> Option<(DictionaryEntry, f64)> {
        if !self.is_enabled() {
            return None;
        }
        let word = normalize_english_word(text)?;
        let start = Instant::now();

        // 1. Instant local offline SQLite lookup (< 1 ms, zero network).
        if let Some(ref local) = self.local {
            let local_clone = Arc::clone(local);
            let word_clone = word.clone();
            if let Ok(Some(entry)) =
                tokio::task::spawn_blocking(move || local_clone.lookup(&word_clone)).await
            {
                let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
                return Some((entry, latency_ms));
            }
        }

        // 2. Online bilingual dictionary fallback.
        if self.enable_online {
            if let Some(entry) = fetch_online_dictionary(&word, prefer_chinese).await {
                let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
                return Some((entry, latency_ms));
            }
        }

        None
    }
}

async fn fetch_online_dictionary(word: &str, prefer_chinese: bool) -> Option<DictionaryEntry> {
    let encoded = crate::tts::url_encode(word);

    if prefer_chinese {
        let youdao_url = format!("https://dict.youdao.com/jsonapi?q={encoded}");
        if let Ok(resp) = HTTP_CLIENT
            .get(&youdao_url)
            .header(USER_AGENT, "Mozilla/5.0")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(json) = resp.json::<Value>().await {
                    if let Some(entry) = parse_youdao_dictionary(word, &json) {
                        return Some(entry);
                    }
                }
            }
        }
    }

    let free_url = format!("https://api.dictionaryapi.dev/api/v2/entries/en/{encoded}");
    if let Ok(resp) = HTTP_CLIENT
        .get(&free_url)
        .header(USER_AGENT, "yanxi-trans-r/0.8")
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(json) = resp.json::<Value>().await {
                if let Some(entry) = parse_free_dictionary(word, &json) {
                    return Some(entry);
                }
            }
        }
    }

    None
}

/// Parse Youdao `dict.youdao.com/jsonapi` JSON into a multi-sense `DictionaryEntry`.
pub fn parse_youdao_dictionary(word: &str, json: &Value) -> Option<DictionaryEntry> {
    let ec = json.get("ec")?;
    let word_entry = ec.get("word")?.as_array()?.first()?;

    let mut senses = Vec::new();
    if let Some(trs) = word_entry.get("trs").and_then(|v| v.as_array()) {
        for item in trs {
            if let Some(lines) = item
                .get("tr")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
                .and_then(|obj| obj.get("l"))
                .and_then(|l| l.get("i"))
                .and_then(|i| i.as_array())
            {
                for line in lines {
                    if let Some(text) = line.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        senses.push(text.to_string());
                    }
                }
            }
        }
    }

    if senses.is_empty() {
        return None;
    }

    let phonetic = parse_youdao_phonetic(json);

    let exchange = word_entry
        .get("wfs")
        .and_then(|v| v.as_array())
        .map(|wfs| {
            wfs.iter()
                .filter_map(|item| {
                    let wf = item.get("wf")?;
                    let name = wf.get("name")?.as_str()?.trim();
                    let val = wf.get("value")?.as_str()?.trim();
                    if name.is_empty() || val.is_empty() {
                        None
                    } else {
                        Some(format!("{name} {val}"))
                    }
                })
                .collect::<Vec<_>>()
        })
        .filter(|parts| !parts.is_empty())
        .map(|parts| parts.join(" · "));

    let tags = ec
        .get("exam_type")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .collect::<Vec<_>>()
        })
        .filter(|parts| !parts.is_empty())
        .map(|parts| parts.join(" · "));

    Some(DictionaryEntry {
        word: word.to_string(),
        phonetic,
        senses,
        exchange,
        tags,
        source: "youdao_dict",
    })
}

/// Parse Free Dictionary API JSON (`api.dictionaryapi.dev`) into a multi-sense `DictionaryEntry`.
pub fn parse_free_dictionary(word: &str, json: &Value) -> Option<DictionaryEntry> {
    let entry = json.as_array()?.first()?;
    let meanings = entry.get("meanings")?.as_array()?;

    let mut senses = Vec::new();
    for meaning in meanings.iter().take(4) {
        let pos = meaning
            .get("partOfSpeech")
            .and_then(|v| v.as_str())
            .map(abbreviate_pos)
            .unwrap_or("");
        let defs = meaning
            .get("definitions")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|d| d.get("definition").and_then(|v| v.as_str()).map(str::trim))
                    .filter(|s| !s.is_empty())
                    .take(2)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if !defs.is_empty() {
            let joined = defs.join("; ");
            if pos.is_empty() {
                senses.push(joined);
            } else {
                senses.push(format!("{pos} {joined}"));
            }
        }
    }

    if senses.is_empty() {
        return None;
    }

    Some(DictionaryEntry {
        word: word.to_string(),
        phonetic: parse_free_dict_phonetic(json),
        senses,
        exchange: None,
        tags: None,
        source: "free_dict",
    })
}

fn abbreviate_pos(pos: &str) -> &'static str {
    match pos.trim().to_ascii_lowercase().as_str() {
        "noun" => "n.",
        "verb" => "v.",
        "adjective" => "adj.",
        "adverb" => "adv.",
        "preposition" => "prep.",
        "conjunction" => "conj.",
        "pronoun" => "pron.",
        "interjection" => "int.",
        "determiner" | "article" => "art.",
        _ => "",
    }
}

/// Parse ECDICT newline-separated senses (`n. 银行\nv. 存入银行` or literal `\n`).
pub fn parse_ecdict_senses(raw: &str) -> Vec<String> {
    raw.replace("\\n", "\n")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(6)
        .map(str::to_string)
        .collect()
}

/// Format a single sense line with bold part-of-speech tag if present (e.g. `n. 银行` -> `**n.** 银行`).
fn format_sense_markdown(sense: &str) -> String {
    const POS_PREFIXES: &[&str] = &[
        "n.", "v.", "vt.", "vi.", "adj.", "adv.", "prep.", "conj.", "pron.", "art.", "int.",
        "num.", "aux.", "abbr.", "pl.", "a.", "ad.",
    ];
    for prefix in POS_PREFIXES {
        if let Some(rest) = sense.strip_prefix(prefix) {
            let body = rest.trim_start();
            if !body.is_empty() {
                return format!("**{prefix}** {body}");
            }
        }
    }
    sense.to_string()
}

/// Parse ECDICT `exchange` field (`p:ran/d:run/i:running/3:runs/s:runs`) into concise Chinese labels.
pub fn format_ecdict_exchange(raw: &str) -> Option<String> {
    let mut parts = Vec::new();
    for item in raw.split('/') {
        let Some((code, form)) = item.split_once(':') else {
            continue;
        };
        let form = form.trim();
        if form.is_empty() {
            continue;
        }
        let label = match code.trim() {
            "s" => "复数",
            "p" => "过去式",
            "d" => "过去分词",
            "i" => "现在分词",
            "3" => "三单",
            "r" => "比较级",
            "t" => "最高级",
            "0" => "原形",
            _ => continue,
        };
        parts.push(format!("{label} {form}"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Parse ECDICT `tag` field (`zk gk cet4 cet6 ielts`) into readable badges.
pub fn format_ecdict_tags(raw: &str) -> Option<String> {
    let mut out = Vec::new();
    for token in raw.split_whitespace() {
        let label = match token.to_ascii_lowercase().as_str() {
            "zk" => "中考",
            "gk" => "高考",
            "cet4" => "CET4",
            "cet6" => "CET6",
            "ky" => "考研",
            "toefl" => "TOEFL",
            "ielts" => "IELTS",
            "gre" => "GRE",
            _ => continue,
        };
        if !out.contains(&label) {
            out.push(label);
        }
    }
    (!out.is_empty()).then(|| out.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_youdao_multi_sense_entry_and_formats_markdown() {
        let json = serde_json::json!({
            "ec": {
                "exam_type": ["CET4", "CET6", "IELTS"],
                "word": [{
                    "ukphone": "bæŋk",
                    "usphone": "bæŋk",
                    "trs": [
                        { "tr": [{ "l": { "i": ["n. 银行；岸；库"] } }] },
                        { "tr": [{ "l": { "i": ["v. 堆积；信赖；把…存入银行"] } }] }
                    ],
                    "wfs": [
                        { "wf": { "name": "复数", "value": "banks" } },
                        { "wf": { "name": "过去式", "value": "banked" } }
                    ]
                }]
            }
        });

        let entry = parse_youdao_dictionary("bank", &json).expect("youdao entry");
        assert_eq!(entry.phonetic.as_deref(), Some("/bæŋk/"));
        assert_eq!(entry.senses.len(), 2);
        assert_eq!(entry.exchange.as_deref(), Some("复数 banks · 过去式 banked"));
        assert_eq!(entry.tags.as_deref(), Some("CET4 · CET6 · IELTS"));

        let md = entry.format_markdown();
        assert!(md.contains("**n.** 银行；岸；库"));
        assert!(md.contains("**v.** 堆积；信赖；把…存入银行"));
        assert!(md.contains("`复数 banks · 过去式 banked`"));
        assert!(md.contains("`CET4 · CET6 · IELTS`"));
    }

    #[test]
    fn parses_free_dictionary_multi_pos_definitions() {
        let json = serde_json::json!([{
            "phonetic": "/rʌn/",
            "meanings": [
                {
                    "partOfSpeech": "verb",
                    "definitions": [
                        { "definition": "Move swiftly on foot." },
                        { "definition": "Operate or execute a program." }
                    ]
                },
                {
                    "partOfSpeech": "noun",
                    "definitions": [
                        { "definition": "An act of running." }
                    ]
                }
            ]
        }]);

        let entry = parse_free_dictionary("run", &json).expect("free dict entry");
        assert_eq!(entry.phonetic.as_deref(), Some("/rʌn/"));
        assert_eq!(entry.senses.len(), 2);
        assert!(entry.senses[0].starts_with("v. "));
        assert!(entry.senses[1].starts_with("n. "));
    }

    #[test]
    fn local_sqlite_dict_reads_ecdict_schema_and_formats_metadata() {
        let dir = std::env::temp_dir().join(format!("yanxi_dict_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db_path = dir.join("dict.db");
        let _ = std::fs::remove_file(&db_path);

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE stardict (
                    word TEXT PRIMARY KEY,
                    phonetic TEXT,
                    definition TEXT,
                    translation TEXT,
                    tag TEXT,
                    exchange TEXT
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO stardict (word, phonetic, definition, translation, tag, exchange)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    "commit",
                    "kə'mɪt",
                    "v. perform an act",
                    "vt. 犯罪；承诺；提交（代码）\\nvi. 忠于；全心投入",
                    "cet4 cet6 ielts",
                    "p:committed/d:committed/i:committing/3:commits"
                ],
            )
            .unwrap();
        }

        let svc = DictionaryService::from_local_path(db_path.clone());
        let rt = tokio::runtime::Runtime::new().unwrap();

        let (entry, _ms) = rt
            .block_on(svc.lookup_english_word("  Commit  ", true))
            .expect("should hit local sqlite dict");
        assert_eq!(entry.source, "local_dict");
        assert_eq!(entry.phonetic.as_deref(), Some("/kə'mɪt/"));
        assert_eq!(entry.senses.len(), 2);
        assert_eq!(entry.tags.as_deref(), Some("CET4 · CET6 · IELTS"));
        assert_eq!(
            entry.exchange.as_deref(),
            Some("过去式 committed · 过去分词 committed · 现在分词 committing · 三单 commits")
        );

        // Phrases are ignored by the single-word dictionary.
        assert!(
            rt.block_on(svc.lookup_english_word("commit message", true))
                .is_none()
        );

        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_dir(&dir);
    }
}
