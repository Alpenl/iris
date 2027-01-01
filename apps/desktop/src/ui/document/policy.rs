//! Shortcuts are local to the focused page. They are not an editable text field.
use crate::platform::pdf::MAX_INPUT_BYTES;
use std::path::Path;

pub(super) use super::super::PPTX_DISABLED;
pub(super) const SIZE_LIMIT: &str = "文件为空或超过离线 PDF 组件的 64 MiB 上限。原件已保留。";
pub(super) const COMPONENT_CHANGED: &str =
    "离线 PDF 组件已移除或更换。本次读取已停止，请重新打开。";
pub(super) const PLUGIN_REVOKED: &str =
    "PDF 查看器插件已停用、卸载或撤销授权。本次阅读已停止，原件已保留。";

const _: () = assert!(MAX_INPUT_BYTES == 64 << 20);

pub(super) const MISSING_ENGINE: &str =
    "缺少已验证的离线 PDF 渲染组件。原件已保留，请在组件可用后重新打开。";

/// Validate a plugin-authorized PDF handoff before activating the offline
/// renderer. Rejects PPTX conversion attempts and out-of-bounds sizes.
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
pub(super) struct Digits {
    buf: String,
    overflow: usize,
}

impl Digits {
    pub(super) fn push(&mut self, key: &str) -> bool {
        if !matches!(key.as_bytes(), [b'0'..=b'9']) {
            return false;
        }
        // Keep one visible overflow digit and count any further overflow digits
        // so Backspace never navigates to a truncated prefix prematurely.
        if self.buf.len() <= 5 {
            self.buf.push_str(key);
        } else {
            self.overflow = self.overflow.saturating_add(1);
        }
        true
    }

    pub(super) fn pending(&self) -> bool {
        !self.buf.is_empty()
    }

    pub(super) fn backspace(&mut self) {
        if self.overflow > 0 {
            self.overflow -= 1;
        } else {
            self.buf.pop();
        }
    }

    pub(super) fn page(&self, count: u32) -> Option<u32> {
        (self.overflow == 0 && self.buf.len() <= 5)
            .then(|| self.buf.parse().ok())
            .flatten()
            .filter(|n| (1..=count).contains(n))
    }

    pub(super) fn hint(&self, count: u32) -> String {
        if self.page(count).is_some() {
            format!("转到第 {} 页 · 回车确认", self.buf)
        } else if self.overflow > 0 {
            format!("{}… 超出页码范围 1–{count}，退格修改", self.buf)
        } else {
            format!("{} 超出页码范围 1–{count}，退格修改", self.buf)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_preserves_pptx_refusal_and_enforces_engine_and_size_bounds() {
        for ready in [true, false] {
            let label = selection_error("演示.PpTx", 1, ready).unwrap();
            assert_eq!(label, PPTX_DISABLED);
            assert!(label.contains("未启用 PPTX") && label.contains("原件已保留"));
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
        // 7 digits pushed ("0000111"): 1st backspace drops to 6 digits ("000011"),
        // which MUST remain rejected rather than navigating to truncated prefix 1.
        over.backspace();
        assert_eq!(over.page(80), None);
        assert!(over.hint(80).contains("超出"));
        // 2nd backspace genuinely reaches 5 digits ("00001" -> page 1).
        over.backspace();
        assert_eq!(over.page(80), Some(1));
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
