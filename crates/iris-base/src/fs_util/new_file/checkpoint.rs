//! A stored receipt identifies a staging file. It is never a path grant.
//! Reopening requires a fresh, single-file picker result, matching directory
//! and file identities, exclusive access, and a rehash of the actual prefix.
use super::*;
use serde::{Deserialize, Serialize};

/// Frame every field independently. A receipt and its lookup key need not
/// contain local paths, remote locators or the server's actual validator.
pub fn checkpoint_digest(parts: &[&[u8]]) -> [u8; 32] {
    let mut context = Context::new(&SHA256);
    for part in parts {
        context.update(&(part.len() as u64).to_be_bytes());
        context.update(part);
    }
    let mut bytes = [0; 32];
    bytes.copy_from_slice(context.finish().as_ref());
    bytes
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileCheckpoint {
    target: [u8; 32],
    binding: [u8; 32],
    directory: (u64, u64),
    leaf: String,
    object: (u64, u64),
    size: u64,
    confirmed: u64,
    sha256: [u8; 32],
    #[serde(deserialize_with = "Option::deserialize")]
    expected: Option<[u8; 32]>,
}

impl FileCheckpoint {
    pub fn confirmed(&self) -> u64 {
        self.confirmed
    }

    pub fn matches(&self, target: &NewFile, binding: [u8; 32], size: u64) -> bool {
        !target.batch
            && self.target == target.checkpoint_key()
            && self.binding == binding
            && self.size == size
            && (1..size).contains(&self.confirmed)
            && valid_scratch_name(&self.leaf)
    }
}

fn valid_scratch_name(name: &str) -> bool {
    name.strip_prefix(".iris-")
        .and_then(|s| s.strip_suffix(".part"))
        .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

pub(super) fn digest_prefix(
    file: &mut File,
    length: u64,
    mut allowed: impl FnMut() -> bool,
) -> io::Result<(Context, FileStamp)> {
    let before = FileStamp::from_file(file, &file.metadata()?)?;
    if before.len() != length {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut digest = Context::new(&SHA256);
    let mut scratch = [0; 64 * 1024];
    file.rewind()?;
    let mut remaining = length;
    while remaining > 0 {
        if !allowed() {
            return Err(ErrorKind::Interrupted.into());
        }
        let n = remaining.min(scratch.len() as u64) as usize;
        file.read_exact(&mut scratch[..n])?;
        digest.update(&scratch[..n]);
        remaining -= n as u64;
    }
    if FileStamp::from_file(file, &file.metadata()?)? != before {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok((digest, before))
}

impl NewFile {
    pub fn checkpoint_key(&self) -> [u8; 32] {
        checkpoint_digest(&[
            b"iris-new-file-v1",
            self.path.as_os_str().as_encoded_bytes(),
        ])
    }

    /// Recheck both picker decisions, then compare the open directory
    /// handles. Two saves to different directories cannot alias a new leaf
    /// through a second spelling of the same parent or a case-folded name.
    pub fn different_directory(&self, other: &Self) -> io::Result<bool> {
        self.check()?;
        other.check()?;
        Ok(self.directory_id()? != other.directory_id()?)
    }

    fn directory_id(&self) -> io::Result<(u64, u64)> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = self.directory.metadata()?;
            Ok((meta.dev(), meta.ino()))
        }
        #[cfg(windows)]
        {
            let meta = windows_info(&self.directory)?;
            Ok((
                u64::from(meta.dwVolumeSerialNumber),
                (u64::from(meta.nFileIndexHigh) << 32) | u64::from(meta.nFileIndexLow),
            ))
        }
    }

    fn open_retained(&self, path: &Path) -> io::Result<File> {
        #[cfg(unix)]
        {
            let name = leaf(path)?;
            // SAFETY: both the pinned directory and checked leaf outlive openat.
            // Never create, truncate, or follow a replacement while checking it.
            let fd = unsafe {
                libc::openat(
                    self.directory.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: openat returned a newly owned descriptor.
            Ok(unsafe { File::from_raw_fd(fd) })
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
        }
    }

    /// The caller must reacquire its own authorization and then claim the
    /// corresponding profile record before appending or committing any bytes.
    pub fn reopen(
        self,
        receipt: &FileCheckpoint,
        binding: [u8; 32],
        size: u64,
        mut allowed: impl FnMut() -> bool,
    ) -> io::Result<PendingFile> {
        if !receipt.matches(&self, binding, size) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let locked = self.lock_checkpoint(receipt, true, &mut allowed)?;
        self.open_checked(receipt, locked, allowed)
    }

    /// A separate local discard decision needs no renewed network grant. It
    /// never gives its caller a writable file and never follows a replacement.
    pub fn discard_checkpoint(
        self,
        receipt: &FileCheckpoint,
        mut allowed: impl FnMut() -> bool,
    ) -> io::Result<()> {
        self.prepare_discard(receipt, &mut allowed)?
            .discard(allowed)
    }

    /// Hold the exact retained object while its owner checks the selected
    /// profile and receipt revision. Dropping the probe only unlocks it.
    pub fn prepare_discard<'a>(
        self,
        receipt: &'a FileCheckpoint,
        allowed: impl FnMut() -> bool,
    ) -> io::Result<DiscardProbe<'a>> {
        if !receipt.matches(&self, receipt.binding, receipt.size) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let locked = match self.lock_checkpoint(receipt, false, allowed) {
            Ok(file) => Some(file),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Ok(DiscardProbe {
            target: self,
            receipt,
            locked,
        })
    }

    fn lock_checkpoint(
        &self,
        receipt: &FileCheckpoint,
        check_space: bool,
        mut allowed: impl FnMut() -> bool,
    ) -> io::Result<(File, FileStamp)> {
        if !allowed() {
            return Err(ErrorKind::Interrupted.into());
        }
        self.check()?;
        if self.directory_id()? != receipt.directory {
            return Err(changed());
        }
        let path = self.folder().join(&receipt.leaf);
        let stamp = FileStamp::read(&path)?.ok_or(ErrorKind::NotFound)?;
        if stamp.object_id() != Some(receipt.object) || stamp.len() != receipt.confirmed {
            return Err(changed());
        }
        let file = self.open_retained(&path)?;
        if is_symlink_or_reparse(&file.metadata()?)
            || !single_link(&file)?
            || FileStamp::from_file(&file, &file.metadata()?)? != stamp
        {
            return Err(changed());
        }
        file.try_lock().map_err(|_| ErrorKind::WouldBlock)?;
        if check_space && self.available()? < (receipt.size - receipt.confirmed).into() {
            return Err(ErrorKind::StorageFull.into());
        }
        Ok((file, stamp))
    }

    fn open_checked(
        self,
        receipt: &FileCheckpoint,
        (mut file, stamp): (File, FileStamp),
        mut allowed: impl FnMut() -> bool,
    ) -> io::Result<PendingFile> {
        let path = self.folder().join(&receipt.leaf);
        let (digest, current) = digest_prefix(&mut file, receipt.confirmed, &mut allowed)?;
        if current != stamp || digest.clone().finish().as_ref() != receipt.sha256 {
            return Err(ErrorKind::InvalidData.into());
        }
        self.check()?;
        FileStamp::verify(&path, Some(&current))?;
        if !single_link(&file)? || !allowed() {
            return Err(ErrorKind::Interrupted.into());
        }
        // Only take cleanup responsibility after the last verification. A
        // failed or cancelled probe must never delete an unverified object.
        let mut temp_path = tempfile::TempPath::try_from_path(path)?;
        temp_path.disable_cleanup(true);
        Ok(PendingFile {
            destination: self,
            file: Some(NamedTempFile::from_parts(file, temp_path)),
            size: receipt.size,
            confirmed: receipt.confirmed,
            digest,
            expected_sha256: receipt.expected,
        })
    }
}

/// A local discard never grants access to a reader or a writable stage.
pub struct DiscardProbe<'a> {
    target: NewFile,
    receipt: &'a FileCheckpoint,
    locked: Option<(File, FileStamp)>,
}

impl DiscardProbe<'_> {
    /// Only after the owning profile confirms this is still the reviewed
    /// receipt. Recheck identity and hash the prefix under the same lock.
    pub fn discard(self, mut allowed: impl FnMut() -> bool) -> io::Result<()> {
        if !allowed() {
            return Err(ErrorKind::Interrupted.into());
        }
        self.target.check()?;
        if self.target.directory_id()? != self.receipt.directory {
            return Err(changed());
        }
        let path = self.target.folder().join(&self.receipt.leaf);
        if let Some(locked) = self.locked {
            drop(self.target.open_checked(self.receipt, locked, allowed)?);
        }
        FileStamp::verify(&path, None)
    }
}

impl PendingFile {
    /// The digest comes from the actual synced bytes, compared against the
    /// running digest before any durable record can be published.
    pub fn checkpoint(
        &mut self,
        binding: [u8; 32],
        mut allowed: impl FnMut() -> bool,
    ) -> io::Result<FileCheckpoint> {
        if self.destination.batch || !(1..self.size).contains(&self.confirmed) || !allowed() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let (sha256, stamp) = self.verified(&mut allowed)?;
        let file = self.file.as_ref().ok_or(ErrorKind::BrokenPipe)?;
        let leaf = file
            .path()
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| valid_scratch_name(s))
            .ok_or(ErrorKind::InvalidData)?;
        if !allowed() {
            return Err(ErrorKind::Interrupted.into());
        }
        Ok(FileCheckpoint {
            target: self.destination.checkpoint_key(),
            binding,
            directory: self.destination.directory_id()?,
            leaf: leaf.to_owned(),
            object: stamp.object_id().ok_or(ErrorKind::Unsupported)?,
            size: self.size,
            confirmed: self.confirmed,
            sha256,
            expected: self.expected_sha256,
        })
    }

    /// Use only after the corresponding receipt has committed, or to leave
    /// an unclaimed, previously retained receipt intact.
    pub fn leave_checkpoint(mut self) {
        self.file = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    const BINDING: [u8; 32] = [17; 32];

    fn retain(path: &Path) -> FileCheckpoint {
        let mut stage = NewFile::selected(path).unwrap().stage(6, None).unwrap();
        assert!(stage.checkpoint(BINDING, || true).is_err());
        stage.append(b"abc").unwrap();
        let receipt = stage.checkpoint(BINDING, || true).unwrap();
        stage.leave_checkpoint();
        assert!(!path.exists());
        receipt
    }

    #[test]
    fn only_the_exact_picker_and_binding_can_reopen_once_and_finish() {
        let folder = tempdir().unwrap();
        let path = folder.path().join("selected");
        let receipt = retain(&path);
        let select = || NewFile::selected(&path).unwrap();
        for (target, binding, size) in [
            (
                NewFile::selected(&folder.path().join("neighbor")).unwrap(),
                BINDING,
                6,
            ),
            (NewFile::selected_for_batch(&path).unwrap(), BINDING, 6),
            (select(), [0; 32], 6),
            (select(), BINDING, 5),
        ] {
            assert!(target.reopen(&receipt, binding, size, || true).is_err());
        }
        let mut allowed = true;
        assert!(
            select()
                .reopen(&receipt, BINDING, 6, || std::mem::take(&mut allowed))
                .is_err()
        );
        let mut reopened = select().reopen(&receipt, BINDING, 6, || true).unwrap();
        assert_eq!(reopened.confirmed(), 3);
        assert!(select().reopen(&receipt, BINDING, 6, || true).is_err());
        assert!(select().discard_checkpoint(&receipt, || true).is_err());
        reopened.append(b"def").unwrap();
        reopened.publish(|| true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"abcdef");
        assert!(NewFile::selected(&path).is_err());
        assert_eq!(folder.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn altered_content_renamed_replacements_and_forged_names_are_not_cleanup_targets() {
        let folder = tempdir().unwrap();
        let path = folder.path().join("output");
        let mut receipt = retain(&path);
        let scratch = folder.path().join(&receipt.leaf);
        let select = || NewFile::selected(&path).unwrap();
        fs::write(&scratch, b"bad").unwrap();
        assert!(select().reopen(&receipt, BINDING, 6, || true).is_err());
        assert!(select().discard_checkpoint(&receipt, || true).is_err());
        assert_eq!(fs::read(&scratch).unwrap(), b"bad");
        fs::rename(&scratch, folder.path().join("moved")).unwrap();
        fs::write(&scratch, b"abc").unwrap();
        assert!(select().reopen(&receipt, BINDING, 6, || true).is_err());
        assert!(select().discard_checkpoint(&receipt, || true).is_err());
        for invalid in [
            "../x",
            ".iris-0123456789abcdef.part/..",
            "own",
            ".iris-0123456789abcdef:stream.part",
        ] {
            invalid.clone_into(&mut receipt.leaf);
            assert!(!receipt.matches(&select(), BINDING, 6));
        }
        assert_eq!(fs::read(&scratch).unwrap(), b"abc");
        assert!(!path.exists());
    }

    #[test]
    fn hard_links_and_new_destinations_block_a_retained_stage() {
        let folder = tempdir().unwrap();
        let path = folder.path().join("chosen");
        let receipt = retain(&path);
        let scratch = folder.path().join(&receipt.leaf);
        let alias = folder.path().join("alias");
        fs::hard_link(&scratch, &alias).unwrap();
        let select = || NewFile::selected(&path).unwrap();
        assert!(select().reopen(&receipt, BINDING, 6, || true).is_err());
        assert!(select().discard_checkpoint(&receipt, || true).is_err());
        fs::remove_file(&alias).unwrap();
        let chosen = select();
        fs::write(&path, b"user").unwrap();
        assert!(chosen.reopen(&receipt, BINDING, 6, || true).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"user");
        assert_eq!(fs::read(scratch).unwrap(), b"abc");
    }

    #[test]
    fn a_deferred_discard_only_locks_and_rechecks_after_the_owner_responds() {
        let folder = tempdir().unwrap();
        let path = folder.path().join("selected");
        let receipt = retain(&path);
        let select = || NewFile::selected(&path).unwrap();
        let probe = select().prepare_discard(&receipt, || true).unwrap();
        assert!(select().reopen(&receipt, BINDING, 6, || true).is_err());
        drop(probe);
        let probe = select().prepare_discard(&receipt, || true).unwrap();
        assert!(probe.discard(|| false).is_err());
        let probe = select().prepare_discard(&receipt, || true).unwrap();
        fs::write(&path, b"keep").unwrap();
        assert!(probe.discard(|| true).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        assert_eq!(folder.path().read_dir().unwrap().count(), 2);
    }

    #[test]
    fn only_an_explicit_discard_removes_the_verified_retained_file() {
        let folder = tempdir().unwrap();
        let path = folder.path().join("selected");
        let receipt = retain(&path);
        let select = || NewFile::selected(&path).unwrap();
        assert!(select().discard_checkpoint(&receipt, || false).is_err());
        assert_eq!(folder.path().read_dir().unwrap().count(), 1);
        select().discard_checkpoint(&receipt, || true).unwrap();
        assert_eq!(folder.path().read_dir().unwrap().count(), 0);
    }
}
