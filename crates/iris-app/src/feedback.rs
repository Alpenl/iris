//! One explicit, local feedback preview. No player, path, identity or diagnostic input.
pub struct FeedbackPreview(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackError {
    Empty,
    TooLong,
    PrivateDetails,
}

impl FeedbackPreview {
    pub const MAX_CHARS: usize = 4_000;

    pub fn new(draft: &str) -> Result<Self, FeedbackError> {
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
            || draft.chars().any(char::is_control)
            || lower.contains("bearer ")
            || [
                "authorization",
                "cookie",
                "password",
                "token",
                "api_key",
                "api-key",
            ]
            .iter()
            .any(|key| {
                lower
                    .split(key)
                    .skip(1)
                    .any(|rest| rest.trim_start().starts_with([':', '=']))
            })
        {
            return Err(FeedbackError::PrivateDetails);
        }
        Ok(Self(draft.to_owned()))
    }

    pub fn text(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_is_only_the_authored_text_even_if_the_draft_changes() {
        let mut draft = String::from("  暂停后字幕仍在更新 🎬  ");
        let preview = FeedbackPreview::new(&draft).unwrap();
        draft.clear();
        assert_eq!(preview.text(), "  暂停后字幕仍在更新 🎬  ");
    }

    #[test]
    fn empty_or_oversized_feedback_never_becomes_a_partial_report() {
        let body = "⭐".repeat(4_000);
        assert_eq!(FeedbackPreview::new(&body).unwrap().text(), body);
        assert_eq!(
            FeedbackPreview::new(&(body + "字")).err(),
            Some(FeedbackError::TooLong)
        );
        for blank in ["", "   ", "　"] {
            assert_eq!(
                FeedbackPreview::new(blank).err(),
                Some(FeedbackError::Empty)
            );
        }
    }

    #[test]
    fn accidental_paths_contacts_and_copied_secrets_require_an_edit() {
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
                FeedbackPreview::new(sample).err(),
                Some(FeedbackError::PrivateDetails)
            );
        }
    }
}
