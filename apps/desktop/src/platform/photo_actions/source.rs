//! This value must originate in an accepted local OpenRequest and the
//! revision returned by its *own* still decoder. It grants no sibling access.
use iris_base::{
    fs_util::{FileStamp, is_symlink_or_reparse, open_stamped_file},
    rt::CancelToken,
};
use std::{
    fs::File,
    io::{self, ErrorKind},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Photo {
    path: PathBuf,
    revision: FileStamp,
    extension: &'static str,
}

pub(super) fn active(cancel: &CancelToken) -> io::Result<()> {
    if cancel.is_cancelled() {
        return Err(ErrorKind::Interrupted.into());
    }
    Ok(())
}

impl Photo {
    pub(crate) fn decoded(path: &Path, revision: FileStamp) -> Option<Self> {
        let raw = path.to_str()?;
        if !path.is_absolute()
            || raw.contains('\0')
            || raw.contains("://")
            || raw.starts_with("//")
            || path.components().any(|p| matches!(p, Component::ParentDir))
            || revision.is_empty()
            || revision.len() > 64 * 1024 * 1024
            || revision
                .object_id()
                .is_none_or(|(volume, id)| volume == 0 || id == 0)
        {
            return None;
        }
        #[cfg(windows)]
        {
            use std::path::Prefix;
            if !matches!(path.components().next(), Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
                || path.components().any(|p| matches!(p, Component::Normal(n)
                    if n.to_string_lossy().contains(':') || n.to_string_lossy().ends_with([' ', '.'])))
            {
                return None;
            }
        }
        let suffix = path.extension()?;
        let extension = ["png", "jpg", "jpeg", "jpe", "jfif", "webp"]
            .into_iter()
            .find(|ext| suffix.eq_ignore_ascii_case(ext))?;
        Some(Self {
            path: path.to_owned(),
            revision,
            extension,
        })
    }

    /// Compare an already registered row to this exact decoded source.
    pub(crate) fn matches_path(&self, candidate: &Path) -> bool {
        self.path == candidate
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn revision(&self) -> FileStamp {
        self.revision
    }

    pub(crate) fn extension(&self) -> &'static str {
        self.extension
    }

    pub(crate) fn size_bytes(&self) -> u64 {
        self.revision.len()
    }

    pub(super) fn open(&self, cancel: &CancelToken) -> io::Result<File> {
        active(cancel)?;
        #[cfg(target_os = "windows")]
        if !super::native::local_volume(self.path()) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let parent = self.path.parent().ok_or(ErrorKind::InvalidInput)?;
        let mut current = PathBuf::new();
        for part in parent.components() {
            current.push(part);
            if matches!(part, Component::Normal(_)) {
                let meta = current.symlink_metadata()?;
                if !meta.is_dir() || is_symlink_or_reparse(&meta) {
                    return Err(ErrorKind::InvalidInput.into());
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            // NSURL may resolve links when reading volume properties.
            FileStamp::verify(self.path(), Some(&self.revision))?;
            if !super::native::local_volume(self.path()) {
                return Err(ErrorKind::PermissionDenied.into());
            }
        }
        let (file, revision) = open_stamped_file(self.path())?.ok_or(ErrorKind::NotFound)?;
        if revision != self.revision {
            return Err(ErrorKind::InvalidData.into());
        }
        FileStamp::verify(self.path(), Some(&self.revision))?;
        active(cancel)?;
        Ok(file)
    }

    pub(crate) fn verify(&self, cancel: &CancelToken) -> io::Result<()> {
        self.open(cancel).map(drop)
    }

    // The caller has already reviewed the specific action in this window.
    // A system refusal is final. There is no second attempt via another API.
    pub(super) fn apply(
        &self,
        cancel: &CancelToken,
        system: impl FnOnce(&Self, &CancelToken) -> bool,
    ) -> bool {
        self.verify(cancel).is_ok() && system(self, cancel)
    }
}
