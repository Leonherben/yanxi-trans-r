use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::models::{TranslationRequest, TranslationResult};

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    pub hash_key: String,
    pub original_text: String,
    pub translated_text: String,
    pub source_lang: String,
    pub target_lang: String,
    pub provider: String,
    pub latency_ms: f64,
    pub is_favorite: bool,
    pub last_accessed_at: String,
    pub access_count: i64,
}

#[derive(Clone)]
pub struct SQLiteCache {
    conn: Arc<Mutex<Connection>>,
}

impl SQLiteCache {
    pub fn new() -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let dir = dirs::data_dir()
            .or_else(dirs::config_dir)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("yanxi");
        let _ = fs::create_dir_all(&dir);
        let db_path = dir.join("cache.db");

        let conn = Connection::open(&db_path)?;
        Self::open_connection(conn)
    }

    #[cfg(test)]
    pub(crate) fn from_connection(
        conn: Connection,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Self::open_connection(conn)
    }

    fn open_connection(
        mut conn: Connection,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS translation_cache (
                hash_key TEXT PRIMARY KEY,
                original_text TEXT NOT NULL,
                translated_text TEXT NOT NULL,
                source_lang TEXT NOT NULL,
                target_lang TEXT NOT NULL,
                provider TEXT NOT NULL,
                latency_ms REAL NOT NULL,
                created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                last_accessed_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                access_count INTEGER DEFAULT 1
            );
            CREATE INDEX IF NOT EXISTS idx_hash_key ON translation_cache(hash_key);
            CREATE INDEX IF NOT EXISTS idx_lookup ON translation_cache(original_text, target_lang, provider);
            ",
        )?;

        Self::migrate_schema(&mut conn)?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn migrate_schema(conn: &mut Connection) -> Result<(), rusqlite::Error> {
        let user_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if user_version < 1 {
            let has_is_favorite = {
                let mut stmt = conn.prepare("PRAGMA table_info(translation_cache)")?;
                let mut rows = stmt.query([])?;
                let mut found = false;
                while let Some(row) = rows.next()? {
                    let col_name: String = row.get(1)?;
                    if col_name == "is_favorite" {
                        found = true;
                        break;
                    }
                }
                found
            };

            let tx = conn.transaction()?;
            if !has_is_favorite {
                tx.execute(
                    "ALTER TABLE translation_cache ADD COLUMN is_favorite INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
            }
            tx.execute_batch(
                "
                CREATE INDEX IF NOT EXISTS idx_history_recent ON translation_cache(last_accessed_at DESC);
                CREATE INDEX IF NOT EXISTS idx_history_fav ON translation_cache(is_favorite, last_accessed_at DESC);
                PRAGMA user_version = 1;
                ",
            )?;
            tx.commit()?;
        }
        Ok(())
    }

    /// 与言蹊 Python 规范 100% 保持一致的 SHA256 指纹算法
    /// raw = f"{source_lang}|{target_lang}|{provider}|{normalized}"
    pub fn compute_hash(
        text: &str,
        source_lang: &str,
        target_lang: &str,
        provider: &str,
    ) -> String {
        let normalized = text.trim();
        let raw = format!("{source_lang}|{target_lang}|{provider}|{normalized}");
        let mut hasher = Sha256::new();
        hasher.update(raw.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    pub fn get(&self, req: &TranslationRequest, provider: &str) -> Option<TranslationResult> {
        self.get_entry(req, provider).map(|(res, _, _)| res)
    }

    pub fn get_entry(
        &self,
        req: &TranslationRequest,
        provider: &str,
    ) -> Option<(TranslationResult, String, bool)> {
        let clean = req.clean_text();
        let hash_key = Self::compute_hash(&clean, &req.source_lang, &req.target_lang, provider);

        let conn = self.conn.lock().ok()?;

        // 1. 精确哈希键匹配
        let mut stmt = conn
            .prepare(
                "SELECT original_text, translated_text, source_lang, target_lang, provider, is_favorite
                 FROM translation_cache WHERE hash_key = ?1",
            )
            .ok()?;

        let mut rows = stmt
            .query_map(params![hash_key], |row| {
                let is_favorite: i64 = row.get(5)?;
                Ok((
                    TranslationResult {
                        original_text: row.get(0)?,
                        translated_text: row.get(1)?,
                        source_lang: row.get(2)?,
                        target_lang: row.get(3)?,
                        provider: row.get(4)?,
                        latency_ms: 0.0,
                        from_cache: true,
                        phonetic: None,
                        detected_lang: None,
                    },
                    is_favorite != 0,
                ))
            })
            .ok()?;

        if let Some(Ok((res, is_fav))) = rows.next() {
            drop(rows);
            drop(stmt);
            let _ = conn.execute(
                "UPDATE translation_cache SET access_count = access_count + 1, last_accessed_at = CURRENT_TIMESTAMP WHERE hash_key = ?1",
                params![hash_key],
            );
            return Some((res, hash_key, is_fav));
        }

        // 2. 智能模糊匹配：若查询源语言为 auto，自动命中已缓存的目标语言相同条目
        if req.source_lang == "auto" {
            let mut stmt2 = conn
                .prepare(
                    "SELECT hash_key, original_text, translated_text, source_lang, target_lang, provider, is_favorite
                     FROM translation_cache
                     WHERE original_text = ?1 AND target_lang = ?2 AND provider = ?3
                     ORDER BY last_accessed_at DESC LIMIT 1",
                )
                .ok()?;

            let mut rows2 = stmt2
                .query_map(params![clean, req.target_lang, provider], |row| {
                    let hk: String = row.get(0)?;
                    let is_favorite: i64 = row.get(6)?;
                    Ok((
                        hk,
                        TranslationResult {
                            original_text: row.get(1)?,
                            translated_text: row.get(2)?,
                            source_lang: row.get(3)?,
                            target_lang: row.get(4)?,
                            provider: row.get(5)?,
                            latency_ms: 0.0,
                            from_cache: true,
                            phonetic: None,
                            detected_lang: None,
                        },
                        is_favorite != 0,
                    ))
                })
                .ok()?;

            if let Some(Ok((hk, res, is_fav))) = rows2.next() {
                drop(rows2);
                drop(stmt2);
                let _ = conn.execute(
                    "UPDATE translation_cache SET access_count = access_count + 1, last_accessed_at = CURRENT_TIMESTAMP WHERE hash_key = ?1",
                    params![hk],
                );
                return Some((res, hk, is_fav));
            }
        }

        None
    }

    pub fn put(&self, res: &TranslationResult) -> Option<String> {
        if !res.is_success() {
            return None;
        }

        let hash_key = Self::compute_hash(
            &res.original_text,
            &res.source_lang,
            &res.target_lang,
            &res.provider,
        );

        let Ok(conn) = self.conn.lock() else {
            return None;
        };

        if let Err(e) = conn.execute(
            "INSERT INTO translation_cache (
                hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, last_accessed_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, CURRENT_TIMESTAMP)
             ON CONFLICT(hash_key) DO UPDATE SET
                translated_text = excluded.translated_text,
                latency_ms = excluded.latency_ms,
                last_accessed_at = CURRENT_TIMESTAMP,
                access_count = translation_cache.access_count + 1",
            params![
                hash_key,
                res.original_text,
                res.translated_text,
                res.source_lang,
                res.target_lang,
                res.provider,
                res.latency_ms
            ],
        ) {
            eprintln!("[Yanxi Cache] 写入缓存失败: {e}");
            return None;
        }

        Some(hash_key)
    }

    pub fn list_history(
        &self,
        only_favorites: bool,
        keyword: &str,
        limit: usize,
    ) -> Vec<HistoryEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };
        let trimmed = keyword.trim();
        let limit_i64 = limit as i64;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<HistoryEntry> {
            let fav: i64 = row.get(7)?;
            Ok(HistoryEntry {
                hash_key: row.get(0)?,
                original_text: row.get(1)?,
                translated_text: row.get(2)?,
                source_lang: row.get(3)?,
                target_lang: row.get(4)?,
                provider: row.get(5)?,
                latency_ms: row.get(6)?,
                is_favorite: fav != 0,
                last_accessed_at: row.get(8)?,
                access_count: row.get(9)?,
            })
        };

        if trimmed.is_empty() {
            let sql = if only_favorites {
                "SELECT hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, is_favorite, COALESCE(last_accessed_at, ''), COALESCE(access_count, 1)
                 FROM translation_cache
                 WHERE is_favorite = 1
                 ORDER BY last_accessed_at DESC, rowid DESC
                 LIMIT ?1"
            } else {
                "SELECT hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, is_favorite, COALESCE(last_accessed_at, ''), COALESCE(access_count, 1)
                 FROM translation_cache
                 ORDER BY last_accessed_at DESC, rowid DESC
                 LIMIT ?1"
            };
            let Ok(mut stmt) = conn.prepare(sql) else {
                return Vec::new();
            };
            let Ok(rows) = stmt.query_map(params![limit_i64], map_row) else {
                return Vec::new();
            };
            rows.flatten().collect()
        } else {
            let pattern = format!("%{}%", escape_like(trimmed));
            let sql = if only_favorites {
                "SELECT hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, is_favorite, COALESCE(last_accessed_at, ''), COALESCE(access_count, 1)
                 FROM translation_cache
                 WHERE is_favorite = 1 AND (original_text LIKE ?1 ESCAPE '\\' OR translated_text LIKE ?1 ESCAPE '\\')
                 ORDER BY last_accessed_at DESC, rowid DESC
                 LIMIT ?2"
            } else {
                "SELECT hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, is_favorite, COALESCE(last_accessed_at, ''), COALESCE(access_count, 1)
                 FROM translation_cache
                 WHERE (original_text LIKE ?1 ESCAPE '\\' OR translated_text LIKE ?1 ESCAPE '\\')
                 ORDER BY last_accessed_at DESC, rowid DESC
                 LIMIT ?2"
            };
            let Ok(mut stmt) = conn.prepare(sql) else {
                return Vec::new();
            };
            let Ok(rows) = stmt.query_map(params![pattern, limit_i64], map_row) else {
                return Vec::new();
            };
            rows.flatten().collect()
        }
    }

    pub fn is_favorite(&self, hash_key: &str) -> bool {
        let Ok(conn) = self.conn.lock() else {
            return false;
        };
        conn.query_row(
            "SELECT is_favorite FROM translation_cache WHERE hash_key = ?1",
            params![hash_key],
            |row| row.get::<_, i64>(0),
        )
        .map(|v| v != 0)
        .unwrap_or(false)
    }

    pub fn toggle_favorite(&self, hash_key: &str) -> Result<bool, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE translation_cache
             SET is_favorite = CASE WHEN is_favorite = 0 THEN 1 ELSE 0 END
             WHERE hash_key = ?1",
            params![hash_key],
        )?;
        let fav: i64 = conn.query_row(
            "SELECT is_favorite FROM translation_cache WHERE hash_key = ?1",
            params![hash_key],
            |row| row.get(0),
        )?;
        Ok(fav != 0)
    }

    pub fn delete_entry(&self, hash_key: &str) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM translation_cache WHERE hash_key = ?1",
            params![hash_key],
        )?;
        Ok(())
    }

    pub fn clear_history(&self, keep_favorites: bool) -> Result<usize, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let affected = if keep_favorites {
            conn.execute("DELETE FROM translation_cache WHERE is_favorite = 0", [])?
        } else {
            conn.execute("DELETE FROM translation_cache", [])?
        };
        Ok(affected)
    }

    pub fn clear(&self) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM translation_cache", [])?;
        Ok(())
    }
}

fn escape_like(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_result(original: &str, translated: &str) -> TranslationResult {
        TranslationResult {
            original_text: original.into(),
            translated_text: translated.into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            provider: "microsoft".into(),
            latency_ms: 42.0,
            from_cache: false,
            phonetic: None,
            detected_lang: None,
        }
    }

    #[test]
    fn migrates_v0_table_to_v1_preserving_existing_rows() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE translation_cache (
                hash_key TEXT PRIMARY KEY,
                original_text TEXT NOT NULL,
                translated_text TEXT NOT NULL,
                source_lang TEXT NOT NULL,
                target_lang TEXT NOT NULL,
                provider TEXT NOT NULL,
                latency_ms REAL NOT NULL,
                created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                last_accessed_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                access_count INTEGER DEFAULT 1
            );
            INSERT INTO translation_cache (
                hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms
            ) VALUES ('legacy_hk', 'hello', '你好', 'en', 'zh-CN', 'microsoft', 12.5);
            PRAGMA user_version = 0;
            ",
        )
        .unwrap();

        let cache = SQLiteCache::from_connection(conn).unwrap();
        {
            let conn = cache.conn.lock().unwrap();
            let ver: i64 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ver, 1);
        }

        let entries = cache.list_history(false, "", 10);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].hash_key, "legacy_hk");
        assert_eq!(entries[0].original_text, "hello");
        assert!(!entries[0].is_favorite);
    }

    #[test]
    fn put_update_preserves_is_favorite_and_created_at() {
        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let res = sample_result("rust", "锈");
        cache.put(&res);
        let hk = SQLiteCache::compute_hash("rust", "en", "zh-CN", "microsoft");
        assert!(cache.toggle_favorite(&hk).unwrap());
        {
            let conn = cache.conn.lock().unwrap();
            conn.execute(
                "UPDATE translation_cache SET created_at = '2020-01-01 00:00:00' WHERE hash_key = ?1",
                params![hk],
            )
            .unwrap();
        }

        let updated = sample_result("rust", "Rust 语言");
        cache.put(&updated);

        assert!(cache.is_favorite(&hk));
        let entries = cache.list_history(true, "", 10);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].translated_text, "Rust 语言");
        assert_eq!(entries[0].access_count, 2);

        let created_at: String = cache
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT created_at FROM translation_cache WHERE hash_key = ?1",
                params![hk],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(created_at, "2020-01-01 00:00:00");
    }

    #[test]
    fn list_history_filters_by_favorites_and_escaped_keyword() {
        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        cache.put(&sample_result("100% pass", "全部通过"));
        cache.put(&sample_result("hello_world", "你好世界"));
        cache.put(&sample_result("plain", "普通"));

        let hk_percent = SQLiteCache::compute_hash("100% pass", "en", "zh-CN", "microsoft");
        assert!(cache.toggle_favorite(&hk_percent).unwrap());

        let pct = cache.list_history(false, "100%", 20);
        assert_eq!(pct.len(), 1);
        assert_eq!(pct[0].original_text, "100% pass");

        let underscore = cache.list_history(false, "_", 20);
        assert_eq!(underscore.len(), 1);
        assert_eq!(underscore[0].original_text, "hello_world");

        let favs = cache.list_history(true, "", 20);
        assert_eq!(favs.len(), 1);
        assert_eq!(favs[0].hash_key, hk_percent);
    }

    #[test]
    fn toggle_favorite_delete_and_clear_history_keep_favorites() {
        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        cache.put(&sample_result("keep", "保留"));
        cache.put(&sample_result("drop1", "删除1"));
        cache.put(&sample_result("drop2", "删除2"));

        let hk_keep = SQLiteCache::compute_hash("keep", "en", "zh-CN", "microsoft");
        let hk_drop1 = SQLiteCache::compute_hash("drop1", "en", "zh-CN", "microsoft");

        assert!(cache.toggle_favorite(&hk_keep).unwrap());
        assert_eq!(cache.clear_history(true).unwrap(), 2);

        let remaining = cache.list_history(false, "", 20);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].hash_key, hk_keep);

        cache.delete_entry(&hk_drop1).unwrap();
        assert_eq!(cache.list_history(false, "", 20).len(), 1);

        assert_eq!(cache.clear_history(false).unwrap(), 1);
        assert!(cache.list_history(false, "", 20).is_empty());
    }

    #[test]
    fn get_entry_returns_real_hash_key_and_favorite_on_auto_fuzzy_hit() {
        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let stored_res = TranslationResult {
            original_text: "hello".to_string(),
            translated_text: "你好".to_string(),
            source_lang: "en".to_string(),
            target_lang: "zh-CN".to_string(),
            provider: "microsoft".to_string(),
            latency_ms: 12.0,
            from_cache: false,
            phonetic: None,
            detected_lang: None,
        };
        let written_key = cache.put(&stored_res).expect("write should return hash_key");
        let auto_key = SQLiteCache::compute_hash("hello", "auto", "zh-CN", "microsoft");
        assert_ne!(written_key, auto_key);
        assert!(cache.toggle_favorite(&written_key).unwrap());

        let auto_req = TranslationRequest::with_langs("hello", "auto", "zh-CN");
        let (hit, hit_key, is_fav) = cache
            .get_entry(&auto_req, "microsoft")
            .expect("auto query should fuzzy-hit en entry");
        assert_eq!(hit.translated_text, "你好");
        assert_eq!(hit_key, written_key);
        assert!(is_fav);
    }
}
