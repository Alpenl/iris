//! Desktop adapter for one user-selected regular file. Never scan its parent.
use super::{DocumentError, DocumentView, MAX_PDF_BYTES, ReadError, ReadPurpose, ResourceId};
use crate::resources::ReadSource;
use iris_base::fs_util::{FileStamp, read_stamped_file_bounded};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

struct Selection {
    path: PathBuf,
    stamp: FileStamp,
    source: ReadSource,
}

/// Share the selected immutable input across views, not their page or cancellation state.
#[derive(Clone)]
pub struct LocalPdf(Arc<Selection>);

impl LocalPdf {
    /// On a worker, pass the desktop-validated local path and the stamp captured
    /// at selection. Do not supply a path from a document or a viewer.
    pub fn load(id: ResourceId, path: &Path, selected: FileStamp) -> Result<Self, DocumentError> {
        if !path.is_absolute() {
            return Err(DocumentError::Source);
        }
        if !(1..=MAX_PDF_BYTES).contains(&selected.len()) {
            return Err(DocumentError::Size);
        }
        if FileStamp::read(path).map_err(|_| DocumentError::Source)? != Some(selected) {
            return Err(ReadError::Changed.into());
        }
        let (bytes, stamp) = read_stamped_file_bounded(path, selected.len() as usize)
            .map_err(|_| DocumentError::Source)?
            .ok_or(DocumentError::Source)?;
        if stamp != selected || bytes.len() as u64 != selected.len() {
            return Err(ReadError::Changed.into());
        }
        let local = Self(Arc::new(Selection {
            path: path.to_path_buf(),
            stamp,
            source: ReadSource::from_bytes(id, bytes.into()),
        }));
        local.recheck()?;
        Ok(local)
    }

    /// The desktop can also call this on a worker after a file-change notification.
    /// A replaced file invalidates every viewport and every pending result.
    pub fn recheck(&self) -> Result<(), DocumentError> {
        let current = FileStamp::read(&self.0.path)
            .map_err(|_| DocumentError::Source)?
            .ok_or(DocumentError::Source)?;
        if current != self.0.stamp {
            self.0.source.revoke_all();
            return Err(ReadError::Changed.into());
        }
        Ok(())
    }

    pub fn open_view(&self, expires: Instant) -> Result<DocumentView, DocumentError> {
        self.recheck()?;
        let reader = self
            .0
            .source
            .grant(ReadPurpose::Open, 0..self.0.stamp.len(), expires)?;
        let mut view = DocumentView::open(reader)?;
        view.local = Some(self.clone());
        Ok(view)
    }
}
