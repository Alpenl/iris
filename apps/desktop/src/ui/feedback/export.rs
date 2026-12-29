//! A single no-clobber publication. The picker grants a directory only.
//! The bytes come exclusively from the immutable review.
use iris_app::FeedbackPreview;
use iris_base::{fs_util::new_file::NewFile, rt::CancelToken};
use std::{
    borrow::Cow,
    io::{self, ErrorKind},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaveError {
    Exists,
    Unavailable,
    Cancelled,
}

impl From<io::Error> for SaveError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            ErrorKind::AlreadyExists => Self::Exists,
            _ => Self::Unavailable,
        }
    }
}

pub(super) fn save(
    dir: &Path,
    preview: &FeedbackPreview,
    screenshot: Option<&[u8]>,
    token: &CancelToken,
) -> Result<(), SaveError> {
    let allowed = || !token.is_cancelled() && preview.live();
    if !allowed() {
        return Err(SaveError::Cancelled);
    }
    let name = if screenshot.is_some() {
        "iris-feedback.zip"
    } else {
        "iris-feedback.txt"
    };
    if !dir.is_absolute() {
        return Err(SaveError::Unavailable);
    }
    let folder = crate::startup::resolve_local(dir).ok_or(SaveError::Unavailable)?;
    let output = NewFile::selected(&folder.join(name))?;
    let bytes = match screenshot {
        Some(png) => Cow::Owned(iris_data::feedback::archive(preview.text(), png)?),
        None => Cow::Borrowed(preview.text().as_bytes()),
    };
    if !allowed() {
        return Err(SaveError::Cancelled);
    }
    let mut pending = output.stage(bytes.len() as u64, None)?;
    pending.append(&bytes)?;
    pending.publish(allowed).map_err(|error| {
        if allowed() {
            SaveError::from(error)
        } else {
            SaveError::Cancelled
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_the_preview_reaches_a_new_file_and_the_second_save_cannot_replace_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("iris-feedback.txt");
        let preview = FeedbackPreview::new("  切换音轨后出现卡顿。  ").unwrap();
        assert!(!path.exists());
        save(dir.path(), &preview, None, &CancelToken::new()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), preview.text().as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
        let other = FeedbackPreview::new("另一份").unwrap();
        assert_eq!(
            save(dir.path(), &other, None, &CancelToken::new()),
            Err(SaveError::Exists)
        );
        assert_eq!(fs::read(&path).unwrap(), preview.text().as_bytes());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn invalid_selection_is_not_created_and_errors_are_path_free() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("synthetic-missing");
        let feedback = FeedbackPreview::new("重试").unwrap();
        assert_eq!(
            save(&missing, &feedback, None, &CancelToken::new()),
            Err(SaveError::Unavailable)
        );
        assert!(!missing.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_destination_cannot_create_a_file_outside_the_chosen_folder() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let target = other.path().join("would-be-created");
        let path = dir.path().join("iris-feedback.txt");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let feedback = FeedbackPreview::new("播放").unwrap();
        assert!(save(dir.path(), &feedback, None, &CancelToken::new()).is_err());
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
        let mut report = FeedbackPreview::new("本机问题").unwrap();
        assert!(report.include_errors(&d));
        let stop = CancelToken::new();
        stop.cancel();
        assert_eq!(
            save(dir.path(), &report, None, &stop),
            Err(SaveError::Cancelled)
        );
        d.clear_local();
        assert_eq!(
            save(dir.path(), &report, None, &CancelToken::new()),
            Err(SaveError::Cancelled)
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
