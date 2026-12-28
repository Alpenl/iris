use crate::fs_util::FileStamp;
use crate::library::{self, Kind};
use std::path::Path;

/// A decode must match a non-empty local source before the surface is published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileVersion(FileStamp);

impl FileVersion {
    /// Match a cached or newly decoded surface to the current local file.
    pub fn read(path: &Path) -> Option<Self> {
        if library::kind_of(path) != Some(Kind::Photo) {
            return None;
        }
        Self::read_local(path)
    }

    /// Archive entries share the version of the local ZIP or CBZ that contains them.
    pub fn read_archive(path: &Path) -> Option<Self> {
        if !library::is_archive(path) {
            return None;
        }
        Self::read_local(path)
    }

    fn read_local(path: &Path) -> Option<Self> {
        if library::is_slow_network_path(path) {
            return None;
        }
        FileStamp::follow(path)
            .ok()
            .filter(|v| !v.is_empty())
            .map(Self)
    }

    /// Verify the open handle itself. Checking only the pathname before
    /// and after a read would miss a temporary replacement during the open.
    pub fn matches_file(&self, file: &std::fs::File) -> bool {
        file.metadata()
            .ok()
            .and_then(|meta| Self::from_file(file, &meta))
            .as_ref()
            == Some(self)
    }

    pub(crate) fn from_file(file: &std::fs::File, meta: &std::fs::Metadata) -> Option<Self> {
        FileStamp::from_file(file, meta)
            .ok()
            .filter(|v| !v.is_empty())
            .map(Self)
    }
}
