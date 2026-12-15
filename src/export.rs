use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cache::HistoryEntry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Csv,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Markdown => "md",
            ExportFormat::Csv => "csv",
        }
    }
}

/// Convert UNIX epoch seconds to UTC `(year, month, day, hour, minute, second)`
/// using Howard Hinnant's `civil_from_days` algorithm without external crates.
fn utc_datetime_parts(epoch_secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (epoch_secs / 86_400) as i64;
    let rem = (epoch_secs % 86_400) as u32;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (mp + if mp < 10 { 3 } else { -9 }) as u32;
    let year = y + if month <= 2 { 1 } else { 0 };

    (year, month, day, hour, minute, second)
}

pub fn format_utc_timestamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (year, month, day, hour, minute, second) = utc_datetime_parts(secs);
    format!("{year:04}-{month:02}-{day:02}_{hour:02}{minute:02}{second:02}")
}

/// Format favorite entries into clean, readable Markdown notes.
pub fn format_favorites_markdown(entries: &[HistoryEntry]) -> String {
    let mut out = format!("# 言蹊翻译收藏本\n\n共 {} 条收藏记录。\n", entries.len());
    for (idx, entry) in entries.iter().enumerate() {
        let heading = entry
            .original_text
            .lines()
            .next()
            .unwrap_or("")
            .trim();
        let title = if heading.is_empty() {
            format!("条目 {}", idx + 1)
        } else {
            heading.to_string()
        };
        out.push_str(&format!("\n## {}. {}\n", idx + 1, title));
        out.push_str(&format!(
            "- **语言方向**: `{}` → `{}` · **引擎**: `{}` · **模式**: `{}`\n",
            entry.source_lang,
            entry.target_lang,
            entry.provider,
            entry.preset.label()
        ));
        if let Some(ref phonetic) = entry.phonetic {
            if !phonetic.trim().is_empty() {
                out.push_str(&format!("- **音标**: `{}`\n", phonetic.trim()));
            }
        }
        out.push_str(&format!("- **更新时间**: {}\n\n", entry.last_accessed_at));

        if entry.original_text.contains('\n') {
            for line in entry.original_text.lines() {
                out.push_str(&format!("> {line}\n"));
            }
            out.push('\n');
        }

        out.push_str(entry.translated_text.trim());
        out.push_str("\n\n---\n");
    }
    out
}

/// Escape one CSV field strictly following RFC 4180.
pub fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// Format favorite entries into Anki-compatible UTF-8 BOM CSV (`\u{FEFF}`).
pub fn format_favorites_csv(entries: &[HistoryEntry]) -> String {
    let mut out = String::from("\u{FEFF}original,phonetic,translated,source_lang,target_lang,preset,provider,updated_at\r\n");
    for entry in entries {
        let row = [
            csv_escape(&entry.original_text),
            csv_escape(entry.phonetic.as_deref().unwrap_or("")),
            csv_escape(&entry.translated_text),
            csv_escape(&entry.source_lang),
            csv_escape(&entry.target_lang),
            csv_escape(entry.preset.as_key()),
            csv_escape(&entry.provider),
            csv_escape(&entry.last_accessed_at),
        ];
        out.push_str(&row.join(","));
        out.push_str("\r\n");
    }
    out
}

pub fn default_export_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::document_dir)
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn export_favorites_to_dir(
    entries: &[HistoryEntry],
    format: ExportFormat,
    dir: &Path,
) -> Result<PathBuf, String> {
    let stamp = format_utc_timestamp(SystemTime::now());
    export_favorites_to_dir_with_stamp(entries, format, dir, &stamp)
}

pub(crate) fn export_favorites_to_dir_with_stamp(
    entries: &[HistoryEntry],
    format: ExportFormat,
    dir: &Path,
    stamp: &str,
) -> Result<PathBuf, String> {
    use std::io::{ErrorKind, Write};

    if entries.is_empty() {
        return Err("暂无可导出的收藏记录".into());
    }
    fs::create_dir_all(dir).map_err(|e| format!("创建导出目录失败: {e}"))?;
    let content = match format {
        ExportFormat::Markdown => format_favorites_markdown(entries),
        ExportFormat::Csv => format_favorites_csv(entries),
    };
    let ext = format.extension();
    for suffix in 0usize..10_000 {
        let filename = if suffix == 0 {
            format!("yanxi-favorites-{stamp}.{ext}")
        } else {
            format!("yanxi-favorites-{stamp}_{suffix}.{ext}")
        };
        let path = dir.join(filename);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(content.as_bytes())
                    .map_err(|e| format!("写入导出文件失败: {e}"))?;
                return Ok(path);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("写入导出文件失败: {e}")),
        }
    }
    Err("导出文件名冲突次数过多".into())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::models::PromptPreset;

    fn sample_favorites() -> Vec<HistoryEntry> {
        vec![
            HistoryEntry {
                hash_key: "hk1".into(),
                original_text: "serendipity".into(),
                translated_text: "意外发现珍奇事物的运气".into(),
                source_lang: "en".into(),
                target_lang: "zh-CN".into(),
                provider: "deepseek".into(),
                preset: PromptPreset::Explain,
                phonetic: Some("/ˌserənˈdɪpəti/".into()),
                detected_lang: Some("en".into()),
                latency_ms: 120.0,
                is_favorite: true,
                last_accessed_at: "2026-11-29 10:00:00".into(),
                access_count: 2,
            },
            HistoryEntry {
                hash_key: "hk2".into(),
                original_text: "hello, \"world\"\nline 2".into(),
                translated_text: "你好，\"世界\"".into(),
                source_lang: "en".into(),
                target_lang: "zh-CN".into(),
                provider: "microsoft".into(),
                preset: PromptPreset::Translate,
                phonetic: None,
                detected_lang: Some("en".into()),
                latency_ms: 40.0,
                is_favorite: true,
                last_accessed_at: "2026-11-29 10:05:00".into(),
                access_count: 1,
            },
        ]
    }

    #[test]
    fn utc_timestamp_handles_epoch_and_leap_day() {
        assert_eq!(format_utc_timestamp(UNIX_EPOCH), "1970-01-01_000000");
        assert_eq!(
            format_utc_timestamp(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            "2023-11-14_221320"
        );
        // 2024-02-29 00:00:00 UTC
        assert_eq!(
            format_utc_timestamp(UNIX_EPOCH + Duration::from_secs(1_709_164_800)),
            "2024-02-29_000000"
        );
    }

    #[test]
    fn formats_markdown_and_rfc4180_csv_with_utf8_bom() {
        let entries = sample_favorites();
        let md = format_favorites_markdown(&entries);
        assert!(md.contains("# 言蹊翻译收藏本"));
        assert!(md.contains("## 1. serendipity"));
        assert!(md.contains("`/ˌserənˈdɪpəti/`"));
        assert!(md.contains("`解释`"));
        assert!(md.contains("> line 2"));

        let csv = format_favorites_csv(&entries);
        assert!(csv.starts_with('\u{FEFF}'));
        assert!(csv.contains("\"hello, \"\"world\"\"\nline 2\""));
        assert!(csv.contains("\"你好，\"\"世界\"\"\""));
    }

    #[test]
    fn exports_files_to_temp_directory_and_rejects_empty_list() {
        let dir = std::env::temp_dir().join(format!("yanxi_export_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let err = export_favorites_to_dir(&[], ExportFormat::Markdown, &dir).unwrap_err();
        assert!(err.contains("暂无可导出"));

        let entries = sample_favorites();
        let md_path = export_favorites_to_dir(&entries, ExportFormat::Markdown, &dir).unwrap();
        let csv_path = export_favorites_to_dir(&entries, ExportFormat::Csv, &dir).unwrap();
        assert!(md_path.is_file());
        assert!(csv_path.is_file());
        let csv_bytes = fs::read(&csv_path).unwrap();
        assert!(csv_bytes.starts_with(&[0xEF, 0xBB, 0xBF]));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_second_exports_use_collision_suffixes_without_overwriting() {
        let dir = std::env::temp_dir().join(format!("yanxi_export_collision_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let entries = sample_favorites();
        let stamp = "20261215-120000";

        let p0 = export_favorites_to_dir_with_stamp(&entries, ExportFormat::Markdown, &dir, stamp)
            .unwrap();
        let p1 = export_favorites_to_dir_with_stamp(&entries, ExportFormat::Markdown, &dir, stamp)
            .unwrap();
        let p2 = export_favorites_to_dir_with_stamp(&entries, ExportFormat::Markdown, &dir, stamp)
            .unwrap();

        assert_eq!(p0.file_name().unwrap(), "yanxi-favorites-20261215-120000.md");
        assert_eq!(p1.file_name().unwrap(), "yanxi-favorites-20261215-120000_1.md");
        assert_eq!(p2.file_name().unwrap(), "yanxi-favorites-20261215-120000_2.md");
        assert!(p0.exists() && p1.exists() && p2.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
