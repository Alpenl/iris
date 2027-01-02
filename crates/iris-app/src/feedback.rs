//! The authored draft excludes all optional material. The desktop supplies
//! only the reviewed, re-encoded pixels, never the selected file or its path.
mod delivery;
mod details;
use crate::diagnostics::{Diagnostics, LocalPreview, WindowLive};
pub use delivery::{Delivery, DeliveryState, Receipt, ReceiptKey, Reception};
pub use details::FeedbackDetails;
use std::sync::Arc;

pub struct FeedbackPreview {
    text: String,
    author_bytes: usize,
    window: WindowLive,
    local: Option<(usize, LocalPreview)>,
    screenshot: Option<Arc<[u8]>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackError {
    Empty,
    TooLong,
    PrivateDetails,
}

impl FeedbackPreview {
    pub const MAX_CHARS: usize = 4_000;
    pub const MAX_SCREENSHOT_BYTES: usize = 2 * 1024 * 1024;

    pub fn validate_draft(draft: &str) -> Result<(), FeedbackError> {
        if draft.chars().nth(Self::MAX_CHARS).is_some() {
            return Err(FeedbackError::TooLong);
        }
        if draft.trim().is_empty() {
            return Err(FeedbackError::Empty);
        }
        // Guard against accidental pastes, never try to rewrite prose or claim
        // to detect every secret. The user still reviews the entire export.
        let lower = draft.to_ascii_lowercase();
        if draft.contains(['/', '\\', '@', '\u{2028}', '\u{2029}'])
            || iris_base::text::has_control_or_bidi(draft)
            || lower
                .split("bearer")
                .skip(1)
                .any(|rest| rest.starts_with(char::is_whitespace))
            || "authorization|cookie|password|token|api_key|api-key|api key|apikey"
                .split('|')
                .any(|key| {
                    lower
                        .split(key)
                        .skip(1)
                        .any(|r| r.trim_start().starts_with([':', '=', '：', '＝']))
                })
        {
            return Err(FeedbackError::PrivateDetails);
        }
        Ok(())
    }

    pub fn new(draft: &str, diagnostics: &Diagnostics) -> Result<Self, FeedbackError> {
        Self::validate_draft(draft)?;
        Ok(Self {
            text: draft.to_owned(),
            author_bytes: draft.len(),
            window: diagnostics.window_live(),
            local: None,
            screenshot: None,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Freeze the explicit options into the same text the user reviews and
    /// exports. The author's draft still ends before the first optional line.
    pub fn with_details(
        draft: &str,
        details: &FeedbackDetails,
        diagnostics: &Diagnostics,
        english: bool,
    ) -> Result<Self, FeedbackError> {
        let mut report = Self::new(draft, diagnostics)?;
        details.append_to(&mut report.text, english);
        Ok(report)
    }

    /// The only portion eligible for a local draft.
    pub fn author(&self) -> &str {
        &self.text[..self.author_bytes]
    }

    /// The error counts are rendered separately as a table.
    pub fn before_counts(&self) -> &str {
        self.local
            .as_ref()
            .map_or(&self.text, |(at, _)| &self.text[..*at])
    }

    pub fn errors(&self) -> Option<&LocalPreview> {
        self.local.as_ref().map(|(_, ticket)| ticket)
    }

    pub fn with_screenshot(mut self, png: Option<Arc<[u8]>>) -> Self {
        self.screenshot = png;
        self
    }

    pub fn screenshot(&self) -> Option<&[u8]> {
        self.screenshot.as_deref()
    }

    pub fn include_errors(&mut self, diagnostics: &Diagnostics) -> bool {
        self.include_errors_localized(diagnostics, false)
    }

    /// Localize only the fixed heading. The preview owns the reviewed text
    /// and exact counts for both copy and export.
    pub fn include_errors_localized(&mut self, diagnostics: &Diagnostics, english: bool) -> bool {
        if self.local.is_some() || !self.window.belongs_to(diagnostics) {
            return false;
        }
        let at = self.text.len();
        self.local = diagnostics
            .preview_local(|counts| {
                self.text.push_str(if english {
                    "\n\nLocal error summary\n"
                } else {
                    "\n\n本机错误摘要\n"
                });
                self.text.push_str(counts);
            })
            .map(|ticket| (at, ticket));
        self.local.is_some()
    }

    pub fn current(&self, diagnostics: &Diagnostics) -> bool {
        self.window.belongs_to(diagnostics)
            && self
                .errors()
                .is_none_or(|ticket| diagnostics.current_local(ticket))
    }

    pub fn live(&self) -> bool {
        self.window.live() && self.errors().is_none_or(LocalPreview::live)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::{Diagnostics, Fault, Scope};

    #[test]
    fn preview_is_only_the_authored_text_even_if_the_draft_changes() {
        let owner = Diagnostics::new(Scope::Normal);
        let mut draft = String::from("  暂停后字幕仍在更新 🎬  ");
        let preview = FeedbackPreview::new(&draft, &owner).unwrap();
        draft.clear();
        assert_eq!(preview.text(), "  暂停后字幕仍在更新 🎬  ");
    }

    #[test]
    fn empty_or_oversized_feedback_never_becomes_a_partial_report() {
        let owner = Diagnostics::new(Scope::Normal);
        let body = "⭐".repeat(4_000);
        assert_eq!(FeedbackPreview::new(&body, &owner).unwrap().text(), body);
        assert_eq!(
            FeedbackPreview::new(&(body + "字"), &owner).err(),
            Some(FeedbackError::TooLong)
        );
        for blank in ["", "   ", "　"] {
            assert_eq!(
                FeedbackPreview::new(blank, &owner).err(),
                Some(FeedbackError::Empty)
            );
        }
    }

    #[test]
    fn accidental_paths_contacts_and_copied_secrets_require_an_edit() {
        let owner = Diagnostics::new(Scope::Normal);
        for sample in [
            "打开 /tmp/synthetic/clip.mov",
            r"打开 C:\synthetic\clip.mov",
            r"\\example.invalid\share\clip",
            "来自 https://example.invalid/?token=synthetic",
            "user@example.invalid",
            "Authorization: Bearer synthetic",
            "Cookie: sid=synthetic",
            "TOKEN = synthetic",
            "password:synthetic",
            "未预览的\n第二行",
        ] {
            assert_eq!(
                FeedbackPreview::new(sample, &owner).err(),
                Some(FeedbackError::PrivateDetails)
            );
        }
    }

    #[test]
    fn local_keyboard_punctuation_cannot_bypass_review_of_pasted_credentials() {
        let owner = Diagnostics::new(Scope::Normal);
        for sample in [
            "Authorization：synthetic",
            "API key = synthetic",
            "apiKey=synthetic",
            "Bearer　synthetic",
            "Cookie＝synthetic",
            "Token　： synthetic",
        ] {
            assert_eq!(
                FeedbackPreview::new(sample, &owner).err(),
                Some(FeedbackError::PrivateDetails)
            );
        }
        let plain = "反馈：API key 输入框为空。Token 按钮没有焦点。";
        assert_eq!(FeedbackPreview::new(plain, &owner).unwrap().author(), plain);
    }

    #[test]
    fn attaching_errors_is_explicit_and_clearing_or_replacing_the_owner_revokes_export() {
        let mut local = Diagnostics::new(Scope::Normal);
        let mut other = Diagnostics::new(Scope::Normal);
        local.record_error(Fault::Open);
        other.record_error(Fault::Open);
        let mut report = FeedbackPreview::new("暂停异常", &local).unwrap();
        assert_eq!(report.text(), "暂停异常");
        assert!(!report.include_errors(&other));
        assert!(report.include_errors(&local));
        assert!(report.text().contains("player open 1"));
        assert_eq!(report.author(), "暂停异常");
        assert!(report.current(&local));
        assert!(!report.current(&other));
        assert!(report.live());
        local.clear_local();
        assert!(!report.current(&local));
        assert!(!report.live());
    }

    #[test]
    fn plain_text_preview_is_bound_to_owning_window_and_invalidated_on_close() {
        for scope in [Scope::Normal, Scope::Safe, Scope::Private] {
            let mut owner = Diagnostics::new(scope);
            let peer = Diagnostics::new(scope);
            let report = FeedbackPreview::new("纯文本不勾错误摘要", &owner).unwrap();
            assert!(report.errors().is_none());
            assert!(report.live());
            assert!(report.current(&owner));
            assert!(!report.current(&peer));
            owner.close();
            assert!(!report.live());
            assert!(!report.current(&owner));
            let closed = FeedbackPreview::new("已关闭窗口", &owner).unwrap();
            assert!(!closed.live());
            assert!(!closed.current(&owner));
        }
    }

    #[test]
    fn heading_language_preserves_the_authored_line_and_revocable_counts() {
        for (english, heading) in [(true, "Local error summary"), (false, "本机错误摘要")] {
            let mut d = Diagnostics::new(Scope::Normal);
            let author = "  本机错误摘要 · Local error summary ⭐  ";
            let mut report = FeedbackPreview::new(author, &d).unwrap();
            assert!(!report.include_errors_localized(&d, english));
            assert_eq!(report.text(), author);
            d.record_error(Fault::Open);
            assert!(report.include_errors_localized(&d, english));
            assert!(!report.include_errors_localized(&d, !english));
            assert_eq!(report.author(), author);
            assert_eq!(
                report.text(),
                format!("{author}\n\n{heading}\nplayer open 1\n")
            );
            d.clear_local();
            assert!(!report.live());
        }
    }

    #[test]
    fn private_or_changed_diagnostics_never_join_a_draft() {
        let mut local = Diagnostics::new(Scope::Private);
        local.record_error(Fault::Open);
        let mut report = FeedbackPreview::new("仅文字", &local).unwrap();
        assert!(!report.include_errors(&local));
        assert_eq!(report.text(), "仅文字");
        let mut normal = Diagnostics::new(Scope::Normal);
        normal.record_error(Fault::Audio);
        let mut report = FeedbackPreview::new("仅文字", &normal).unwrap();
        assert!(report.include_errors(&normal));
        assert!(!report.include_errors(&normal));
        normal.record_error(Fault::Worker);
        assert!(!report.live());
        assert!(!report.text().contains("worker"));
    }
}
