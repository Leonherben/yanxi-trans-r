use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::models::{PromptPreset, TranslationRequest, TranslationResult};

const CACHE_SCHEMA_VERSION: i64 = 3;
const L1_CAPACITY: usize = 256;

fn utc_now_sqlite_timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

#[derive(Clone, Debug)]
struct PendingTouch {
    count: i64,
    last_accessed_at: String,
}

#[derive(Clone)]
struct L1Entry {
    result: TranslationResult,
    is_favorite: bool,
    last_tick: u64,
}

#[derive(Default)]
struct L1Cache {
    entries: HashMap<String, L1Entry>,
    /// Deferred access-count increments and actual access timestamps flushed to SQLite.
    pending_touches: HashMap<String, PendingTouch>,
    tick: u64,
}

impl L1Cache {
    fn get(&mut self, hash_key: &str, expected_preset: PromptPreset) -> Option<(TranslationResult, bool)> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(hash_key)?;
        if entry.result.preset != expected_preset {
            return None;
        }
        entry.last_tick = tick;
        let now_ts = utc_now_sqlite_timestamp();
        let touch = self
            .pending_touches
            .entry(hash_key.to_string())
            .or_insert_with(|| PendingTouch {
                count: 0,
                last_accessed_at: now_ts.clone(),
            });
        touch.count += 1;
        touch.last_accessed_at = now_ts;
        let mut res = entry.result.clone();
        res.from_cache = true;
        res.latency_ms = 0.0;
        Some((res, entry.is_favorite))
    }

    fn insert(
        &mut self,
        hash_key: String,
        mut result: TranslationResult,
        is_favorite: bool,
    ) -> Option<(String, PendingTouch)> {
        self.tick = self.tick.wrapping_add(1);
        result.from_cache = true;
        result.latency_ms = 0.0;
        let mut evicted_touch = None;
        if !self.entries.contains_key(&hash_key) && self.entries.len() >= L1_CAPACITY {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_tick)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
                if let Some(touch) = self.pending_touches.remove(&oldest_key) {
                    evicted_touch = Some((oldest_key, touch));
                }
            }
        }
        self.entries.insert(
            hash_key,
            L1Entry {
                result,
                is_favorite,
                last_tick: self.tick,
            },
        );
        evicted_touch
    }

    fn update_phonetic(&mut self, hash_key: &str, phonetic: &str) {
        if let Some(entry) = self.entries.get_mut(hash_key) {
            entry.result.phonetic = Some(phonetic.to_string());
        }
    }

    fn set_favorite(&mut self, hash_key: &str, is_favorite: bool) {
        if let Some(entry) = self.entries.get_mut(hash_key) {
            entry.is_favorite = is_favorite;
        }
    }

    fn remove(&mut self, hash_key: &str) {
        self.entries.remove(hash_key);
        self.pending_touches.remove(hash_key);
    }

    fn clear_non_favorites(&mut self) {
        let mut removed = Vec::new();
        self.entries.retain(|k, v| {
            if v.is_favorite {
                true
            } else {
                removed.push(k.clone());
                false
            }
        });
        for k in removed {
            self.pending_touches.remove(&k);
        }
    }

    fn clear_all(&mut self) {
        self.entries.clear();
        self.pending_touches.clear();
    }

    fn drain_pending_touches(&mut self) -> Vec<(String, PendingTouch)> {
        self.pending_touches.drain().collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    pub hash_key: String,
    pub original_text: String,
    pub translated_text: String,
    pub source_lang: String,
    pub target_lang: String,
    pub provider: String,
    pub preset: PromptPreset,
    pub phonetic: Option<String>,
    pub detected_lang: Option<String>,
    pub latency_ms: f64,
    pub is_favorite: bool,
    pub last_accessed_at: String,
    pub access_count: i64,
}

#[derive(Clone)]
pub struct SQLiteCache {
    conn: Arc<Mutex<Connection>>,
    l1: Arc<Mutex<L1Cache>>,
}

impl Drop for SQLiteCache {
    fn drop(&mut self) {
        if let Ok(conn) = self.conn.lock() {
            self.flush_pending_touches_locked(&conn);
        }
    }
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
            l1: Arc::new(Mutex::new(L1Cache::default())),
        })
    }

    fn has_column(conn: &Connection, col_name: &str) -> Result<bool, rusqlite::Error> {
        let mut stmt = conn.prepare("PRAGMA table_info(translation_cache)")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            if name == col_name {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn migrate_schema(conn: &mut Connection) -> Result<(), rusqlite::Error> {
        let user_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if user_version >= CACHE_SCHEMA_VERSION {
            return Ok(());
        }

        let has_is_favorite = Self::has_column(conn, "is_favorite")?;
        let has_preset = Self::has_column(conn, "preset")?;
        let has_phonetic = Self::has_column(conn, "phonetic")?;
        let has_detected_lang = Self::has_column(conn, "detected_lang")?;

        let tx = conn.transaction()?;
        if user_version < 1 && !has_is_favorite {
            tx.execute(
                "ALTER TABLE translation_cache ADD COLUMN is_favorite INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !has_preset {
            tx.execute(
                "ALTER TABLE translation_cache ADD COLUMN preset TEXT NOT NULL DEFAULT 'translate'",
                [],
            )?;
        }
        if !has_phonetic {
            tx.execute(
                "ALTER TABLE translation_cache ADD COLUMN phonetic TEXT",
                [],
            )?;
        }
        if !has_detected_lang {
            tx.execute(
                "ALTER TABLE translation_cache ADD COLUMN detected_lang TEXT",
                [],
            )?;
        }
        tx.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_history_recent ON translation_cache(last_accessed_at DESC);
            CREATE INDEX IF NOT EXISTS idx_history_fav ON translation_cache(is_favorite, last_accessed_at DESC);
            CREATE INDEX IF NOT EXISTS idx_lookup_preset ON translation_cache(original_text, target_lang, provider, preset);
            ",
        )?;

        if user_version < 3 {
            let mut rows_to_rehash = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT rowid, hash_key, original_text, source_lang, target_lang, provider, preset
                     FROM translation_cache
                     WHERE preset != 'translate'",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let rowid: i64 = row.get(0)?;
                    let old_hash: String = row.get(1)?;
                    let orig: String = row.get(2)?;
                    let src: String = row.get(3)?;
                    let tgt: String = row.get(4)?;
                    let prov: String = row.get(5)?;
                    let preset_raw: String = row.get(6)?;
                    let new_hash = Self::compute_hash_with_preset(
                        &orig,
                        &src,
                        &tgt,
                        &prov,
                        PromptPreset::from_key(&preset_raw),
                    );
                    if new_hash != old_hash {
                        rows_to_rehash.push((rowid, new_hash));
                    }
                }
            }
            for (rowid, new_hash) in rows_to_rehash {
                let exists: bool = tx
                    .query_row(
                        "SELECT 1 FROM translation_cache WHERE hash_key = ?1 AND rowid != ?2",
                        params![new_hash, rowid],
                        |_| Ok(true),
                    )
                    .unwrap_or(false);
                if exists {
                    tx.execute("DELETE FROM translation_cache WHERE rowid = ?1", params![rowid])?;
                } else {
                    tx.execute(
                        "UPDATE translation_cache SET hash_key = ?1 WHERE rowid = ?2",
                        params![new_hash, rowid],
                    )?;
                }
            }
        }

        tx.execute_batch("PRAGMA user_version = 3;")?;
        tx.commit()?;
        Ok(())
    }

    /// 与言蹊 Python 规范 100% 保持一致的 SHA256 指纹算法（对应 PromptPreset::Translate）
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

    pub fn compute_hash_with_preset(
        text: &str,
        source_lang: &str,
        target_lang: &str,
        provider: &str,
        preset: PromptPreset,
    ) -> String {
        if preset == PromptPreset::Translate {
            return Self::compute_hash(text, source_lang, target_lang, provider);
        }
        let normalized = text.trim();
        // Leading NUL byte guarantees non-Translate keys can never collide with any
        // `PromptPreset::Translate` key (which always begins with `{source_lang}|...`).
        let raw = format!(
            "\0preset\0{}\0{source_lang}\0{target_lang}\0{provider}\0{normalized}",
            preset.as_key()
        );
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
        let hash_key = Self::compute_hash_with_preset(
            &clean,
            &req.source_lang,
            &req.target_lang,
            provider,
            req.preset,
        );
        let preset_key = req.preset.as_key();

        // 0. L1 内存 LRU 快速命中（微秒级，不触发 SQLite 锁与磁盘写）
        if let Ok(mut l1) = self.l1.lock() {
            if let Some((res, is_fav)) = l1.get(&hash_key, req.preset) {
                return Some((res, hash_key, is_fav));
            }
        }

        let conn = self.conn.lock().ok()?;

        // 1. 精确哈希键匹配
        let mut stmt = conn
            .prepare(
                "SELECT original_text, translated_text, source_lang, target_lang, provider, is_favorite, phonetic, detected_lang, preset
                 FROM translation_cache WHERE hash_key = ?1 AND preset = ?2",
            )
            .ok()?;

        let mut rows = stmt
            .query_map(params![hash_key, preset_key], |row| {
                let is_favorite: i64 = row.get(5)?;
                let preset_raw: String = row.get(8)?;
                Ok((
                    TranslationResult {
                        original_text: row.get(0)?,
                        translated_text: row.get(1)?,
                        source_lang: row.get(2)?,
                        target_lang: row.get(3)?,
                        provider: row.get(4)?,
                        latency_ms: 0.0,
                        from_cache: true,
                        phonetic: row.get(6)?,
                        detected_lang: row.get(7)?,
                        preset: PromptPreset::from_key(&preset_raw),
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
            let evicted = self
                .l1
                .lock()
                .ok()
                .and_then(|mut l1| l1.insert(hash_key.clone(), res.clone(), is_fav));
            if let Some((evicted_hk, touch)) = evicted {
                Self::apply_pending_touch(&conn, &evicted_hk, &touch);
            }
            return Some((res, hash_key, is_fav));
        }

        // 2. 智能模糊匹配：若查询源语言为 auto，自动命中同预设、同目标语种条目
        if req.source_lang == "auto" {
            let mut stmt2 = conn
                .prepare(
                    "SELECT hash_key, original_text, translated_text, source_lang, target_lang, provider, is_favorite, phonetic, detected_lang, preset
                     FROM translation_cache
                     WHERE original_text = ?1 AND target_lang = ?2 AND provider = ?3 AND preset = ?4
                     ORDER BY last_accessed_at DESC LIMIT 1",
                )
                .ok()?;

            let mut rows2 = stmt2
                .query_map(params![clean, req.target_lang, provider, preset_key], |row| {
                    let hk: String = row.get(0)?;
                    let is_favorite: i64 = row.get(6)?;
                    let preset_raw: String = row.get(9)?;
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
                            phonetic: row.get(7)?,
                            detected_lang: row.get(8)?,
                            preset: PromptPreset::from_key(&preset_raw),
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
                let evicted = self
                    .l1
                    .lock()
                    .ok()
                    .and_then(|mut l1| l1.insert(hk.clone(), res.clone(), is_fav));
                if let Some((evicted_hk, touch)) = evicted {
                    Self::apply_pending_touch(&conn, &evicted_hk, &touch);
                }
                return Some((res, hk, is_fav));
            }
        }

        None
    }

    pub fn put(&self, res: &TranslationResult) -> Option<String> {
        if !res.is_success() {
            return None;
        }

        let hash_key = Self::compute_hash_with_preset(
            &res.original_text,
            &res.source_lang,
            &res.target_lang,
            &res.provider,
            res.preset,
        );

        let Ok(conn) = self.conn.lock() else {
            return None;
        };

        if let Err(e) = conn.execute(
            "INSERT INTO translation_cache (
                hash_key, original_text, translated_text, source_lang, target_lang, provider, preset, phonetic, detected_lang, latency_ms, last_accessed_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, CURRENT_TIMESTAMP)
             ON CONFLICT(hash_key) DO UPDATE SET
                translated_text = excluded.translated_text,
                phonetic = COALESCE(excluded.phonetic, translation_cache.phonetic),
                detected_lang = COALESCE(excluded.detected_lang, translation_cache.detected_lang),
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
                res.preset.as_key(),
                res.phonetic,
                res.detected_lang,
                res.latency_ms
            ],
        ) {
            eprintln!("[Yanxi Cache] 写入缓存失败: {e}");
            return None;
        }

        // Preserve existing favorite/phonetic/detected_lang when seeding L1 after UPSERT.
        let merged = conn
            .query_row(
                "SELECT is_favorite, phonetic, detected_lang FROM translation_cache WHERE hash_key = ?1",
                params![hash_key],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)? != 0,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .ok();
        let evicted = if let Ok(mut l1) = self.l1.lock() {
            let mut cached = res.clone();
            let is_fav = if let Some((fav, ph, det)) = merged {
                if cached.phonetic.is_none() {
                    cached.phonetic = ph;
                }
                if cached.detected_lang.is_none() {
                    cached.detected_lang = det;
                }
                fav
            } else {
                false
            };
            l1.insert(hash_key.clone(), cached, is_fav)
        } else {
            None
        };
        if let Some((evicted_hk, touch)) = evicted {
            Self::apply_pending_touch(&conn, &evicted_hk, &touch);
        }

        Some(hash_key)
    }

    fn apply_pending_touch(conn: &Connection, hash_key: &str, touch: &PendingTouch) {
        let _ = conn.execute(
            "UPDATE translation_cache
             SET access_count = access_count + ?2,
                 last_accessed_at = CASE
                     WHEN last_accessed_at IS NULL OR last_accessed_at < ?3 THEN ?3
                     ELSE last_accessed_at
                 END
             WHERE hash_key = ?1",
            params![hash_key, touch.count, touch.last_accessed_at],
        );
    }

    fn flush_pending_touches_locked(&self, conn: &Connection) {
        let pending = match self.l1.lock() {
            Ok(mut l1) => l1.drain_pending_touches(),
            Err(_) => return,
        };
        for (hash_key, touch) in pending {
            Self::apply_pending_touch(conn, &hash_key, &touch);
        }
    }

    pub fn update_phonetic(&self, hash_key: &str, phonetic: &str) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE translation_cache SET phonetic = ?2 WHERE hash_key = ?1",
            params![hash_key, phonetic],
        )?;
        if let Ok(mut l1) = self.l1.lock() {
            l1.update_phonetic(hash_key, phonetic);
        }
        Ok(())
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
        self.flush_pending_touches_locked(&conn);
        let trimmed = keyword.trim();
        let limit_i64 = limit as i64;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<HistoryEntry> {
            let fav: i64 = row.get(7)?;
            let preset_raw: String = row.get(10)?;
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
                preset: PromptPreset::from_key(&preset_raw),
                phonetic: row.get(11)?,
                detected_lang: row.get(12)?,
            })
        };

        if trimmed.is_empty() {
            let sql = if only_favorites {
                "SELECT hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, is_favorite, COALESCE(last_accessed_at, ''), COALESCE(access_count, 1), COALESCE(preset, 'translate'), phonetic, detected_lang
                 FROM translation_cache
                 WHERE is_favorite = 1
                 ORDER BY last_accessed_at DESC, rowid DESC
                 LIMIT ?1"
            } else {
                "SELECT hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, is_favorite, COALESCE(last_accessed_at, ''), COALESCE(access_count, 1), COALESCE(preset, 'translate'), phonetic, detected_lang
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
                "SELECT hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, is_favorite, COALESCE(last_accessed_at, ''), COALESCE(access_count, 1), COALESCE(preset, 'translate'), phonetic, detected_lang
                 FROM translation_cache
                 WHERE is_favorite = 1 AND (original_text LIKE ?1 ESCAPE '\\' OR translated_text LIKE ?1 ESCAPE '\\')
                 ORDER BY last_accessed_at DESC, rowid DESC
                 LIMIT ?2"
            } else {
                "SELECT hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, is_favorite, COALESCE(last_accessed_at, ''), COALESCE(access_count, 1), COALESCE(preset, 'translate'), phonetic, detected_lang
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

    pub fn list_all_favorites(&self) -> Vec<HistoryEntry> {
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };
        self.flush_pending_touches_locked(&conn);
        let sql = "SELECT hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, is_favorite, COALESCE(last_accessed_at, ''), COALESCE(access_count, 1), COALESCE(preset, 'translate'), phonetic, detected_lang
             FROM translation_cache
             WHERE is_favorite = 1
             ORDER BY last_accessed_at DESC, rowid DESC";
        let Ok(mut stmt) = conn.prepare(sql) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map([], |row| {
            let fav: i64 = row.get(7)?;
            let preset_raw: String = row.get(10)?;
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
                preset: PromptPreset::from_key(&preset_raw),
                phonetic: row.get(11)?,
                detected_lang: row.get(12)?,
            })
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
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
        let is_fav = fav != 0;
        if let Ok(mut l1) = self.l1.lock() {
            l1.set_favorite(hash_key, is_fav);
        }
        Ok(is_fav)
    }

    pub fn delete_entry(&self, hash_key: &str) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM translation_cache WHERE hash_key = ?1",
            params![hash_key],
        )?;
        if let Ok(mut l1) = self.l1.lock() {
            l1.remove(hash_key);
        }
        Ok(())
    }

    pub fn clear_history(&self, keep_favorites: bool) -> Result<usize, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let affected = if keep_favorites {
            conn.execute("DELETE FROM translation_cache WHERE is_favorite = 0", [])?
        } else {
            conn.execute("DELETE FROM translation_cache", [])?
        };
        if let Ok(mut l1) = self.l1.lock() {
            if keep_favorites {
                l1.clear_non_favorites();
            } else {
                l1.clear_all();
            }
        }
        Ok(affected)
    }

    pub fn clear(&self) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM translation_cache", [])?;
        if let Ok(mut l1) = self.l1.lock() {
            l1.clear_all();
        }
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
            preset: PromptPreset::Translate,
        }
    }

    #[test]
    fn migrates_v0_and_v1_tables_to_v2_preserving_existing_rows() {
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
            assert_eq!(ver, CACHE_SCHEMA_VERSION);
        }

        let entries = cache.list_history(false, "", 10);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].hash_key, "legacy_hk");
        assert_eq!(entries[0].original_text, "hello");
        assert_eq!(entries[0].preset, PromptPreset::Translate);
        assert!(!entries[0].is_favorite);

        // Also verify direct v1 -> v2 migration preserves favorites.
        let conn_v1 = Connection::open_in_memory().unwrap();
        conn_v1
            .execute_batch(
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
                access_count INTEGER DEFAULT 1,
                is_favorite INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO translation_cache (
                hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, is_favorite
            ) VALUES ('v1_fav', 'cache', '缓存', 'en', 'zh-CN', 'microsoft', 5.0, 1);
            PRAGMA user_version = 1;
            ",
            )
            .unwrap();
        let cache_v1 = SQLiteCache::from_connection(conn_v1).unwrap();
        let favs = cache_v1.list_history(true, "", 10);
        assert_eq!(favs.len(), 1);
        assert_eq!(favs[0].hash_key, "v1_fav");
        assert_eq!(favs[0].preset, PromptPreset::Translate);
        assert!(favs[0].is_favorite);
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
            preset: PromptPreset::Translate,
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

    #[test]
    fn presets_isolate_cache_keys_fuzzy_lookup_and_preserve_phonetic_on_conflict() {
        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        assert_eq!(
            SQLiteCache::compute_hash_with_preset(
                "term",
                "en",
                "zh-CN",
                "deepseek",
                PromptPreset::Translate
            ),
            SQLiteCache::compute_hash("term", "en", "zh-CN", "deepseek")
        );

        let tr_res = TranslationResult {
            original_text: "term".into(),
            translated_text: "术语".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            provider: "deepseek".into(),
            latency_ms: 10.0,
            from_cache: false,
            phonetic: Some("/tɜːrm/".into()),
            detected_lang: Some("en".into()),
            preset: PromptPreset::Translate,
        };
        let hk_tr = cache.put(&tr_res).unwrap();

        let ac_res = TranslationResult {
            translated_text: "学术术语".into(),
            phonetic: None,
            preset: PromptPreset::Academic,
            ..tr_res.clone()
        };
        let hk_ac = cache.put(&ac_res).unwrap();
        assert_ne!(hk_tr, hk_ac);

        // Auto fuzzy lookup must not mix Translate and Explain/Academic.
        let req_tr = TranslationRequest::with_langs("term", "auto", "zh-CN");
        let (hit_tr, _, _) = cache.get_entry(&req_tr, "deepseek").unwrap();
        assert_eq!(hit_tr.translated_text, "术语");
        assert_eq!(hit_tr.phonetic.as_deref(), Some("/tɜːrm/"));
        assert_eq!(hit_tr.detected_lang.as_deref(), Some("en"));

        let req_explain =
            TranslationRequest::with_langs("term", "auto", "zh-CN").with_preset(PromptPreset::Explain);
        assert!(cache.get_entry(&req_explain, "deepseek").is_none());

        // Conflicting put without phonetic must preserve existing phonetic & favorite.
        assert!(cache.toggle_favorite(&hk_tr).unwrap());
        let overwrite = TranslationResult {
            translated_text: "新术语".into(),
            phonetic: None,
            ..tr_res
        };
        cache.put(&overwrite);
        let (after, _, fav) = cache.get_entry(&req_tr, "deepseek").unwrap();
        assert!(fav);
        assert_eq!(after.translated_text, "新术语");
        assert_eq!(after.phonetic.as_deref(), Some("/tɜːrm/"));

        cache.update_phonetic(&hk_ac, "/ˈæk.ə.dem.ɪk/").unwrap();
        let req_ac =
            TranslationRequest::with_langs("term", "en", "zh-CN").with_preset(PromptPreset::Academic);
        let (hit_ac, _, _) = cache.get_entry(&req_ac, "deepseek").unwrap();
        assert_eq!(hit_ac.phonetic.as_deref(), Some("/ˈæk.ə.dem.ɪk/"));
    }

    #[test]
    fn l1_cache_serves_hits_flushes_touches_and_stays_coherent_on_mutations() {
        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let req = TranslationRequest::with_langs("latency", "en", "zh-CN");
        let hk = cache.put(&sample_result("latency", "延迟")).unwrap();

        // Repeated reads hit L1 and accumulate pending touches flushed on list_history().
        let (first, hk1, fav1) = cache.get_entry(&req, "microsoft").unwrap();
        assert_eq!(hk1, hk);
        assert!(!fav1);
        assert!(first.from_cache);
        let (_, _, _) = cache.get_entry(&req, "microsoft").unwrap();

        let history = cache.list_history(false, "", 10);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].access_count, 3);

        // Favorite & phonetic mutations update L1 coherently.
        assert!(cache.toggle_favorite(&hk).unwrap());
        cache.update_phonetic(&hk, "/ˈleɪtənsi/").unwrap();
        let (updated, _, fav2) = cache.get_entry(&req, "microsoft").unwrap();
        assert!(fav2);
        assert_eq!(updated.phonetic.as_deref(), Some("/ˈleɪtənsi/"));

        // Delete removes from both L1 and L2.
        cache.delete_entry(&hk).unwrap();
        assert!(cache.get_entry(&req, "microsoft").is_none());
    }

    #[test]
    fn explain_pipe_text_does_not_collide_with_explain_preset_and_migrates_v2_to_v3() {
        let translate_hk = SQLiteCache::compute_hash_with_preset(
            "explain|Hello world",
            "en",
            "zh-CN",
            "deepseek",
            PromptPreset::Translate,
        );
        let explain_hk = SQLiteCache::compute_hash_with_preset(
            "Hello world",
            "en",
            "zh-CN",
            "deepseek",
            PromptPreset::Explain,
        );
        assert_ne!(translate_hk, explain_hk);
        // Translate key stays backward-compatible with compute_hash
        assert_eq!(
            translate_hk,
            SQLiteCache::compute_hash("explain|Hello world", "en", "zh-CN", "deepseek")
        );

        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let tr_res = TranslationResult {
            original_text: "explain|Hello world".into(),
            translated_text: "翻译结果".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            provider: "deepseek".into(),
            latency_ms: 5.0,
            from_cache: false,
            phonetic: None,
            detected_lang: Some("en".into()),
            preset: PromptPreset::Translate,
        };
        let ex_res = TranslationResult {
            original_text: "Hello world".into(),
            translated_text: "解释结果".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            provider: "deepseek".into(),
            latency_ms: 6.0,
            from_cache: false,
            phonetic: None,
            detected_lang: Some("en".into()),
            preset: PromptPreset::Explain,
        };
        cache.put(&tr_res).unwrap();
        cache.put(&ex_res).unwrap();

        let (hit_tr, _, _) = cache
            .get_entry(
                &TranslationRequest::with_langs("explain|Hello world", "en", "zh-CN"),
                "deepseek",
            )
            .unwrap();
        let (hit_ex, _, _) = cache
            .get_entry(
                &TranslationRequest::with_langs("Hello world", "en", "zh-CN")
                    .with_preset(PromptPreset::Explain),
                "deepseek",
            )
            .unwrap();
        assert_eq!(hit_tr.translated_text, "翻译结果");
        assert_eq!(hit_ex.translated_text, "解释结果");

        // Test v2 -> v3 migration re-hashes non-Translate rows idempotently.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE translation_cache (
                hash_key TEXT PRIMARY KEY,
                original_text TEXT NOT NULL,
                translated_text TEXT NOT NULL,
                source_lang TEXT NOT NULL,
                target_lang TEXT NOT NULL,
                provider TEXT NOT NULL,
                latency_ms REAL NOT NULL,
                created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                last_accessed_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                access_count INTEGER DEFAULT 1,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                preset TEXT NOT NULL DEFAULT 'translate',
                phonetic TEXT,
                detected_lang TEXT
            );
            PRAGMA user_version = 2;",
        )
        .unwrap();
        let legacy_explain_hash =
            "legacy_explain_hash_v2";
        conn.execute(
            "INSERT INTO translation_cache (hash_key, original_text, translated_text, source_lang, target_lang, provider, latency_ms, preset, detected_lang)
             VALUES (?1, 'Hello world', '解释', 'en', 'zh-CN', 'deepseek', 1.0, 'explain', 'en')",
            params![legacy_explain_hash],
        )
        .unwrap();

        let migrated = SQLiteCache::from_connection(conn).unwrap();
        let (migrated_hit, migrated_hk, _) = migrated
            .get_entry(
                &TranslationRequest::with_langs("Hello world", "en", "zh-CN")
                    .with_preset(PromptPreset::Explain),
                "deepseek",
            )
            .unwrap();
        assert_eq!(migrated_hk, explain_hk);
        assert_eq!(migrated_hit.translated_text, "解释");

        let history = migrated.list_history(false, "", 10);
        assert_eq!(history[0].detected_lang.as_deref(), Some("en"));
    }

    #[test]
    fn l1_cache_flushes_pending_touches_on_drop_without_losing_counts() {
        let dir = std::env::temp_dir().join(format!("yanxi_cache_drop_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db_path = dir.join("cache.db");
        let _ = std::fs::remove_file(&db_path);

        {
            let cache = SQLiteCache::from_connection(Connection::open(&db_path).unwrap()).unwrap();
            let req = TranslationRequest::with_langs("drop-test", "en", "zh-CN");
            cache.put(&sample_result("drop-test", "丢弃测试")).unwrap();
            let _ = cache.get_entry(&req, "microsoft").unwrap();
            let _ = cache.get_entry(&req, "microsoft").unwrap();
            // Drop without calling list_history()
        }

        let reopened = SQLiteCache::from_connection(Connection::open(&db_path).unwrap()).unwrap();
        let history = reopened.list_history(false, "", 10);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].access_count, 3);

        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn list_all_favorites_returns_more_than_1000_entries() {
        let cache = SQLiteCache::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        for i in 0..1005 {
            let text = format!("fav-word-{i}");
            let res = sample_result(&text, &format!("收藏-{i}"));
            let hash = cache.put(&res).unwrap();
            assert!(cache.toggle_favorite(&hash).unwrap());
        }
        let all_favs = cache.list_all_favorites();
        assert_eq!(all_favs.len(), 1005);
    }
}
