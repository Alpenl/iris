use iris_app::FeedbackPreview;
use std::{
    io::{ErrorKind, Write},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaveError {
    Exists,
    Unavailable,
}

/// The picker grants a directory, never the document body or an implicit
/// destination. Stage beside the target and publish without a replace race.
pub(super) fn save(dir: &Path, preview: &FeedbackPreview) -> Result<(), SaveError> {
    if !dir.is_absolute() {
        return Err(SaveError::Unavailable);
    }
    let mut staged = tempfile::NamedTempFile::new_in(dir).map_err(|_| SaveError::Unavailable)?;
    staged
        .write_all(preview.text().as_bytes())
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|_| SaveError::Unavailable)?;
    staged
        .persist_noclobber(dir.join("iris-feedback.txt"))
        .map(drop)
        .map_err(|e| match e.error.kind() {
            ErrorKind::AlreadyExists => SaveError::Exists,
            _ => SaveError::Unavailable,
        })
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
        save(dir.path(), &preview).unwrap();
        assert_eq!(fs::read(&path).unwrap(), preview.text().as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
        let other = FeedbackPreview::new("另一份").unwrap();
        assert_eq!(save(dir.path(), &other), Err(SaveError::Exists));
        assert_eq!(fs::read(&path).unwrap(), preview.text().as_bytes());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn invalid_selection_is_not_created_and_errors_are_path_free() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("synthetic-missing");
        let feedback = FeedbackPreview::new("重试").unwrap();
        assert_eq!(save(&missing, &feedback), Err(SaveError::Unavailable));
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
        assert!(save(dir.path(), &feedback).is_err());
        assert!(!target.exists());
        assert!(path.is_symlink());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
