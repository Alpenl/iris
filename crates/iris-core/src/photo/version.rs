use crate::fs_util::FileStamp;
use crate::library::{self, Kind};
use std::fs::{File, OpenOptions};
use std::io;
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

    /// Keep the album entry as the display identity, but decode only the
    /// expected local file. Exports never resolve a link this way.
    pub fn open_for_decode(&self, path: &Path) -> io::Result<File> {
        if !path.is_absolute() || library::is_slow_network_path(path) {
            return Err(changed());
        }
        let target;
        let source = if path.is_symlink() {
            target = library::safe_resolve_path(path);
            if !library::same_media_decoder(path, &target) {
                return Err(changed());
            }
            &target
        } else {
            path
        };
        open_photo(source, Some(self)).map(|(file, _)| file)
    }

    /// Verify the open handle itself. Checking only the pathname before
    /// and after a read would miss a temporary replacement during the open.
    pub fn matches_file(&self, file: &File) -> bool {
        file.metadata()
            .ok()
            .and_then(|meta| Self::from_file(file, &meta))
            .as_ref()
            == Some(self)
    }

    pub(crate) fn from_file(file: &File, meta: &std::fs::Metadata) -> Option<Self> {
        FileStamp::from_file(file, meta)
            .ok()
            .filter(|v| !v.is_empty())
            .map(Self)
    }
}

pub(super) fn changed() -> io::Error {
    io::Error::other("photo or destination changed")
}

pub(super) fn open_photo(
    path: &Path,
    expected: Option<&FileVersion>,
) -> io::Result<(File, FileVersion)> {
    if !path.is_absolute()
        || library::kind_of(path) != Some(Kind::Photo)
        || library::is_slow_network_path(path)
    {
        return Err(changed());
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Do not follow a replacement link or block opening a substituted FIFO.
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        opts.share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(changed());
        }
    }
    let version = FileVersion::from_file(&file, &meta).ok_or_else(changed)?;
    if expected.is_some_and(|expected| *expected != version) {
        return Err(changed());
    }
    Ok((file, version))
}
