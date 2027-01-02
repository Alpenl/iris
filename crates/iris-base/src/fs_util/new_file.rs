//! Host-selected new files. Keep the directory and staged object open across interruptions.
use super::{FileStamp, has_single_link, hold_directory, same_directory};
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
    fs::File,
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
pub(super) fn open_at_flags(directory: &File, path: &Path, extra: libc::c_int) -> io::Result<File> {
    let name = leaf(path)?;
    // SAFETY: the directory and single component are live, and the returned fd has one owner.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_CLOEXEC | libc::O_NOFOLLOW | extra,
            0o600_u32,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh, valid descriptor which we own.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(unix)]
fn open_at(directory: &File, path: &Path, create: bool) -> io::Result<File> {
    let flags = if create {
        libc::O_CREAT | libc::O_EXCL | libc::O_RDWR
    } else {
        libc::O_RDONLY | libc::O_NONBLOCK
    };
    open_at_flags(directory, path, flags)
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
        let directory = hold_directory(parent)?;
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
        let current = hold_directory(self.folder())?;
        if !same_directory(&self.directory, &current)? {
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
            file: Some(file),
            destination: self,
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
    // Drop `file` before `destination` so Windows keeps `destination`'s
    // `hold_directory` handle alive while `NamedTempFile` cleans up the path.
    file: Option<NamedTempFile>,
    destination: NewFile,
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

impl PendingFile {
    fn file(&self) -> io::Result<&NamedTempFile> {
        self.file.as_ref().ok_or(ErrorKind::BrokenPipe.into())
    }

    fn file_mut(&mut self) -> io::Result<&mut NamedTempFile> {
        self.file.as_mut().ok_or(ErrorKind::BrokenPipe.into())
    }

    pub fn confirmed(&self) -> u64 {
        self.confirmed
    }

    /// Cheap preflight before each request. Resume and delivery also rehash the bytes.
    pub fn check(&self) -> io::Result<()> {
        self.destination.check()?;
        let file = self.file()?;
        if !has_single_link(file.as_file())? {
            return Err(changed());
        }
        if verify_file(file)?.len() != self.confirmed {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    /// Advance only after syncing the entire chunk. A short write must not shift the next offset.
    pub fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.append_with(bytes, |f| f.write_all(bytes).and_then(|()| f.sync_data()))
    }

    fn append_with(
        &mut self,
        bytes: &[u8],
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        self.check()?;
        let confirmed = self.confirmed;
        let end = confirmed
            .checked_add(bytes.len() as u64)
            .filter(|&n| n <= self.size)
            .ok_or(ErrorKind::InvalidInput)?;
        let file = self.file_mut()?.as_file_mut();
        file.seek(io::SeekFrom::Start(confirmed))?;
        if let Err(error) = write(file) {
            file.set_len(confirmed)?;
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
        let confirmed = self.confirmed;
        let file = self.file_mut()?.as_file_mut();
        let (digest, before) = checkpoint::digest_prefix(file, confirmed, allowed)?;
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

    fn verify_complete(
        &mut self,
        sync: bool,
        allowed: &mut impl FnMut() -> bool,
    ) -> io::Result<([u8; 32], FileStamp)> {
        if self.confirmed != self.size {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        if sync {
            self.file()?.as_file().sync_all()?;
        }
        let (hash, stamp) = self.verified(&mut *allowed)?;
        if self.expected_sha256.is_some_and(|e| hash != e) {
            return Err(ErrorKind::InvalidData.into());
        }
        if !allowed() {
            return Err(ErrorKind::Interrupted.into());
        }
        self.check()?;
        FileStamp::verify(self.file()?.path(), Some(&stamp))?;
        Ok((hash, stamp))
    }

    /// Borrow a complete private input for a path-only local decoder. Never
    /// publishes or transfers ownership. Keep this stage alive until the
    /// decoder has joined. Recheck the grant, stage and stamp before opening.
    pub fn verified_input(
        &mut self,
        mut allowed: impl FnMut() -> bool,
    ) -> io::Result<(&Path, FileStamp)> {
        let (_, stamp) = self.verify_complete(false, &mut allowed)?;
        Ok((self.file()?.path(), stamp))
    }

    /// A successful no-clobber move is the commit point. Never retry a completed save.
    pub fn publish(&mut self, mut allowed: impl FnMut() -> bool) -> io::Result<[u8; 32]> {
        let (hash, _) = self.verify_complete(true, &mut allowed)?;
        if !allowed() {
            return Err(ErrorKind::Interrupted.into());
        }
        self.commit()?;
        Ok(hash)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn commit(&mut self) -> io::Result<()> {
        let dir = self.destination.directory.as_raw_fd();
        let from = leaf(self.file()?.path())?;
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
            let dir = &self.destination.directory;
            if let Ok(current) = open_at(dir, file.path(), false)
                && same_directory(file.as_file(), &current).unwrap_or(false)
                && let Ok(name) = leaf(file.path())
            {
                // SAFETY: the parent fd and verified relative name are live.
                unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
            }
        }
        #[cfg(windows)]
        if let Some(mut file) = self.file.take()
            && self.destination.check_directory().is_ok()
            && verify_file(&file).is_ok()
        {
            file.disable_cleanup(false);
            // Delete the staging file while `self.destination` still holds the directory.
            drop(file);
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
        assert!(
            NewFile::selected(&path)
                .unwrap()
                .sibling("other.jpg".as_ref())
                .is_err()
        );
        let first = NewFile::selected_for_batch(&path).unwrap();
        for name in [
            "", ".", "..", "/x", "c:x", "..\\x", "a/./b", "x/", "n.", "x\0", "x\n",
        ] {
            assert!(first.sibling(name.as_ref()).is_err());
        }
        let other = first.sibling("other.jpg".as_ref()).unwrap();
        assert!(other.sibling("third.jpg".as_ref()).is_err());
        other.stage(0, None).unwrap().publish(|| true).unwrap();
        assert!(first.sibling("other.jpg".as_ref()).is_err() && !path.exists());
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
        assert_eq!(
            (error.kind(), stage.confirmed()),
            (ErrorKind::StorageFull, 2)
        );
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
        assert!(path != scratch && fs::read(&scratch).unwrap() == b"ab");
        FileStamp::verify(&scratch, Some(&stamp)).unwrap();
        fs::rename(&scratch, root.path().join("moved")).unwrap();
        fs::write(&scratch, b"ab").unwrap();
        assert!(stage.verified_input(|| true).is_err());
        drop(stage);
        assert!(fs::read(scratch).unwrap() == b"ab" && !path.exists());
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
