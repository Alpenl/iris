use crate::library::{self, Kind};
use std::path::Path;
use std::time::SystemTime;

/// A path alone is not a cache key. Check before and after a decode and
/// before promoting a prefetched surface, including for a repeated filename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileVersion {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
    #[cfg(windows)]
    windows: (u32, u32, u32, i64),
}

#[cfg(windows)]
pub(super) fn windows_version(file: &std::fs::File) -> Option<(u32, u32, u32, i64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let mut id = BY_HANDLE_FILE_INFORMATION::default();
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: the handle lives through both calls. FileBasicInfo is the
    // matching class for the initialized, correctly sized FILE_BASIC_INFO.
    let ok = unsafe {
        GetFileInformationByHandle(file.as_raw_handle(), &mut id) != 0
            && GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileBasicInfo,
                (&raw mut info).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            ) != 0
    };
    ok.then_some((
        id.dwVolumeSerialNumber,
        id.nFileIndexHigh,
        id.nFileIndexLow,
        info.ChangeTime,
    ))
}

impl FileVersion {
    /// Match a cached or newly decoded surface to the current local file.
    pub fn read(path: &Path) -> Option<Self> {
        if library::is_slow_network_path(path) || library::kind_of(path) != Some(Kind::Photo) {
            return None;
        }
        #[cfg(unix)]
        {
            Self::from_metadata(&std::fs::metadata(path).ok()?)
        }
        #[cfg(not(unix))]
        {
            let file = std::fs::File::open(path).ok()?;
            Self::from_file(&file, &file.metadata().ok()?)
        }
    }

    /// Match any local regular file (without photo-extension filtering) against a cached snapshot.
    pub(crate) fn read_any(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        {
            Self::from_metadata(&std::fs::symlink_metadata(path).ok()?)
        }
        #[cfg(not(unix))]
        {
            let file =
                crate::fs_util::retry_sharing_violation(|| std::fs::File::open(path)).ok()?;
            Self::from_file(&file, &file.metadata().ok()?)
        }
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

    /// Take identity from the same handle that supplies file contents, not a second
    /// lookup of a path which may have been replaced in the meantime.
    pub(crate) fn from_file_any(file: &std::fs::File, meta: &std::fs::Metadata) -> Option<Self> {
        Self::from_file(file, meta)
    }

    /// Take identity from the same handle that supplies EXIF, not a second
    /// lookup of a path which may have been replaced in the meantime.
    pub(super) fn from_file(_file: &std::fs::File, meta: &std::fs::Metadata) -> Option<Self> {
        Self::from_metadata(
            meta,
            #[cfg(windows)]
            windows_version(_file)?,
        )
    }

    fn from_metadata(
        meta: &std::fs::Metadata,
        #[cfg(windows)] windows: (u32, u32, u32, i64),
    ) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if !meta.is_file() || meta.len() == 0 {
            return None;
        }
        Some(Self {
            size: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            unix: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            windows,
        })
    }
}
