//! Explicit directory import is a separate grant from a transient drop.
//! Only a complete single-level listing may disconnect missing library rows.
use crate::startup;
use iris_app::{LocalBatch, LocalInput, file_intent};
use iris_base::{fs_util::is_symlink_or_reparse, rt::CancelToken};
use iris_data::library::AuthorizedFile;
use std::{
    collections::HashSet,
    fs::{self, ReadDir},
    io,
    path::{Path, PathBuf},
};

// Leave one row in the writer's 65,536-change transaction for the library header.
// Reaching either this enumeration limit or a writer limit rejects the whole scan.
const MAX_ENTRIES: usize = 65_535;

pub(super) struct Directory {
    path: PathBuf,
    entries: Option<ReadDir>,
    complete: bool,
    remaining: usize,
    files: HashSet<PathBuf>,
}

impl Directory {
    pub(super) fn selected(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let path = startup::resolve_local(path)
            .filter(|p| p.is_dir())
            .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(Self {
            path,
            entries: None,
            complete: false,
            remaining: MAX_ENTRIES,
            files: HashSet::new(),
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    // Open lazily, after the index has captured the directory modification time.
    fn next_file(&mut self, cancel: &CancelToken) -> io::Result<Option<AuthorizedFile>> {
        loop {
            if cancel.is_cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let reader = match &mut self.entries {
                Some(reader) => reader,
                None => self.entries.insert(fs::read_dir(&self.path)?),
            };
            let Some(entry) = reader.next().transpose()? else {
                self.entries = None;
                self.complete = true;
                return Ok(None);
            };
            self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or(io::ErrorKind::FileTooLarge)?;
            let path = entry.path();
            if !file_intent(&path).can_play() {
                continue;
            }
            let metadata = entry.metadata()?;
            if !metadata.is_file() || is_symlink_or_reparse(&metadata) {
                continue;
            }
            if path.parent() != Some(&self.path) || !startup::recheck_media(&path) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if !self.files.insert(path.clone()) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            return Ok(Some(AuthorizedFile {
                path,
                captured: None,
            }));
        }
    }

    pub(super) fn files<'a>(
        &'a mut self,
        cancel: &'a CancelToken,
    ) -> impl Iterator<Item = io::Result<AuthorizedFile>> + 'a {
        let mut failed = false;
        std::iter::from_fn(move || {
            if failed || self.complete {
                return None;
            }
            let next = self.next_file(cancel);
            failed = next.is_err();
            next.transpose()
        })
    }

    /// Current library sort order may arrange only the original grants. Any
    /// extra, duplicate or missing path invalidates the entire handoff.
    pub(super) fn into_batch<'a>(
        mut self,
        order: impl IntoIterator<Item = &'a Path>,
    ) -> Option<LocalBatch> {
        if !self.complete {
            return None;
        }
        let mut inputs = Vec::with_capacity(self.files.len() + 1);
        inputs.push(LocalInput::Directory {
            path: self.path,
            truncated: false,
        });
        for path in order {
            inputs.push(LocalInput::Listed(self.files.take(path)?));
        }
        self.files.is_empty().then(|| LocalBatch::route(inputs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::OpenIntent;
    use std::fs;

    #[test]
    fn a_user_import_can_browse_the_398th_image_without_playing_or_recursing() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path();
        for n in 0..398 {
            fs::write(folder.join(format!("image{n:03}.jpg")), b"picture").unwrap();
        }
        fs::create_dir(folder.join("nested")).unwrap();
        fs::write(folder.join("nested/private.jpg"), b"picture").unwrap();
        fs::write(folder.join("notes.txt"), b"notes").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(folder.join("nested/private.jpg"), folder.join("link.jpg"))
            .unwrap();
        let mut listing = Directory::selected(folder).unwrap();
        let mut listed = listing
            .files(&CancelToken::new())
            .collect::<io::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(listed.len(), 398);
        listed.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        let batch = listing
            .into_batch(listed.iter().map(|f| f.path.as_path()))
            .unwrap();
        assert_eq!(batch.items().len(), 399);
        assert!(batch.start_row().is_none());
        assert!(batch.playback().is_none());
        assert_eq!(
            batch.items()[0].intent(),
            OpenIntent::Directory { truncated: false }
        );
        assert_eq!(
            batch.items()[398].path().unwrap().file_name().unwrap(),
            "image397.jpg"
        );
        assert!(
            batch.items()[1..]
                .iter()
                .all(|row| row.intent() == OpenIntent::Image)
        );
    }

    #[test]
    fn a_library_row_cannot_extend_or_retarget_a_directory_grant() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path();
        fs::write(folder.join("listed.mp4"), b"sample").unwrap();
        let choose = || Directory::selected(folder).unwrap();
        assert!(choose().into_batch([]).is_none());
        let read = || {
            let mut listing = choose();
            listing
                .files(&CancelToken::new())
                .collect::<io::Result<Vec<_>>>()
                .unwrap();
            listing
        };
        let active = read();
        let valid = active.path().join("listed.mp4");
        let other = active.path().join("not-listed.mp4");
        assert!(active.into_batch([other.as_path()]).is_none());
        assert!(
            read()
                .into_batch([valid.as_path(), valid.as_path()])
                .is_none()
        );
        assert!(read().into_batch([]).is_none());
        assert!(read().into_batch([valid.as_path()]).is_some());
    }

    #[test]
    fn interrupted_over_budget_and_disguised_media_are_not_complete_listings() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path();
        fs::write(folder.join("a.mp4"), b"clip").unwrap();
        fs::write(folder.join("b.mp4"), b"clip").unwrap();
        let mut listing = Directory::selected(folder).unwrap();
        let cancel = CancelToken::new();
        let mut files = listing.files(&cancel);
        assert!(files.next().unwrap().is_ok());
        cancel.cancel();
        assert_eq!(
            files.next().unwrap().err().unwrap().kind(),
            io::ErrorKind::Interrupted
        );
        let mut small = Directory::selected(folder).unwrap();
        small.remaining = 1;
        let active = CancelToken::new();
        let result = small.files(&active).collect::<io::Result<Vec<_>>>();
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::FileTooLarge);
        fs::write(folder.join("b.mp4"), b"#EXTM3U\nfile:///private.mp4").unwrap();
        let mut listing = Directory::selected(folder).unwrap();
        assert!(
            listing
                .files(&active)
                .collect::<io::Result<Vec<_>>>()
                .is_err()
        );
        assert!(Directory::selected(&folder.join("a.mp4")).is_err());
        assert!(Directory::selected(Path::new("relative")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_does_not_grant_access_to_another_folder() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("media");
        fs::create_dir(&target).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        assert!(Directory::selected(&alias).is_err());
        assert!(Directory::selected(&alias.join(".")).is_err());
    }
}
