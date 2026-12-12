//! User-requested local exports. Capture the selection before the folder
//! chooser, then stream one original at a time on a background worker.
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use tempfile::NamedTempFile;

use super::FileVersion;
use crate::library::{self, Kind};

/// A local file and the version the user chose. No handle is held across the
/// folder picker, even when thousands of files are selected.
pub struct LocalPhoto {
    path: PathBuf,
    version: FileVersion,
}

fn changed() -> io::Error {
    io::Error::other("photo or destination changed")
}

fn check(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn open_photo(path: &Path) -> io::Result<(File, FileVersion)> {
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
    Ok((file, version))
}

impl LocalPhoto {
    pub fn capture(path: PathBuf, expected: Option<&FileVersion>) -> io::Result<Self> {
        let (_, version) = open_photo(&path)?;
        if expected.is_some_and(|expected| *expected != version) {
            return Err(changed());
        }
        Ok(Self { path, version })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn open(&self) -> io::Result<File> {
        let (file, version) = open_photo(&self.path)?;
        if self.version != version {
            return Err(changed());
        }
        Ok(file)
    }

    /// Output bytes have already been encoded without the source metadata.
    pub fn save_screenshot(
        &self,
        target: &Path,
        mut bytes: &[u8],
        cancelled: &AtomicBool,
    ) -> io::Result<()> {
        check(cancelled)?;
        let name = target.file_name().ok_or_else(changed)?;
        let mut destination = Destination::open(target.parent().ok_or_else(changed)?)?;
        destination.publish(self, name, bytes.len() as u64, &mut bytes, cancelled)?;
        Ok(())
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct CopyReport {
    pub copied: usize,
    pub renamed: usize,
    pub failed: usize,
}

pub struct Selection {
    photos: Vec<LocalPhoto>,
    failed: usize,
}

impl Selection {
    /// The currently displayed item has an even earlier version, from open.
    /// Other files are snapshotted here, before the user picks a destination.
    pub fn capture(
        paths: Vec<PathBuf>,
        current: Option<(PathBuf, FileVersion)>,
        cancelled: &AtomicBool,
    ) -> io::Result<Self> {
        let mut photos = Vec::with_capacity(paths.len());
        let mut failed = 0;
        for path in paths {
            check(cancelled)?;
            let expected = current.as_ref().filter(|(p, _)| *p == path).map(|(_, v)| v);
            match LocalPhoto::capture(path, expected) {
                Ok(photo) => photos.push(photo),
                Err(_) => failed += 1,
            }
        }
        Ok(Self { photos, failed })
    }

    pub fn count(&self) -> usize {
        self.photos.len()
    }

    pub fn copy_into(self, folder: &Path, cancelled: &AtomicBool) -> CopyReport {
        let mut report = CopyReport {
            failed: self.failed,
            ..CopyReport::default()
        };
        if cancelled.load(Ordering::Acquire) {
            return report;
        }
        let Ok(mut destination) = Destination::open(folder) else {
            report.failed += self.photos.len();
            return report;
        };
        for photo in self.photos {
            if cancelled.load(Ordering::Acquire) {
                break;
            }
            let copy = photo.open().and_then(|mut file| {
                let name = photo.path.file_name().ok_or_else(changed)?;
                destination.publish(&photo, name, file.metadata()?.len(), &mut file, cancelled)
            });
            match copy {
                Ok(renamed) => {
                    report.copied += 1;
                    report.renamed += usize::from(renamed);
                }
                Err(_) if cancelled.load(Ordering::Acquire) => break,
                Err(_) => report.failed += 1,
            }
        }
        report
    }
}

struct Destination {
    folder: PathBuf,
    directory: File,
    next: HashMap<OsString, usize>,
    buffer: Vec<u8>,
}

impl Destination {
    fn open(folder: &Path) -> io::Result<Self> {
        if !folder.is_absolute() || !folder.symlink_metadata()?.is_dir() {
            return Err(changed());
        }
        let folder = folder.canonicalize()?;
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            // Hold the folder without FILE_SHARE_DELETE for this export.
            options
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        }
        let directory = options.open(&folder)?;
        Ok(Self {
            folder,
            directory,
            next: HashMap::new(),
            buffer: vec![0; 128 << 10],
        })
    }

    fn publish(
        &mut self,
        source: &LocalPhoto,
        name: &OsStr,
        bytes: u64,
        reader: &mut impl Read,
        cancelled: &AtomicBool,
    ) -> io::Result<bool> {
        check(cancelled)?;
        verify(&self.directory, &self.folder)?;
        let mut stage = tempfile::Builder::new()
            .prefix(".iris-")
            .suffix(".part")
            .rand_bytes(16)
            .tempfile_in(&self.folder)?;
        let result = self.write(&mut stage, bytes, reader, cancelled);
        // Do not publish or clean up another file substituted for our staging path.
        if verify(&self.directory, &self.folder).is_err()
            || verify(stage.as_file(), stage.path()).is_err()
        {
            stage.disable_cleanup(true);
            return Err(changed());
        }
        result?;
        check(cancelled)?;
        let mut number = self.next.get(name).copied().unwrap_or(1);
        loop {
            let candidate = numbered(name, number);
            let _original = source.open()?;
            check(cancelled)?;
            // NOREPLACE / MoveFileEx without REPLACE_EXISTING. No check-then-
            // overwrite, even for a dangling symlink or a simultaneous export.
            match stage.persist_noclobber(self.folder.join(candidate)) {
                Ok(_) => {
                    self.next.insert(name.to_owned(), number + 1);
                    return Ok(number != 1);
                }
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                    stage = e.file;
                    number += 1;
                }
                Err(e) => return Err(e.error),
            }
        }
    }

    fn write(
        &mut self,
        stage: &mut NamedTempFile,
        bytes: u64,
        reader: &mut impl Read,
        cancelled: &AtomicBool,
    ) -> io::Result<()> {
        let mut limited = reader.take(bytes);
        while limited.limit() != 0 {
            check(cancelled)?;
            let len = limited.read(&mut self.buffer)?;
            if len == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            stage.write_all(&self.buffer[..len])?;
        }
        check(cancelled)?;
        stage.as_file().sync_all()
    }
}

#[cfg(unix)]
fn verify(file: &File, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let original = file.metadata()?;
    let current = path.symlink_metadata()?;
    if (current.dev(), current.ino()) != (original.dev(), original.ino()) {
        return Err(changed());
    }
    Ok(())
}

#[cfg(windows)]
fn verify(file: &File, path: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let current = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let id = |file| super::version::windows_version(file).map(|(drive, hi, lo, _)| (drive, hi, lo));
    if id(file).ok_or_else(changed)? != id(&current).ok_or_else(changed)? {
        return Err(changed());
    }
    Ok(())
}

fn numbered(name: &OsStr, number: usize) -> OsString {
    if number == 1 {
        return name.to_owned();
    }
    let path = Path::new(name);
    let mut out = path.file_stem().unwrap_or(name).to_owned();
    out.push(format!(" ({number})"));
    if let Some(extension) = path.extension() {
        out.push(".");
        out.push(extension);
    }
    out
}

#[cfg(test)]
mod tests;
