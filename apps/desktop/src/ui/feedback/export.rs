//! A single no-clobber publication. The picker grants a directory only.
//! The bytes come exclusively from the immutable review.
use super::{Appearance, Mode};
use iris_app::{
    FeedbackPreview,
    diagnostics::{Diagnostics, LocalPreview},
};
use iris_base::rt::CancelToken;
use iris_data::feedback::Document;
use std::{
    io::{self, ErrorKind},
    path::{Component, Path},
    sync::{Arc, Weak},
};

/// Bind the approved image bytes to the same snapshot as the displayed text.
/// A folder picker must never look up a replacement image or read its path.
pub(super) enum Review {
    Feedback(Arc<FeedbackPreview>),
    Diagnostics { text: String, ticket: LocalPreview },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaveError {
    Exists,
    Unavailable,
    Cancelled,
    Dismissed,
    Picker,
}

impl SaveError {
    pub(super) fn message(self, a: Appearance) -> &'static str {
        macro_rules! msg {
            ($($v:ident => ($zh:literal, $en:literal);)+) => {
                match self { $(Self::$v => a.label($zh, $en),)+ }
            };
        }
        msg! {
            Exists => ("目标已存在或已更换，请选择其他文件夹。", "The destination exists or changed. Choose another folder.");
            Unavailable => ("无法安全导出，请选择可写的本机文件夹。", "Cannot export safely. Choose a writable local folder.");
            Cancelled => ("授权或预览已失效，未导出。请重新预览。", "Permission or preview expired. Nothing was exported. Preview again.");
            Dismissed => ("已取消导出。", "Export cancelled.");
            Picker => ("无法选择导出文件夹，请重新选择。", "Could not select a folder. Choose a folder again.");
        }
    }
}

impl From<io::Error> for SaveError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            ErrorKind::AlreadyExists => Self::Exists,
            _ => Self::Unavailable,
        }
    }
}

impl Review {
    pub(super) fn new(report: FeedbackPreview, png: Option<Arc<[u8]>>) -> Self {
        Self::Feedback(Arc::new(report.with_screenshot(png)))
    }

    pub(super) fn diagnostics(mode: Mode, owner: &Diagnostics) -> Option<Self> {
        let (text, ticket) = owner.local_report(super::scope(mode))?;
        Some(Self::Diagnostics { text, ticket })
    }

    pub(super) fn feedback(&self) -> Option<&FeedbackPreview> {
        match self {
            Self::Feedback(report) => Some(report),
            Self::Diagnostics { .. } => None,
        }
    }

    pub(super) fn text(&self) -> &str {
        match self {
            Self::Feedback(report) => report.text(),
            Self::Diagnostics { text, .. } => text,
        }
    }

    pub(super) fn current(&self, owner: &Diagnostics) -> bool {
        match self {
            Self::Feedback(report) => report.current(owner),
            Self::Diagnostics { ticket, .. } => owner.current_local(ticket),
        }
    }

    pub(super) fn live(&self) -> bool {
        match self {
            Self::Feedback(report) => report.live(),
            Self::Diagnostics { ticket, .. } => ticket.live(),
        }
    }

    pub(super) fn document(&self) -> Document<'_> {
        match self {
            Self::Feedback(report) => Document::Feedback {
                text: report.text(),
                screenshot: report.screenshot(),
            },
            Self::Diagnostics { text, .. } => Document::Diagnostics(text),
        }
    }

    pub(super) fn prompt(&self, a: Appearance) -> String {
        format!(
            "{} {}",
            a.label("新建", "Create"),
            self.document().filename()
        )
    }

    // Native pickers can outlive cancellation, the overlay or its window.
    pub(super) fn for_picker(self: &Arc<Self>, owner: &Diagnostics) -> Option<Weak<Self>> {
        self.current(owner).then(|| Arc::downgrade(self))
    }

    pub(super) fn save(&self, dir: &Path, token: &CancelToken) -> Result<(), SaveError> {
        let allowed = || !token.is_cancelled() && self.live();
        if !allowed() {
            return Err(SaveError::Cancelled);
        }
        if !dir.is_absolute() || dir.components().any(|part| part == Component::ParentDir) {
            return Err(SaveError::Unavailable);
        }
        let folder = crate::startup::resolve_local(dir).ok_or(SaveError::Unavailable)?;
        iris_data::feedback::export(&folder, self.document(), allowed).map_err(|error| {
            if allowed() {
                SaveError::from(error)
            } else {
                SaveError::Cancelled
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn text(body: &str, owner: &Diagnostics) -> Review {
        Review::new(FeedbackPreview::new(body, owner).unwrap(), None)
    }

    #[test]
    fn diagnostics_export_uses_only_live_window_counts_and_never_writes_a_feedback_file() {
        use iris_app::diagnostics::{Channel, Fault, Scope, Status};
        let private = Diagnostics::new(Scope::Private);
        assert!(Review::diagnostics(Mode::Private, &private).is_none());
        for (mode, scope) in [(Mode::Normal, Scope::Normal), (Mode::Safe, Scope::Safe)] {
            let mut owner = Diagnostics::new(scope);
            let dir = tempfile::tempdir().unwrap();
            let token = CancelToken::new();
            let peer = Diagnostics::new(scope);
            assert!(Review::diagnostics(Mode::Private, &owner).is_none());
            assert!(Review::diagnostics(mode, &private).is_none());
            let empty = Arc::new(Review::diagnostics(mode, &owner).unwrap());
            assert!(empty.feedback().is_none());
            assert!(empty.for_picker(&peer).is_none());
            let pending = empty.for_picker(&owner).unwrap();
            owner.record_open(&Err::<(), _>("synthetic://guest@example.invalid/file.mp4"));
            assert_eq!(
                pending.upgrade().unwrap().save(dir.path(), &token),
                Err(SaveError::Cancelled)
            );
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
            let review = Review::diagnostics(mode, &owner).unwrap();
            assert!(review.feedback().is_none());
            assert_eq!(
                review.prompt(Appearance::default()),
                "新建 iris-diagnostics.txt"
            );
            let expected = format!(
                "Iris {}\n{}\nplayer open 1\n",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS
            );
            assert_eq!(review.text(), expected);
            review.save(dir.path(), &token).unwrap();
            let path = dir.path().join("iris-diagnostics.txt");
            assert_eq!(fs::read(&path).unwrap(), expected.as_bytes());
            owner.record_error(Fault::Audio);
            let revised = Review::diagnostics(mode, &owner).unwrap();
            assert_eq!(revised.save(dir.path(), &token), Err(SaveError::Exists));
            assert_eq!(fs::read(&path).unwrap(), expected.as_bytes());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
            owner.close();
            assert!(!revised.live());
            assert!(Review::diagnostics(mode, &owner).is_none());
            for channel in [Channel::Usage, Channel::Errors] {
                assert_eq!(owner.status(channel), Status::Unavailable);
                assert!(owner.preview(channel, |_| panic!()).is_none());
            }
        }
    }

    #[test]
    fn export_errors_have_localized_recovery_steps_without_the_selected_path() {
        let zh = Appearance::default();
        let en = zh.with_english(true);
        for (error, cn, english) in [
            (SaveError::Exists, "其他文件夹", "another folder"),
            (
                SaveError::Unavailable,
                "可写的本机文件夹",
                "writable local folder",
            ),
            (SaveError::Cancelled, "重新预览", "Preview again"),
            (SaveError::Dismissed, "已取消导出", "Export cancelled"),
            (SaveError::Picker, "重新选择", "Choose a folder again"),
        ] {
            assert!(error.message(zh).contains(cn));
            assert!(error.message(en).contains(english));
            for a in [zh, en] {
                assert!(!error.message(a).contains(['/', '\\']));
            }
        }
    }

    #[test]
    fn a_pending_picker_has_no_ownership_of_the_document_or_image() {
        use iris_app::diagnostics::{Fault, Scope};
        let bytes: Arc<[u8]> = Arc::from(&b"synthetic image"[..]);
        let retained = Arc::downgrade(&bytes);
        let mut owner = Diagnostics::new(Scope::Normal);
        owner.record_error(Fault::Open);
        let mut report = FeedbackPreview::new("撤销", &owner).unwrap();
        assert!(report.include_errors(&owner));
        let review = Arc::new(Review::new(report, Some(bytes)));
        let pending = review.for_picker(&owner).unwrap();
        assert!(
            review
                .for_picker(&Diagnostics::new(Scope::Normal))
                .is_none()
        );
        assert_eq!(
            review.prompt(Appearance::default()),
            "新建 iris-feedback.zip"
        );
        let english = Appearance::default().with_english(true);
        assert_eq!(review.prompt(english), "Create iris-feedback.zip");
        owner.clear_local();
        assert!(review.for_picker(&owner).is_none());
        drop(review);
        assert!(pending.upgrade().is_none());
        assert!(retained.upgrade().is_none());
        let plain = text("另一份文字", &owner);
        assert_eq!(plain.prompt(english), "Create iris-feedback.txt");
        assert_eq!(
            plain.prompt(Appearance::default()),
            "新建 iris-feedback.txt"
        );
        assert!(pending.upgrade().is_none());
    }

    #[test]
    fn only_the_preview_reaches_a_new_file_and_the_second_save_cannot_replace_it() {
        use iris_app::diagnostics::Scope;
        let owner = Diagnostics::new(Scope::Normal);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("iris-feedback.txt");
        let preview = text("  切换音轨后出现卡顿。  ", &owner);
        assert!(!path.exists());
        preview.save(dir.path(), &CancelToken::new()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), preview.text().as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
        let other = text("另一份", &owner);
        assert_eq!(
            other.save(dir.path(), &CancelToken::new()),
            Err(SaveError::Exists)
        );
        assert_eq!(fs::read(&path).unwrap(), preview.text().as_bytes());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn invalid_selection_is_not_created_and_errors_are_path_free() {
        use iris_app::diagnostics::Scope;
        let owner = Diagnostics::new(Scope::Normal);
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("synthetic-missing");
        let feedback = text("重试", &owner);
        let child = dir.path().join("subfolder");
        fs::create_dir(&child).unwrap();
        for invalid in [missing.as_path(), &child.join(".."), Path::new("relative")] {
            assert_eq!(
                feedback.save(invalid, &CancelToken::new()),
                Err(SaveError::Unavailable)
            );
        }
        assert!(!dir.path().join("iris-feedback.txt").exists());
        assert!(!missing.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_destination_cannot_create_a_file_outside_the_chosen_folder() {
        use iris_app::diagnostics::Scope;
        let owner = Diagnostics::new(Scope::Normal);
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let target = other.path().join("would-be-created");
        let path = dir.path().join("iris-feedback.txt");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let feedback = text("播放", &owner);
        assert!(feedback.save(dir.path(), &CancelToken::new()).is_err());
        assert!(!target.exists());
        assert!(path.is_symlink());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn cancelling_or_revoking_the_error_ticket_never_publishes() {
        use iris_app::diagnostics::{Diagnostics, Fault, Scope};
        let dir = tempfile::tempdir().unwrap();
        let mut d = Diagnostics::new(Scope::Normal);
        d.record_error(Fault::Open);
        let mut report = FeedbackPreview::new("本机问题", &d).unwrap();
        assert!(report.include_errors(&d));
        let review = Review::new(report, None);
        let stop = CancelToken::new();
        stop.cancel();
        assert_eq!(review.save(dir.path(), &stop), Err(SaveError::Cancelled));
        d.clear_local();
        assert_eq!(
            review.save(dir.path(), &CancelToken::new()),
            Err(SaveError::Cancelled)
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn plain_feedback_without_error_summary_is_invalidated_immediately_on_window_close() {
        use iris_app::diagnostics::{Diagnostics, Scope};
        for scope in [Scope::Normal, Scope::Safe, Scope::Private] {
            let dir = tempfile::tempdir().unwrap();
            let mut owner = Diagnostics::new(scope);
            let peer = Diagnostics::new(scope);
            let report = FeedbackPreview::new("不附带错误摘要的纯文本反馈", &owner).unwrap();
            let review = Arc::new(Review::new(report, None));
            assert!(review.live());
            assert!(review.for_picker(&peer).is_none());
            let pending = review.for_picker(&owner).unwrap();
            owner.close();
            assert!(!review.live());
            assert!(review.for_picker(&owner).is_none());
            assert_eq!(
                pending
                    .upgrade()
                    .unwrap()
                    .save(dir.path(), &CancelToken::new()),
                Err(SaveError::Cancelled)
            );
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }
}
