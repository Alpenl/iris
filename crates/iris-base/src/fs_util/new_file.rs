//! Host-selected new files. Keep the directory and staged object open across interruptions.
use super::{FileStamp, is_symlink_or_reparse};
use ring::digest::{Context, SHA256};
#[cfg(unix)]
use std::{
    ffi::CString,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
};
use std::{
    fs::{File, OpenOptions},
    io::{self, ErrorKind, Read, Seek, Write},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

mod checkpoint;
pub use checkpoint::{DiscardProbe, FileCheckpoint, checkpoint_digest};

/// Standard SHA-256 of raw content. Unlike a checkpoint key, a file digest
/// must match external content-addressed names without a framing prefix.
pub fn content_sha256(bytes: &[u8]) -> [u8; 32] {
    let mut value = [0; 32];
    value.copy_from_slice(ring::digest::digest(&SHA256, bytes).as_ref());
    value
}

/// One destination selected by the host. No directory creation or overwrite rights.
pub struct NewFile {
    directory: File,
    path: PathBuf,
    batch: bool,
}

fn batch_name(name: &std::ffi::OsStr) -> io::Result<()> {
    let text = name.to_str().ok_or(ErrorKind::InvalidInput)?;
    if text.is_empty()
        || text.contains(['/', '\\', ':'])
        || text.ends_with([' ', '.'])
        || crate::text::has_control_or_bidi(text)
        || Path::new(name).file_name() != Some(name)
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    #[cfg(windows)]
    {
        let stem = text
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$"
        ) || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| {
                n.len() == 1 && n.as_bytes()[0].is_ascii_digit() || matches!(n, "¹" | "²" | "³")
            })
        {
            return Err(ErrorKind::InvalidInput.into());
        }
    }
    Ok(())
}

fn changed() -> io::Error {
    ErrorKind::AlreadyExists.into()
}

#[cfg(unix)]
fn leaf(path: &Path) -> io::Result<CString> {
    CString::new(path.file_name().ok_or(ErrorKind::InvalidInput)?.as_bytes())
        .map_err(|_| ErrorKind::InvalidInput.into())
}

#[cfg(unix)]
fn open_at(directory: &File, path: &Path, create: bool) -> io::Result<File> {
    let name = leaf(path)?;
    let flags = libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | if create {
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR
        } else {
            libc::O_RDONLY | libc::O_NONBLOCK
        };
    // SAFETY: the directory and single component are live. O_EXCL forbids
    // replacing a pre-existing entry, and the returned fd has exactly one owner.
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags, 0o600_u32) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh, valid descriptor which we own.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn open_directory(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        options
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || is_symlink_or_reparse(&meta) {
        return Err(changed());
    }
    Ok(file)
}

impl NewFile {
    /// Capture immediately on selection. The caller must use a trusted picker result.
    pub fn selected(path: &Path) -> io::Result<Self> {
        let name = path.file_name().ok_or(ErrorKind::InvalidInput)?;
        let parent = path.parent().ok_or(ErrorKind::InvalidInput)?;
        if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
            return Err(ErrorKind::InvalidInput.into());
        }
        #[cfg(windows)]
        {
            use std::path::Prefix;
            if !matches!(path.components().next(), Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
                || name.to_string_lossy().contains(':')
                || name.to_string_lossy().ends_with([' ', '.'])
            {
                return Err(ErrorKind::InvalidInput.into());
            }
        }
        let directory = open_directory(parent)?;
        let selected = Self {
            directory,
            path: parent.canonicalize()?.join(name),
            batch: false,
        };
        selected.check()?;
        Ok(selected)
    }

    /// Use only for a trusted directory picker and an explicitly reviewed
    /// batch. A normal single-file selection never includes sibling rights.
    pub fn selected_for_batch(path: &Path) -> io::Result<Self> {
        batch_name(path.file_name().ok_or(ErrorKind::InvalidInput)?)?;
        let mut first = Self::selected(path)?;
        first.batch = true;
        Ok(first)
    }

    /// Create at most one of these at a time, after checking the reviewed
    /// list. Only the original anchor retains the directory permission.
    pub fn sibling(&self, name: &std::ffi::OsStr) -> io::Result<Self> {
        if !self.batch {
            return Err(ErrorKind::PermissionDenied.into());
        }
        batch_name(name)?;
        let selected = Self {
            directory: self.directory.try_clone()?,
            path: self.folder().join(name),
            batch: false,
        };
        selected.check()?;
        Ok(selected)
    }

    fn folder(&self) -> &Path {
        self.path.parent().expect("selected absolute file")
    }

    fn check_directory(&self) -> io::Result<()> {
        let current = open_directory(self.folder())?;
        #[cfg(unix)]
        let same = {
            use std::os::unix::fs::MetadataExt;
            let a = self.directory.metadata()?;
            let b = current.metadata()?;
            a.dev() == b.dev() && a.ino() == b.ino()
        };
        #[cfg(windows)]
        let same = super::same_file(&self.directory, &current)?;
        if !same {
            return Err(changed());
        }
        Ok(())
    }

    /// Recheck an existing picker decision without creating a file. A caller
    /// with its own no-clobber publisher must repeat this before publishing.
    pub fn check(&self) -> io::Result<()> {
        self.check_directory()?;
        FileStamp::verify(&self.path, None)
    }

    #[cfg(unix)]
    fn available(&self) -> io::Result<u128> {
        use std::mem::MaybeUninit;
        let mut stats = MaybeUninit::uninit();
        // SAFETY: this directory fd is live and fstatvfs initializes stats on success.
        let stats = unsafe {
            if libc::fstatvfs(self.directory.as_raw_fd(), stats.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            stats.assume_init()
        };
        Ok(u128::from(stats.f_bavail) * u128::from(stats.f_frsize))
    }

    #[cfg(windows)]
    fn available(&self) -> io::Result<u128> {
        use std::{os::windows::ffi::OsStrExt, ptr::null_mut};
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let path: Vec<_> = self.folder().as_os_str().encode_wide().chain([0]).collect();
        let mut available = 0;
        // SAFETY: directory is NUL-terminated. Only the caller's quota is requested.
        if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, null_mut(), null_mut()) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(available.into())
    }

    /// Non-consuming space and conflict check for an explicit wait/retry.
    pub fn check_space(&self, size: u64) -> io::Result<()> {
        self.check()?;
        if self.available()? < size.into() {
            return Err(ErrorKind::StorageFull.into());
        }
        Ok(())
    }

    pub fn stage(self, size: u64, expected_sha256: Option<[u8; 32]>) -> io::Result<PendingFile> {
        self.check_space(size)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".iris-").suffix(".part").rand_bytes(16);
        #[cfg(unix)]
        let mut file =
            builder.make_in(self.folder(), |path| open_at(&self.directory, path, true))?;
        #[cfg(windows)]
        let mut file = builder.tempfile_in(self.folder())?;
        // A replacement at the scratch path must never become our cleanup target.
        file.disable_cleanup(true);
        let pending = PendingFile {
            destination: self,
            file: Some(file),
            size,
            confirmed: 0,
            digest: Context::new(&SHA256),
            expected_sha256,
        };
        pending.check()?;
        Ok(pending)
    }
}

pub struct PendingFile {
    destination: NewFile,
    file: Option<NamedTempFile>,
    size: u64,
    confirmed: u64,
    digest: Context,
    expected_sha256: Option<[u8; 32]>,
}

fn verify_file(file: &NamedTempFile) -> io::Result<FileStamp> {
    let meta = file.as_file().metadata()?;
    let stamp = FileStamp::from_file(file.as_file(), &meta)?;
    FileStamp::verify(file.path(), Some(&stamp))?;
    Ok(stamp)
}

fn single_link(file: &File) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(file.metadata()?.nlink() == 1)
    }
    #[cfg(windows)]
    {
        Ok(windows_info(file)?.nNumberOfLinks == 1)
    }
}

#[cfg(windows)]
fn windows_info(
    file: &File,
) -> io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the open handle and caller-owned structure outlive the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

impl PendingFile {
    pub fn confirmed(&self) -> u64 {
        self.confirmed
    }

    /// Cheap preflight before each request. Resume and delivery also rehash the bytes.
    pub fn check(&self) -> io::Result<()> {
        self.destination.check()?;
        let file = self.file.as_ref().ok_or(ErrorKind::BrokenPipe)?;
        if !single_link(file.as_file())? {
            return Err(changed());
        }
        if verify_file(file)?.len() != self.confirmed {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    /// Advance only after syncing the entire chunk. A short write must not shift the next offset.
    pub fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.append_with(bytes, |file| {
            file.write_all(bytes).and_then(|()| file.sync_data())
        })
    }

    fn append_with(
        &mut self,
        bytes: &[u8],
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        self.check()?;
        let end = self
            .confirmed
            .checked_add(bytes.len() as u64)
            .filter(|&n| n <= self.size)
            .ok_or(ErrorKind::InvalidInput)?;
        let file = self
            .file
            .as_mut()
            .ok_or(ErrorKind::BrokenPipe)?
            .as_file_mut();
        file.seek(io::SeekFrom::Start(self.confirmed))?;
        if let Err(error) = write(file) {
            file.set_len(self.confirmed)?;
            return Err(error);
        }
        self.digest.update(bytes);
        self.confirmed = end;
        self.check()
    }

    pub fn verify_prefix(&mut self, allowed: impl FnMut() -> bool) -> io::Result<()> {
        self.verified(allowed).map(drop)
    }

    fn verified(&mut self, allowed: impl FnMut() -> bool) -> io::Result<([u8; 32], FileStamp)> {
        self.check()?;
        let file = self
            .file
            .as_mut()
            .ok_or(ErrorKind::BrokenPipe)?
            .as_file_mut();
        let (digest, before) = checkpoint::digest_prefix(file, self.confirmed, allowed)?;
        let actual = digest.finish();
        if actual.as_ref() != self.digest.clone().finish().as_ref() {
            return Err(ErrorKind::InvalidData.into());
        }
        self.check()?;
        let bytes = actual
            .as_ref()
            .try_into()
            .map_err(|_| ErrorKind::InvalidData)?;
        Ok((bytes, before))
    }

    /// Borrow a complete private input for a path-only local decoder. Never
    /// publishes or transfers ownership. Keep this stage alive until the
    /// decoder has joined. Recheck the grant, stage and stamp before opening.
    pub fn verified_input(
        &mut self,
        mut allowed: impl FnMut() -> bool,
    ) -> io::Result<(&Path, FileStamp)> {
        if self.confirmed != self.size {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let (hash, stamp) = self.verified(&mut allowed)?;
        if self
            .expected_sha256
            .is_some_and(|expected| hash != expected)
        {
            return Err(ErrorKind::InvalidData.into());
        }
        if !allowed() {
            return Err(ErrorKind::Interrupted.into());
        }
        self.check()?;
        let path = self.file.as_ref().ok_or(ErrorKind::BrokenPipe)?.path();
        FileStamp::verify(path, Some(&stamp))?;
        Ok((path, stamp))
    }

    /// A successful no-clobber move is the commit point. Never retry a completed save.
    pub fn publish(&mut self, mut allowed: impl FnMut() -> bool) -> io::Result<[u8; 32]> {
        if self.confirmed != self.size {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        self.file
            .as_ref()
            .ok_or(ErrorKind::BrokenPipe)?
            .as_file()
            .sync_all()?;
        let (hash, stamp) = self.verified(&mut allowed)?;
        if self
            .expected_sha256
            .is_some_and(|expected| hash != expected)
        {
            return Err(ErrorKind::InvalidData.into());
        }
        if !allowed() {
            return Err(ErrorKind::Interrupted.into());
        }
        self.check()?;
        FileStamp::verify(
            self.file.as_ref().ok_or(ErrorKind::BrokenPipe)?.path(),
            Some(&stamp),
        )?;
        if !allowed() {
            return Err(ErrorKind::Interrupted.into());
        }
        self.commit()?;
        Ok(hash)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn commit(&mut self) -> io::Result<()> {
        let dir = self.destination.directory.as_raw_fd();
        let from = leaf(self.file.as_ref().ok_or(ErrorKind::BrokenPipe)?.path())?;
        let to = leaf(&self.destination.path)?;
        // SAFETY: both leaf names and our pinned directory fd outlive the syscall.
        // Unsupported filesystems fail closed; never fall back to plain rename.
        let result = unsafe {
            #[cfg(target_os = "macos")]
            {
                libc::renameatx_np(dir, from.as_ptr(), dir, to.as_ptr(), libc::RENAME_EXCL)
            }
            #[cfg(target_os = "linux")]
            {
                libc::renameat2(dir, from.as_ptr(), dir, to.as_ptr(), libc::RENAME_NOREPLACE)
            }
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        self.file = None;
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn commit(&mut self) -> io::Result<()> {
        let file = self.file.take().ok_or(ErrorKind::BrokenPipe)?;
        if let Err(error) = file.persist_noclobber(&self.destination.path) {
            self.file = Some(error.file);
            return Err(error.error);
        }
        Ok(())
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(file) = &self.file {
            // A renamed directory is still ours. Do not follow its replacement
            // or clean up an unrelated object at a reused staging name.
            use std::os::unix::fs::MetadataExt;
            let dir = &self.destination.directory;
            if let Ok(current) = open_at(dir, file.path(), false)
                && let (Ok(a), Ok(b)) = (file.as_file().metadata(), current.metadata())
                && a.dev() == b.dev()
                && a.ino() == b.ino()
                && let Ok(name) = leaf(file.path())
            {
                // SAFETY: the parent fd and verified relative name are live.
                unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
            }
        }
        #[cfg(windows)]
        if let Some(file) = &mut self.file
            && self.destination.check_directory().is_ok()
            && verify_file(file).is_ok()
        {
            file.disable_cleanup(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn content_hash_is_the_unframed_sha256_and_not_a_receipt_key() {
        assert_eq!(
            crate::text::hex_encode(&content_sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_ne!(content_sha256(b"abc"), checkpoint_digest(&[b"abc"]));
    }

    #[test]
    fn batch_targets_are_new_single_leaves_and_never_transfer_the_grant() {
        let root = tempdir().unwrap();
        let path = root.path().join("first.jpg");
        let single = NewFile::selected(&path).unwrap();
        assert!(single.sibling("other.jpg".as_ref()).is_err());
        let first = NewFile::selected_for_batch(&path).unwrap();
        for name in [
            "", ".", "..", "/x", "c:x", "..\\x", "a/./b", "x/", "n.", "x\0", "x\n",
        ] {
            assert!(first.sibling(name.as_ref()).is_err());
        }
        let other = first.sibling("other.jpg".as_ref()).unwrap();
        assert!(other.sibling("third.jpg".as_ref()).is_err());
        other.stage(0, None).unwrap().publish(|| true).unwrap();
        assert!(first.sibling("other.jpg".as_ref()).is_err());
        assert!(!path.exists());
        first.stage(0, None).unwrap().publish(|| true).unwrap();
        assert_eq!(root.path().read_dir().unwrap().count(), 2);
    }

    #[test]
    fn out_of_space_does_not_advance_or_publish_a_partial_chunk() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let target = NewFile::selected(&path).unwrap();
        assert_eq!(
            target.stage(u64::MAX, None).err().unwrap().kind(),
            ErrorKind::StorageFull
        );
        assert_eq!(root.path().read_dir().unwrap().count(), 0);

        let mut stage = NewFile::selected(&path).unwrap().stage(4, None).unwrap();
        stage.append(b"ab").unwrap();
        let error = stage
            .append_with(b"cd", |file| {
                file.write_all(b"c")?;
                Err(ErrorKind::StorageFull.into())
            })
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::StorageFull);
        assert_eq!(stage.confirmed(), 2);
        stage.verify_prefix(|| true).unwrap();
        assert_eq!(
            stage.publish(|| true).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
        assert!(!path.exists());
        stage.append(b"cd").unwrap();
        stage.publish(|| true).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"abcd");
    }

    #[test]
    fn changed_content_or_lost_permission_cannot_be_published() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let mut stage = NewFile::selected(&path).unwrap().stage(3, None).unwrap();
        stage.append(b"one").unwrap();
        assert_eq!(
            stage.append(b"!").unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            stage.publish(|| false).unwrap_err().kind(),
            ErrorKind::Interrupted
        );
        let scratch = stage.file.as_ref().unwrap().path().to_owned();
        fs::write(&scratch, b"two").unwrap();
        assert_eq!(
            stage.verify_prefix(|| true).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        assert_eq!(
            stage.publish(|| true).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        assert!(!path.exists());
        drop(stage);
        assert!(!scratch.exists());
    }

    #[test]
    fn incorrect_promised_hash_and_replaced_scratch_never_overwrite_or_delete() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let mut stage = NewFile::selected(&path)
            .unwrap()
            .stage(2, Some([0; 32]))
            .unwrap();
        stage.append(b"ab").unwrap();
        assert_eq!(
            stage.publish(|| true).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        assert_eq!(
            stage.verified_input(|| true).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        let scratch = stage.file.as_ref().unwrap().path().to_owned();
        fs::rename(&scratch, root.path().join("moved")).unwrap();
        fs::write(&scratch, b"mine").unwrap();
        assert!(stage.publish(|| true).is_err());
        drop(stage);
        assert_eq!(fs::read(scratch).unwrap(), b"mine");
        assert!(!path.exists());
    }

    #[test]
    fn a_private_input_never_publishes_or_accepts_late_withdrawal_or_replacement() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let mut stage = NewFile::selected(&path).unwrap().stage(2, None).unwrap();
        stage.append(b"a").unwrap();
        assert_eq!(
            stage.verified_input(|| true).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
        stage.append(b"b").unwrap();
        let mut allowed = true;
        assert_eq!(
            stage
                .verified_input(|| std::mem::take(&mut allowed))
                .unwrap_err()
                .kind(),
            ErrorKind::Interrupted
        );
        let (scratch, stamp) = stage.verified_input(|| true).unwrap();
        let scratch = scratch.to_owned();
        assert_ne!(path, scratch);
        assert_eq!(fs::read(&scratch).unwrap(), b"ab");
        FileStamp::verify(&scratch, Some(&stamp)).unwrap();
        fs::rename(&scratch, root.path().join("moved")).unwrap();
        fs::write(&scratch, b"ab").unwrap();
        assert!(stage.verified_input(|| true).is_err());
        drop(stage);
        assert_eq!(fs::read(scratch).unwrap(), b"ab");
        assert!(!path.exists());
    }

    #[test]
    fn revocation_during_the_last_checks_stops_publication() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let mut stage = NewFile::selected(&path).unwrap().stage(0, None).unwrap();
        let mut grant = true;
        let error = stage.publish(|| std::mem::take(&mut grant)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Interrupted);
        drop(stage);
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn competing_destination_wins_even_during_final_authorization() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let mut stage = NewFile::selected(&path).unwrap().stage(0, None).unwrap();
        assert!(NewFile::selected(Path::new("relative")).is_err());
        let error = stage
            .publish(|| {
                fs::write(&path, b"keep").unwrap();
                true
            })
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert!(NewFile::selected(&path).is_err());
        drop(stage);
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        assert_eq!(root.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn the_commit_operation_itself_never_replaces_a_late_writer() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let mut stage = NewFile::selected(&path).unwrap().stage(0, None).unwrap();
        stage.check().unwrap();
        fs::write(&path, b"competitor").unwrap();
        assert!(stage.commit().is_err());
        drop(stage);
        assert_eq!(fs::read(&path).unwrap(), b"competitor");
        assert_eq!(root.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn a_new_alias_never_receives_the_next_block() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let mut stage = NewFile::selected(&path).unwrap().stage(3, None).unwrap();
        let alias = root.path().join("alias");
        fs::hard_link(stage.file.as_ref().unwrap().path(), &alias).unwrap();
        assert!(stage.append(b"abc").is_err());
        drop(stage);
        assert_eq!(fs::metadata(&alias).unwrap().len(), 0);
        assert_eq!(root.path().read_dir().unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn directory_replacement_and_dangling_links_are_conflicts() {
        use std::os::unix::fs::symlink;
        let root = tempdir().unwrap();
        let folder = root.path().join("selected");
        let path = folder.join("save");
        fs::create_dir(&folder).unwrap();
        let anchor = NewFile::selected_for_batch(&path).unwrap();
        let mut stage = NewFile::selected(&path).unwrap().stage(0, None).unwrap();
        fs::rename(&folder, root.path().join("old")).unwrap();
        fs::create_dir(&folder).unwrap();
        assert!(anchor.sibling("other".as_ref()).is_err());
        assert!(stage.verified_input(|| true).is_err());
        assert!(stage.publish(|| true).is_err());
        drop(stage);
        assert_eq!(folder.read_dir().unwrap().count(), 0);
        assert_eq!(root.path().join("old").read_dir().unwrap().count(), 0);
        symlink("missing", &path).unwrap();
        assert!(NewFile::selected(&path).is_err());
        assert!(path.is_symlink());
    }
}
