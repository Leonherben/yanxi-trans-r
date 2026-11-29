use eframe::egui::{self, Color32, FontFamily, FontId, TextFormat};

use crate::gui::views::theme::ThemePalette;

pub(crate) fn build_markdown_layout_job(
    text: &str,
    palette: &ThemePalette,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let lines: Vec<&str> = text.split('\n').collect();
    let mut in_code_block = false;
    let mut emitted_any = false;

    for (idx, raw_line) in lines.iter().enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed_start = line.trim_start();

        if trimmed_start.starts_with("```") {
            in_code_block = !in_code_block;
            continue;
        }

        if emitted_any {
            let newline_fmt = if in_code_block {
                code_text_format(palette, palette.fs_trans * 0.9)
            } else {
                plain_text_format(palette, palette.fs_trans, palette.ink)
            };
            job.append("\n", 0.0, newline_fmt);
        }
        emitted_any = true;

        if in_code_block {
            job.append(
                line,
                0.0,
                code_text_format(palette, palette.fs_trans * 0.9),
            );
            continue;
        }

        if let Some((scale, content)) = parse_heading(trimmed_start) {
            append_inline_markdown(
                &mut job,
                content,
                palette.fs_trans * scale,
                palette.strong_ink(),
                true,
                palette,
            );
            continue;
        }

        if let Some((indent, content)) = parse_list_item(line) {
            if !indent.is_empty() {
                job.append(
                    indent,
                    0.0,
                    plain_text_format(palette, palette.fs_trans, palette.ink),
                );
            }
            job.append(
                "• ",
                0.0,
                plain_text_format(palette, palette.fs_trans, palette.sub),
            );
            append_inline_markdown(
                &mut job,
                content,
                palette.fs_trans,
                palette.ink,
                false,
                palette,
            );
            continue;
        }

        append_inline_markdown(&mut job, line, palette.fs_trans, palette.ink, false, palette);
        let _ = idx;
    }

    job
}

fn parse_heading(trimmed: &str) -> Option<(f32, &str)> {
    if let Some(rest) = trimmed.strip_prefix("### ") {
        Some((1.05, rest))
    } else if let Some(rest) = trimmed.strip_prefix("## ") {
        Some((1.12, rest))
    } else if let Some(rest) = trimmed.strip_prefix("# ") {
        Some((1.20, rest))
    } else {
        None
    }
}

fn parse_list_item(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start();
    let indent_len = line.len() - trimmed.len();
    let indent = &line[..indent_len];
    if let Some(rest) = trimmed.strip_prefix("- ") {
        Some((indent, rest))
    } else if let Some(rest) = trimmed.strip_prefix("* ") {
        Some((indent, rest))
    } else {
        None
    }
}

fn plain_text_format(palette: &ThemePalette, size: f32, color: Color32) -> TextFormat {
    let _ = palette;
    TextFormat {
        font_id: FontId::proportional(size),
        color,
        ..Default::default()
    }
}

fn strong_text_format(palette: &ThemePalette, size: f32) -> TextFormat {
    TextFormat {
        font_id: FontId::proportional(size),
        color: palette.strong_ink(),
        ..Default::default()
    }
}

fn code_text_format(palette: &ThemePalette, size: f32) -> TextFormat {
    TextFormat {
        font_id: FontId::new(size, FontFamily::Monospace),
        color: palette.ink,
        background: palette.code_bg,
        ..Default::default()
    }
}

fn append_inline_markdown(
    job: &mut egui::text::LayoutJob,
    line: &str,
    base_size: f32,
    base_color: Color32,
    base_strong: bool,
    palette: &ThemePalette,
) {
    let mut rest = line;
    let base_fmt = || {
        if base_strong {
            strong_text_format(palette, base_size)
        } else {
            plain_text_format(palette, base_size, base_color)
        }
    };

    while !rest.is_empty() {
        let next_tick = rest.find('`');
        let next_bold = rest.find("**");
        let next_pos = match (next_tick, next_bold) {
            (Some(a), Some(b)) => Some((a.min(b), a <= b)),
            (Some(a), None) => Some((a, true)),
            (None, Some(b)) => Some((b, false)),
            (None, None) => None,
        };

        let Some((pos, is_code)) = next_pos else {
            job.append(rest, 0.0, base_fmt());
            break;
        };

        if pos > 0 {
            job.append(&rest[..pos], 0.0, base_fmt());
        }

        if is_code {
            let after_open = &rest[pos + 1..];
            if let Some(close) = after_open.find('`') {
                let code = &after_open[..close];
                if !code.is_empty() {
                    job.append(code, 0.0, code_text_format(palette, base_size * 0.92));
                }
                rest = &after_open[close + 1..];
            } else {
                // Unclosed backtick: emit literally and continue safely.
                job.append("`", 0.0, base_fmt());
                rest = after_open;
            }
        } else {
            let after_open = &rest[pos + 2..];
            if let Some(close) = after_open.find("**") {
                let inner = &after_open[..close];
                if !inner.is_empty() {
                    job.append(inner, 0.0, strong_text_format(palette, base_size));
                }
                rest = &after_open[close + 2..];
            } else {
                // Streaming unclosed bold: render already-received fragment emphasized without dropping chars.
                if !after_open.is_empty() {
                    job.append(after_open, 0.0, strong_text_format(palette, base_size));
                }
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_plain_text_unchanged() {
        let palette = ThemePalette::light_default();
        let job = build_markdown_layout_job("普通译文，包含中文与 punctuation。", &palette);
        assert_eq!(job.text, "普通译文，包含中文与 punctuation。");
        assert_eq!(job.sections.len(), 1);
    }

    #[test]
    fn renders_headings_lists_bold_and_inline_code() {
        let palette = ThemePalette::light_default();
        let md = "# 标题一\n## 标题二\n### 标题三\n- 列表 **加粗** 与 `code` 片段\n  * 缩进项";
        let job = build_markdown_layout_job(md, &palette);
        assert!(job.text.contains("标题一"));
        assert!(!job.text.contains("# 标题一"));
        assert!(job.text.contains("• 列表 加粗 与 code 片段"));
        assert!(job.text.contains("  • 缩进项"));
        assert!(
            job.sections
                .iter()
                .any(|s| s.format.background == palette.code_bg)
        );
        assert!(
            job.sections
                .iter()
                .any(|s| (s.format.font_id.size - palette.fs_trans * 1.20).abs() < 0.01)
        );
    }

    #[test]
    fn renders_multiline_fenced_code_block() {
        let palette = ThemePalette::for_font_size(true, 16.0);
        let md = "说明：\n```rust\nlet x = 1;\nprintln!(\"{x}\");\n```\n结束";
        let job = build_markdown_layout_job(md, &palette);
        assert!(!job.text.contains("```"));
        assert!(job.text.contains("let x = 1;\nprintln!(\"{x}\");"));
        assert!(job.sections.iter().any(|s| {
            s.format.font_id.family == FontFamily::Monospace && s.format.background == palette.code_bg
        }));
    }

    #[test]
    fn streaming_unclosed_markdown_with_multibyte_utf8_never_panics_or_drops_text() {
        let palette = ThemePalette::light_default();
        let partial = "结果：**正在生成中文片段\n```python\nprint('你好')";
        let job = build_markdown_layout_job(partial, &palette);
        assert!(job.text.contains("正在生成中文片段"));
        assert!(job.text.contains("print('你好')"));
        let dangling_stars = build_markdown_layout_job("前缀**", &palette);
        assert_eq!(dangling_stars.text, "前缀");
        let unclosed_tick = build_markdown_layout_job("`中文不闭合", &palette);
        assert_eq!(unclosed_tick.text, "`中文不闭合");
    }
}
