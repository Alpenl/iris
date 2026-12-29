//! The parent is supplied by the desktop or importer. Never consult the old
//! application's environment, home directory, portable folder or IPC locks.
use crate::ProfileMode;
use iris_base::fs_util::{self, FileStamp};
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    fs::{self, File},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

pub(crate) const LEGACY_SETTINGS: &str = "settings.conf";
pub(crate) const LEGACY_LOCKS: [&str; 2] = [".iris-instance.lock", ".iris-profile-restore.lock"];
pub(crate) const LEGACY_JOURNALS: [&str; 2] = [".iris-profile-restore", ".iris-portable-import"];

const ID_FILE: &str = "profile.id";
const LOCK_FILE: &str = "profile.lock";
const STANDARD: &str = "iris-next";
const PORTABLE: &str = "iris-next-portable";

#[derive(Clone, Copy, Eq, PartialEq)]
enum OpenMode {
    CreateOrOpen,
    Create,
    Existing,
}

/// One exclusive owner per root. A session is deliberately not persisted.
/// The lock and immutable identity are pinned across atomic data replacements.
pub struct Profile {
    root: PathBuf,
    id: u64,
    session: u64,
    _lock: ProfileLock,
    lock_stamp: FileStamp,
    identity_stamp: FileStamp,
    publishing: Mutex<()>,
}

/// Own an acquired profile, import or database lock through validation and use.
/// On Unix a concurrent fork can hold a duplicate until exec. Closing our file
/// alone would leave that duplicate owning the lock after the guard drops.
pub(crate) struct ProfileLock(pub(crate) File);

impl Drop for ProfileLock {
    fn drop(&mut self) {
        // Closing the file still provides the OS fallback if unlock fails.
        let _ = self.0.unlock();
    }
}

pub(crate) fn next_session() -> io::Result<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| io::Error::other("session sequence exhausted"))
}

fn new_id() -> io::Result<u64> {
    let mut bytes = [0; 8];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| io::Error::other("profile identity unavailable"))?;
    // Keep the identifier representable as a positive SQLite INTEGER.
    Ok((u64::from_le_bytes(bytes) & i64::MAX as u64).max(1))
}

fn validate_directory(path: &Path, private: bool) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || fs_util::is_symlink_or_reparse(&meta) {
        return Err(ErrorKind::InvalidInput.into());
    }
    if private {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o777 != 0o700 {
                return Err(ErrorKind::PermissionDenied.into());
            }
        }
        if path.canonicalize()? != path {
            return Err(ErrorKind::InvalidInput.into());
        }
    }
    Ok(())
}

fn private_directory(path: &Path) -> io::Result<bool> {
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let created = match builder.create(path) {
        Ok(()) => true,
        Err(err) if err.kind() == ErrorKind::AlreadyExists => false,
        Err(err) => return Err(err),
    };
    validate_directory(path, true)?;
    Ok(created)
}

#[cfg(windows)]
fn multiple_links(path: &Path) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let file = fs_util::open_regular_file(path)?.ok_or(ErrorKind::NotFound)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the no-follow file handle remains open and info is a writable
    // instance of the structure required by this API.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks != 1)
}

pub(crate) fn single_file(path: &Path) -> io::Result<Option<fs::Metadata>> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !meta.is_file() || fs_util::is_symlink_or_reparse(&meta) {
        return Err(ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(ErrorKind::InvalidInput.into());
        }
    }
    #[cfg(windows)]
    if multiple_links(path)? {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(Some(meta))
}

fn validate_file(path: &Path) -> io::Result<()> {
    if single_file(path)?.is_some_and(|meta| meta.permissions().readonly()) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

// Inspect names only. Never read legacy contents or acquire its locks.
fn reject_legacy_files(path: &Path) -> io::Result<()> {
    for marker in [LEGACY_SETTINGS, "iris.lock", "startup-health.json"]
        .into_iter()
        .chain(LEGACY_LOCKS)
        .chain(LEGACY_JOURNALS)
    {
        match path.join(marker).symlink_metadata() {
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err),
            Ok(_) => return Err(ErrorKind::InvalidInput.into()),
        }
    }
    Ok(())
}

fn read_id(path: &Path) -> io::Result<(u64, FileStamp)> {
    validate_file(path)?;
    let (text, stamp) =
        fs_util::read_stamped_utf8_bounded(path, 64)?.ok_or(ErrorKind::InvalidData)?;
    let id = text
        .strip_prefix("iris-next-v1\n")
        .and_then(|s| s.strip_suffix('\n'))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|id| (1..=i64::MAX as u64).contains(id))
        .filter(|id| text == format!("iris-next-v1\n{id}\n"))
        .ok_or(ErrorKind::InvalidData)?;
    Ok((id, stamp))
}

impl Profile {
    pub fn open(parent: &Path, mode: ProfileMode) -> io::Result<Self> {
        Self::open_in(parent, mode, false, OpenMode::CreateOrOpen)
    }

    /// Explicit portable selection. No discovery or fallback if this volume fails.
    pub fn open_portable(parent: &Path, mode: ProfileMode) -> io::Result<Self> {
        Self::open_in(parent, mode, true, OpenMode::CreateOrOpen)
    }

    /// Only initialize a fresh root. A partial or existing profile must
    /// never be repaired, reset or adopted by a repeated initialization.
    pub fn create(parent: &Path, mode: ProfileMode, portable: bool) -> io::Result<Self> {
        Self::open_in(parent, mode, portable, OpenMode::Create)
    }

    /// Opening a selected profile cannot create a new root, identity or
    /// lock. Missing data and interrupted initialization require recovery.
    pub fn reopen(parent: &Path, mode: ProfileMode, portable: bool) -> io::Result<Self> {
        Self::open_in(parent, mode, portable, OpenMode::Existing)
    }

    fn selected_root(parent: &Path, portable: bool) -> io::Result<PathBuf> {
        if !parent.is_absolute() {
            return Err(ErrorKind::InvalidInput.into());
        }
        validate_directory(parent, false)?;
        let parent = parent.canonicalize()?;
        if parent.ancestors().any(|ancestor| {
            let named = |path: &Path, name: &str| {
                path.file_name()
                    .is_some_and(|part| part.eq_ignore_ascii_case(std::ffi::OsStr::new(name)))
            };
            ["portable_data", STANDARD, PORTABLE]
                .iter()
                .any(|name| named(ancestor, name))
                || (named(ancestor, "iris")
                    && (ancestor == parent
                        || ancestor.parent().is_some_and(|base| {
                            ["Application Support", ".config", "Roaming", "Local"]
                                .iter()
                                .any(|name| named(base, name))
                        })))
        }) {
            return Err(ErrorKind::InvalidInput.into());
        }
        reject_legacy_files(&parent)?;
        Ok(parent.join(if portable { PORTABLE } else { STANDARD }))
    }

    /// Resolve an already occupied normal selection after a busy reopen.
    /// No root, identity or lock may be created. An unrelated database
    /// busy error is insufficient to grant an instance handoff.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn occupied(parent: &Path, portable: bool) -> io::Result<(PathBuf, u64)> {
        let root = Self::selected_root(parent, portable)?;
        validate_directory(&root, true)?;
        reject_legacy_files(&root)?;
        let identity = root.join(ID_FILE);
        let (id, stamp) = read_id(&identity)?;
        let name = root.join(LOCK_FILE);
        validate_file(&name)?;
        let lock = fs_util::open_regular_file(&name)?.ok_or(ErrorKind::NotFound)?;
        let original = FileStamp::from_file(&lock, &lock.metadata()?)?;
        match lock.try_lock() {
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(error)) => return Err(error),
            Ok(()) => {
                lock.unlock()?;
                return Err(ErrorKind::NotConnected.into());
            }
        }
        FileStamp::verify(&name, Some(&original))?;
        FileStamp::verify(&identity, Some(&stamp))?;
        Ok((root, id))
    }

    fn open_in(
        parent: &Path,
        mode: ProfileMode,
        portable: bool,
        access: OpenMode,
    ) -> io::Result<Self> {
        if mode != ProfileMode::Normal {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let root = Self::selected_root(parent, portable)?;
        let fresh = if access == OpenMode::Existing {
            validate_directory(&root, true)?;
            false
        } else {
            private_directory(&root)?
        };
        if !fresh && access == OpenMode::Create {
            return Err(ErrorKind::AlreadyExists.into());
        }
        reject_legacy_files(&root)?;
        let identity = root.join(ID_FILE);
        let (id, identity_stamp) = if fresh {
            let id = new_id()?;
            let bytes = format!("iris-next-v1\n{id}\n");
            let file = fs_util::atomic_write_private_checked(&identity, bytes, || {
                validate_directory(&root, true)?;
                FileStamp::verify(&identity, None)
            })?;
            (id, FileStamp::published(&identity, file)?)
        } else {
            // An existing unmarked or damaged directory must never be adopted.
            read_id(&identity)?
        };
        let lock_path = root.join(LOCK_FILE);
        validate_file(&lock_path)?;
        let lock = if access == OpenMode::Existing {
            let lock = fs_util::open_regular_file(&lock_path)?.ok_or(ErrorKind::NotFound)?;
            lock.try_lock()?;
            lock
        } else {
            fs_util::lock_file(&lock_path)?
        };
        let lock = ProfileLock(lock);
        let profile = Self {
            root,
            id,
            session: next_session()?,
            lock_stamp: FileStamp::from_file(&lock.0, &lock.0.metadata()?)?,
            _lock: lock,
            identity_stamp,
            publishing: Mutex::new(()),
        };
        profile.root()?;
        Ok(profile)
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn session_id(&self) -> u64 {
        self.session
    }

    /// Revalidate at the point of use. A replacement root, lock or identity
    /// invalidates this owner even when the replacement contains the same bytes.
    pub fn root(&self) -> io::Result<&Path> {
        validate_directory(&self.root, true)?;
        reject_legacy_files(&self.root)?;
        FileStamp::verify(&self.root.join(ID_FILE), Some(&self.identity_stamp))?;
        FileStamp::verify(&self.root.join(LOCK_FILE), Some(&self.lock_stamp))?;
        Ok(&self.root)
    }

    pub fn works_dir(&self) -> io::Result<PathBuf> {
        let path = self.root()?.join("works");
        private_directory(&path)?;
        self.root()?;
        Ok(path)
    }

    /// Only for the crate's fixed file names, never an imported or user path.
    pub(crate) fn checked_file(&self, name: &str) -> io::Result<PathBuf> {
        if !name.starts_with(|ch: char| ch.is_ascii_alphanumeric())
            || name.ends_with('.')
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || [ID_FILE, LOCK_FILE]
                .iter()
                .any(|s| name.eq_ignore_ascii_case(s))
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        let path = self.root()?.join(name);
        validate_file(&path)?;
        Ok(path)
    }

    pub(crate) fn publish_guard(&self) -> io::Result<MutexGuard<'_, ()>> {
        self.publishing
            .lock()
            .map_err(|_| io::Error::other("profile publisher stopped"))
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[test]
fn occupied_only_resolves_the_selected_locked_profile() {
    let room = tempfile::tempdir().unwrap();
    let parent = room.path().canonicalize().unwrap();
    assert!(Profile::occupied(&parent, false).is_err());
    assert_eq!(parent.read_dir().unwrap().count(), 0);
    let owner = Profile::create(&parent, ProfileMode::Normal, false).unwrap();
    let expected = (owner.root().unwrap().to_owned(), owner.id());
    assert_eq!(Profile::occupied(&parent, false).unwrap(), expected);
    assert!(Profile::occupied(&parent, true).is_err());
    assert!(Profile::reopen(&parent, ProfileMode::Normal, false).is_err());
    // Model a parallel spawn that still holds the file description between
    // fork and exec. A passive duplicate must not prolong the owner's lease.
    let inherited = owner._lock.0.try_clone().unwrap();
    drop(owner);
    assert_eq!(
        Profile::occupied(&parent, false).unwrap_err().kind(),
        ErrorKind::NotConnected
    );
    let next = Profile::reopen(&parent, ProfileMode::Normal, false).unwrap();
    drop(inherited);
    assert_eq!(Profile::occupied(&parent, false).unwrap(), expected);
    assert!(Profile::reopen(&parent, ProfileMode::Normal, false).is_err());
    drop(next);
    Profile::reopen(&parent, ProfileMode::Normal, false).unwrap();
}
