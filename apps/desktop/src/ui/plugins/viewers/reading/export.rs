//! Host-owned annotation summary export (Markdown & plain text). Operates
//! strictly on profile-owned excerpts and user annotations with zero
//! dependency on any installed viewer plugin, so exports keep working even
//! after a viewer package is uninstalled.
#[cfg(test)]
use iris_base::fs_util::new_file::{NewFile, content_sha256};
use iris_base::text::has_control_or_bidi;
#[cfg(test)]
use std::path::Path;

const MAX_SUMMARY_BYTES: usize = 512 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::plugins::viewers) enum ExportFormat {
    Markdown,
    PlainText,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui::plugins::viewers) struct AnnotationEntry {
    pub title: String,
    pub locator: String,
    pub excerpt: String,
    pub note: String,
}

fn sanitize_single_line(text: &str) -> Result<String, &'static str> {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || has_control_or_bidi(trimmed)
        || trimmed.contains(['\r', '\n', '\u{2028}', '\u{2029}'])
    {
        return Err("批注标题或位置包含无效字符，无法导出。");
    }
    Ok(trimmed.to_owned())
}

fn sanitize_block(text: &str) -> Result<String, &'static str> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("批注正文不能为空。");
    }
    for line in trimmed.lines() {
        if has_control_or_bidi(line) {
            return Err("批注内容包含控制字符或双向控制符，已阻止导出。");
        }
    }
    Ok(trimmed.to_owned())
}

pub(in crate::ui::plugins::viewers) fn format_summary(
    entries: &[AnnotationEntry],
    format: ExportFormat,
    english: bool,
) -> Result<String, &'static str> {
    if entries.is_empty() {
        return Err(if english {
            "No annotations to export."
        } else {
            "没有可导出的批注摘要。"
        });
    }
    let mut out = String::new();
    match format {
        ExportFormat::Markdown => {
            out.push_str(if english {
                "# Reading Annotation Summary\n\n"
            } else {
                "# 阅读批注摘要\n\n"
            });
            for (idx, entry) in entries.iter().enumerate() {
                let title = sanitize_single_line(&entry.title)?;
                let locator = sanitize_single_line(&entry.locator)?;
                let excerpt = sanitize_block(&entry.excerpt)?;
                let note = sanitize_block(&entry.note)?;
                out.push_str(&format!("## {}. {} ({})\n\n", idx + 1, title, locator));
                for line in excerpt.lines() {
                    out.push_str("> ");
                    out.push_str(line);
                    out.push('\n');
                }
                out.push('\n');
                out.push_str(&note);
                out.push_str("\n\n");
            }
        }
        ExportFormat::PlainText => {
            out.push_str(if english {
                "Reading Annotation Summary\n==========================\n\n"
            } else {
                "阅读批注摘要\n============\n\n"
            });
            for (idx, entry) in entries.iter().enumerate() {
                let title = sanitize_single_line(&entry.title)?;
                let locator = sanitize_single_line(&entry.locator)?;
                let excerpt = sanitize_block(&entry.excerpt)?;
                let note = sanitize_block(&entry.note)?;
                let (excerpt_lbl, note_lbl) = if english {
                    ("Excerpt", "Note")
                } else {
                    ("摘录", "批注")
                };
                out.push_str(&format!(
                    "[{}] {} ({})\n{}: {}\n{}: {}\n\n",
                    idx + 1,
                    title,
                    locator,
                    excerpt_lbl,
                    excerpt,
                    note_lbl,
                    note
                ));
            }
        }
    }
    if out.len() > MAX_SUMMARY_BYTES {
        return Err(if english {
            "Annotation summary exceeds export limit."
        } else {
            "批注摘要超出导出大小限制。"
        });
    }
    Ok(out)
}

/// Atomically save the host-owned annotation summary to a brand-new local file
/// via `NewFile`, refusing existing files or unsafe paths.
#[cfg(test)]
pub(in crate::ui::plugins::viewers) fn save_summary_file(
    path: &Path,
    entries: &[AnnotationEntry],
    format: ExportFormat,
    english: bool,
) -> Result<[u8; 32], &'static str> {
    let text = format_summary(entries, format, english)?;
    let bytes = text.as_bytes();
    let digest = content_sha256(bytes);
    let destination = NewFile::selected(path).map_err(|_| "目标文件无效或已存在，未覆盖。")?;
    let mut staged = destination
        .stage(bytes.len() as u64, Some(digest))
        .map_err(|_| "无法暂存批注摘要文件。")?;
    for chunk in bytes.chunks(16 * 1024) {
        staged.append(chunk).map_err(|_| "写入批注摘要分块失败。")?;
    }
    staged
        .publish(|| true)
        .map_err(|_| "发布批注摘要文件失败，原文件未受影响。")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::plugins::viewers::tests::installed;
    use iris_base::rt::CancelToken;
    use iris_plugin_host::ProfileMode;
    use std::fs;

    #[test]
    fn annotation_summary_exports_markdown_and_text_even_after_viewer_uninstall() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (mut center, _trust) = installed(&root);
        let scope = (7_u64, 9_u64);
        let snap = center.snapshot(ProfileMode::Normal, Default::default(), None);
        let selected = center.selected_release(scope, &snap).unwrap();
        let (store, _, _) = center
            .installation(scope, snap.current().unwrap().owner.registration().unwrap())
            .unwrap();
        // Uninstall the viewer package completely before exporting annotations
        assert!(center.retire_selection(scope, &snap, &selected, false));
        store.uninstall(&selected).unwrap();
        let scan = center
            .scan_request(scope)
            .unwrap()
            .open(&root)
            .unwrap()
            .read(&CancelToken::new())
            .unwrap();
        center.reconcile(scan);
        assert!(store.selected("sample.viewer").unwrap().is_none());

        // Host-owned annotation summary export continues to work cleanly!
        let entries = vec![AnnotationEntry {
            title: "Chapter 1".into(),
            locator: "page-02".into(),
            excerpt: "Key passage preserved locally.".into(),
            note: "Important takeaway for review.".into(),
        }];
        let md = format_summary(&entries, ExportFormat::Markdown, true).unwrap();
        assert!(md.contains("# Reading Annotation Summary"));
        assert!(md.contains("> Key passage preserved locally."));
        assert!(md.contains("Important takeaway for review."));

        let txt = format_summary(&entries, ExportFormat::PlainText, false).unwrap();
        assert!(txt.contains("阅读批注摘要"));
        assert!(txt.contains("摘录: Key passage preserved locally."));

        let out_md = root.join("annotations-summary.md");
        let sha = save_summary_file(&out_md, &entries, ExportFormat::Markdown, true).unwrap();
        assert_eq!(content_sha256(&fs::read(&out_md).unwrap()), sha);
        // Existing file is never overwritten by NewFile
        assert!(save_summary_file(&out_md, &entries, ExportFormat::Markdown, true).is_err());

        // BiDi override injection is rejected
        let bad = vec![AnnotationEntry {
            title: "Safe\u{202E}Evil".into(),
            locator: "p1".into(),
            excerpt: "ok".into(),
            note: "ok".into(),
        }];
        assert!(format_summary(&bad, ExportFormat::Markdown, true).is_err());
    }
}
