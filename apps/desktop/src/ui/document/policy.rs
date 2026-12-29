//! Shortcuts are local to the focused page. They are not an editable text field.
use crate::platform::pdf::MAX_INPUT_BYTES;
use std::path::Path;

pub(super) const PPTX_DISABLED: &str =
    "未启用 PPTX 转换，原件已保留。可在原应用中导出 PDF 后再打开。";
pub(super) const SIZE_LIMIT: &str = "文件为空或超过离线 PDF 组件的 64 MiB 上限。原件已保留。";
pub(super) const COMPONENT_CHANGED: &str =
    "离线 PDF 组件已移除或更换。本次读取已停止，请重新打开。";

const _: () = assert!(MAX_INPUT_BYTES == 64 << 20);

pub(super) const MISSING_ENGINE: &str =
    "缺少已验证的离线 PDF 渲染组件。原件已保留，请在组件可用后重新打开。";

pub(super) fn unavailable(path: &Path, safe: bool, ready: bool) -> Option<&'static str> {
    let ext = path.extension().unwrap_or_default();
    if ext.eq_ignore_ascii_case("pptx") {
        Some(PPTX_DISABLED)
    } else if !ext.eq_ignore_ascii_case("pdf") {
        Some("当前查看器只支持 PDF，原件已保留。")
    } else if safe {
        Some("安全模式仅支持播放。请在普通窗口打开 PDF。")
    } else if !ready {
        Some(MISSING_ENGINE)
    } else {
        None
    }
}

/// A source may present an opaque name. The explicit "open as PDF" command
/// authorizes the selected representation only. No conversion fallback exists.
pub(super) fn selection_error(title: &str, size: u64, ready: bool) -> Option<&'static str> {
    if Path::new(title)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pptx"))
    {
        Some(PPTX_DISABLED)
    } else if !ready {
        Some(MISSING_ENGINE)
    } else if !(1..=MAX_INPUT_BYTES).contains(&size) {
        Some(SIZE_LIMIT)
    } else {
        None
    }
}

pub(super) fn page_value(value: f64, count: u32) -> Option<u32> {
    (count > 0 && value.is_finite()).then(|| value.round().clamp(1., f64::from(count)) as u32)
}

#[derive(Default)]
pub(super) struct Digits(String);

impl Digits {
    pub(super) fn push(&mut self, key: &str) -> bool {
        if !matches!(key.as_bytes(), [b'0'..=b'9']) {
            return false;
        }
        // Keep one overflow digit. Never navigate to a truncated prefix.
        if self.0.len() <= 5 {
            self.0.push_str(key);
        }
        true
    }

    pub(super) fn pending(&self) -> bool {
        !self.0.is_empty()
    }

    pub(super) fn backspace(&mut self) {
        self.0.pop();
    }

    pub(super) fn page(&self, count: u32) -> Option<u32> {
        self.0
            .parse()
            .ok()
            .filter(|n| self.0.len() <= 5 && (1..=count).contains(n))
    }

    pub(super) fn hint(&self, count: u32) -> String {
        if self.page(count).is_some() {
            format!("转到第 {} 页 · 回车确认", self.0)
        } else {
            format!("{} 超出页码范围 1–{count}，退格修改", self.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pptx_never_requests_a_decoder_or_hides_the_original() {
        for ready in [true, false] {
            let label = unavailable(Path::new("中文 文档.PpTx"), false, ready).unwrap();
            assert!(label.contains("未启用 PPTX") && label.contains("原件已保留"));
            assert!(unavailable(Path::new("a.ppt"), false, ready).is_some());
            assert!(unavailable(Path::new("a.pdf"), true, ready).is_some());
        }
        let pdf = Path::new("A.PDF");
        assert!(unavailable(pdf, false, false).unwrap().contains("离线 PDF"));
        assert_eq!(unavailable(pdf, false, true), None);
    }

    #[test]
    fn a_remote_title_cannot_start_conversion_or_authorize_a_reader() {
        for ready in [true, false] {
            assert_eq!(selection_error("演示.PpTx", 1, ready), Some(PPTX_DISABLED));
        }
        assert_eq!(selection_error("OPAQUE", 5, false), Some(MISSING_ENGINE));
        assert_eq!(selection_error("OPAQUE", 5, true), None);
        assert_eq!(selection_error("x.pdf", MAX_INPUT_BYTES, true), None);
        for size in [0, MAX_INPUT_BYTES + 1, u64::MAX] {
            assert_eq!(selection_error("x.pdf", size, true), Some(SIZE_LIMIT));
        }
    }

    #[test]
    fn numeric_shortcuts_are_independent_and_never_accept_an_overflow_prefix() {
        let mut left = Digits::default();
        let mut right = Digits::default();
        assert!(left.push("3"));
        assert!(right.push("8") && right.push("0"));
        assert_eq!((left.page(80), right.page(80)), (Some(3), Some(80)));
        assert!(left.pending() && left.hint(80).contains("3"));
        assert!(!left.push("12") && !left.push("ー"));
        assert_eq!(right.page(79), None);
        right.backspace();
        assert_eq!(right.page(79), Some(8));
        let mut over = Digits::default();
        for key in ["0", "0", "0", "0", "1", "1", "1"] {
            over.push(key);
        }
        assert_eq!(over.page(80), None);
        assert!(over.hint(80).contains("超出"));
    }

    #[test]
    fn accessible_range_uses_one_based_pages_and_finite_numbers() {
        assert_eq!(page_value(3., 80), Some(3));
        assert_eq!(page_value(0., 80), Some(1));
        assert_eq!(page_value(79.5, 80), Some(80));
        assert_eq!(page_value(81., 80), Some(80));
        assert_eq!(page_value(1., 0), None);
        assert_eq!(page_value(f64::INFINITY, 80), None);
        assert_eq!(page_value(f64::NAN, 80), None);
    }
}
