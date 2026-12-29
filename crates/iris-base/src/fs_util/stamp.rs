//! File identity and revision shared by atomic publishers and media caches.
use std::fs::{File, Metadata};
use std::{io, path::Path, time::SystemTime};

/// A size and modification time alone miss replaced files and restored timestamps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
    #[cfg(windows)]
    windows: (u32, u32, u32, i64),
}

#[cfg(windows)]
fn windows_version(file: &std::fs::File) -> io::Result<(u32, u32, u32, i64)> {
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
    .ok_or_else(io::Error::last_os_error)
}

impl FileStamp {
    /// Snapshot a regular destination without following a final symlink.
    /// Only a missing path yields Ok(None). Empty files also have an identity.
    pub fn read(path: &Path) -> io::Result<Option<Self>> {
        if path.file_name().is_none() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        #[cfg(unix)]
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Self::from_metadata(&meta).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
        #[cfg(not(unix))]
        {
            super::open_regular_with_metadata(path)?
                .map(|(file, meta)| Self::from_file(&file, &meta))
                .transpose()
        }
    }

    /// A media reader follows links just as the decoder does.
    pub fn follow(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Self::from_metadata(&std::fs::metadata(path)?)
        }
        #[cfg(not(unix))]
        {
            let file = File::open(path)?;
            Self::from_file(&file, &file.metadata()?)
        }
    }

    /// Capture identity from the same handle that supplied the bytes.
    pub fn from_file(_file: &File, meta: &Metadata) -> io::Result<Self> {
        Self::from_metadata(
            meta,
            #[cfg(windows)]
            windows_version(_file)?,
        )
    }

    /// Sample the file we published. Reading the pathname alone can accept
    /// a different writer's replacement as our next trusted baseline.
    pub fn published(_path: &Path, file: File) -> io::Result<Self> {
        #[cfg(windows)]
        let file = {
            // Windows may defer the last-write time until all write handles
            // close. Hold a verified read handle to that object across close.
            let reader = super::open_regular_file(_path)?.ok_or(io::ErrorKind::NotFound)?;
            if !same_file(&file, &reader)? {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            drop(file);
            reader
        };
        Self::from_file(&file, &file.metadata()?)
    }

    pub fn len(&self) -> u64 {
        self.size
    }

    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    /// Filesystem and file number on this device, for matching a rename.
    /// Hard links share the number and deleted files' numbers can be reused.
    /// Never use it alone as content identity or as a revision check.
    pub fn object_id(&self) -> Option<(u64, u64)> {
        #[cfg(unix)]
        {
            Some((self.unix.0, self.unix.1))
        }
        #[cfg(windows)]
        {
            let (volume, high, low, _) = self.windows;
            Some((u64::from(volume), (u64::from(high) << 32) | u64::from(low)))
        }
        #[cfg(not(any(unix, windows)))]
        {
            None
        }
    }

    /// A device-local revision witness for a reopened passage. This does
    /// not grant access or replace a fresh FileStamp::verify on the source.
    pub fn revision_key(&self) -> [u8; 32] {
        let nanos = match self.modified.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(d) => d.as_nanos() as i128,
            Err(e) => -(e.duration().as_nanos() as i128),
        };
        let (volume, object) = self.object_id().unwrap_or_default();
        super::new_file::checkpoint_digest(&[
            b"iris/file-revision/v1",
            std::env::consts::OS.as_bytes(),
            &volume.to_le_bytes(),
            &object.to_le_bytes(),
            &self.size.to_le_bytes(),
            &nanos.to_le_bytes(),
            #[cfg(unix)]
            &self.unix.2.to_le_bytes(),
            #[cfg(unix)]
            &self.unix.3.to_le_bytes(),
            #[cfg(windows)]
            &self.windows.3.to_le_bytes(),
        ])
    }

    fn from_metadata(
        meta: &Metadata,
        #[cfg(windows)] windows: (u32, u32, u32, i64),
    ) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if !meta.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            size: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            unix: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            windows,
        })
    }

    pub fn verify(path: &Path, expected: Option<&Self>) -> io::Result<()> {
        if Self::read(path)?.as_ref() != expected {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        Ok(())
    }
}

/// Compare object identity only. An open directory's change time can advance
/// while a transfer populates it.
#[cfg(windows)]
pub fn same_file(a: &File, b: &File) -> io::Result<bool> {
    let id = |file: &File| windows_version(file).map(|(volume, hi, lo, _)| (volume, hi, lo));
    Ok(id(a)? == id(b)?)
}
