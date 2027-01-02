//! Shared filesystem helpers: application data directory lookup and atomic file writes.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use crate::rt::Deadline;

pub mod new_file;
pub mod selected_file;
mod stamp;
pub use stamp::FileStamp;
#[cfg(windows)]
pub use stamp::same_file;

/// Canonical directory name placed beside the executable (Windows) or beside
/// `Iris.app` (macOS) to opt into self-contained portable mode (#340).
pub const PORTABLE_DATA_DIR_NAME: &str = "portable_data";

/// Opens an existing directory without following symlinks or Windows reparse points.
/// Others may still rename or replace it; compare with [`same_directory`] before use.
pub fn open_directory(path: &Path) -> io::Result<std::fs::File> {
    open_directory_with(path, &directory_options())
}

/// Like [`open_directory`], but on Windows the directory cannot be renamed or
/// deleted while the handle is open. Unix has no equivalent lock.
pub fn hold_directory(path: &Path) -> io::Result<std::fs::File> {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut options = directory_options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    open_directory_with(path, &options)
}

fn directory_options() -> std::fs::OpenOptions {
    let mut options = std::fs::OpenOptions::new();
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
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

fn open_directory_with(path: &Path, options: &std::fs::OpenOptions) -> io::Result<std::fs::File> {
    let file = options.open(path).map_err(|e| {
        if is_symlink_open_error(&e) {
            io::ErrorKind::AlreadyExists.into()
        } else {
            e
        }
    })?;
    let meta = file.metadata()?;
    (!meta.is_dir() || is_symlink_or_reparse(&meta))
        .then(|| io::ErrorKind::AlreadyExists.into())
        .map_or(Ok(file), Err)
}

#[cfg(windows)]
pub(super) fn windows_file_info(
    file: &std::fs::File,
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

/// Returns `(device/volume, object_id)` for any open file or directory handle.
pub fn file_object_id(file: &std::fs::File) -> io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        let info = windows_file_info(file)?;
        Ok((
            u64::from(info.dwVolumeSerialNumber),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ))
    }
}

/// Returns `true` when two open handles refer to the same underlying filesystem object.
pub fn same_directory(a: &std::fs::File, b: &std::fs::File) -> io::Result<bool> {
    Ok(file_object_id(a)? == file_object_id(b)?)
}

/// Returns `true` when the open file handle has link count 1 (no hard-link aliases).
pub fn has_single_link(file: &std::fs::File) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(file.metadata()?.nlink() == 1)
    }
    #[cfg(windows)]
    {
        Ok(windows_file_info(file)?.nNumberOfLinks == 1)
    }
}

/// Returns `true` when `meta` (obtained from `symlink_metadata` or an
/// unfollowed file handle) describes a symbolic link or Windows reparse point
/// (including NTFS directory junctions and mount points).
pub fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// If `exe_path` lies at `<bundle>.app/Contents/MacOS/<bin>`, returns `<bundle>.app`.
pub fn enclosing_macos_app_bundle(exe_path: &Path) -> Option<&Path> {
    let name_eq = |p: &Path, want: &str| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(want))
    };
    let exe_dir = exe_path.parent().filter(|p| name_eq(p, "MacOS"))?;
    let contents = exe_dir.parent().filter(|p| name_eq(p, "Contents"))?;
    contents.parent().filter(|b| {
        b.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
    })
}

/// Resolves a portable data directory beside `exe_path` when a real (non-symlink,
/// non-reparse) `portable_data` directory exists:
/// - Inside a macOS `.app` bundle (`.../Iris.app/Contents/MacOS/<bin>`), looks
///   beside `Iris.app` (`<parent-of-.app>/portable_data`) so the signed bundle
///   is never mutated.
/// - Otherwise looks beside the executable (`<exe_dir>/portable_data`).
fn resolve_portable_dir_from_exe(exe_path: &Path) -> Option<PathBuf> {
    let exe_dir = exe_path.parent()?;
    let base_dir = enclosing_macos_app_bundle(exe_path)
        .and_then(|bundle| bundle.parent().filter(|p| !p.as_os_str().is_empty()))
        .unwrap_or(exe_dir);
    checked_portable_dir(base_dir.join(PORTABLE_DATA_DIR_NAME))
}

fn checked_portable_dir(candidate: PathBuf) -> Option<PathBuf> {
    let meta = std::fs::symlink_metadata(&candidate).ok()?;
    (meta.file_type().is_dir() && !is_symlink_or_reparse(&meta)).then_some(candidate)
}

fn normalize_override_path(path: &Path) -> Option<PathBuf> {
    if path.is_relative() {
        std::env::current_dir().ok().map(|cwd| cwd.join(path))
    } else {
        Some(path.to_path_buf())
    }
}

// The instance lock, workbench and plugin host keep their original paths. A
// later window or import must never switch to a profile this process didn't lock.
static PROFILE: LazyLock<ProfileDir> = LazyLock::new(|| {
    resolve_profile_dir_with(
        std::env::var_os("IRIS_SETTINGS").as_deref(),
        std::env::var_os("IRIS_DATA_DIR").as_deref(),
        std::env::current_exe().ok().as_deref(),
        platform_default_data_dir(),
    )
});

enum ProfileDir {
    SettingsFile(PathBuf),
    NonPortable(Option<PathBuf>),
    Portable(PathBuf),
}

impl ProfileDir {
    fn path(&self) -> Option<PathBuf> {
        match self {
            Self::SettingsFile(path) => path.parent().map(Path::to_path_buf),
            Self::NonPortable(dir) => dir.clone(),
            // Recheck the selected root without falling back to the standard
            // profile if it disappeared or became a symlink/reparse point.
            Self::Portable(dir) => checked_portable_dir(dir.clone()),
        }
    }

    fn settings_path(&self) -> Option<PathBuf> {
        match self {
            Self::SettingsFile(path) => Some(path.clone()),
            _ => self.path().map(|dir| dir.join("settings.conf")),
        }
    }

    fn portable_path(&self) -> Option<PathBuf> {
        match self {
            Self::SettingsFile(_) | Self::NonPortable(_) => None,
            Self::Portable(_) => self.path(),
        }
    }
}

fn resolve_profile_dir_with(
    iris_settings: Option<&std::ffi::OsStr>,
    iris_data_dir: Option<&std::ffi::OsStr>,
    exe_path: Option<&Path>,
    platform_default: Option<PathBuf>,
) -> ProfileDir {
    if let Some(p) = iris_settings.filter(|v| !v.is_empty()) {
        let path = Path::new(p);
        // Validate before joining the working directory so "." cannot name a settings file.
        if path.file_name().is_none() {
            return ProfileDir::NonPortable(None);
        }
        return normalize_override_path(path)
            .map_or(ProfileDir::NonPortable(None), ProfileDir::SettingsFile);
    }
    if let Some(d) = iris_data_dir.filter(|v| !v.is_empty()) {
        return ProfileDir::NonPortable(normalize_override_path(Path::new(d)));
    }
    if let Some(portable) = exe_path.and_then(resolve_portable_dir_from_exe) {
        return ProfileDir::Portable(portable);
    }
    ProfileDir::NonPortable(platform_default)
}

/// The current user's home directory.
pub fn home_dir() -> Option<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
}

fn absolute_env_dir(value: Option<OsString>) -> Option<PathBuf> {
    value
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

#[cfg(any(target_os = "macos", test))]
fn macos_default_data_dir(home: Option<OsString>) -> Option<PathBuf> {
    absolute_env_dir(home).map(|h| h.join("Library/Application Support/Iris"))
}

#[cfg(any(target_os = "windows", test))]
fn windows_default_data_dir(appdata: Option<OsString>) -> Option<PathBuf> {
    absolute_env_dir(appdata).map(|a| a.join("Iris"))
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn xdg_default_data_dir(
    xdg_config_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    absolute_env_dir(xdg_config_home)
        .or_else(|| absolute_env_dir(home).map(|h| h.join(".config")))
        .map(|d| d.join("iris"))
}

fn platform_default_data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        macos_default_data_dir(std::env::var_os("HOME"))
    }
    #[cfg(target_os = "windows")]
    {
        windows_default_data_dir(std::env::var_os("APPDATA"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        xdg_default_data_dir(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
        )
    }
}

fn io_err(kind: io::ErrorKind, msg: &str) -> io::Error {
    io::Error::new(kind, msg)
}

/// Returns the standard (non-portable, non-overridden) platform user data directory.
pub fn standard_data_dir() -> Option<PathBuf> {
    platform_default_data_dir()
}
/// Returns the active portable data directory when portable mode is enabled.
pub fn portable_data_dir() -> Option<PathBuf> {
    PROFILE.portable_path()
}
/// Returns `true` when Iris is currently storing all profile data in portable mode.
pub fn is_portable_mode() -> bool {
    portable_data_dir().is_some()
}
/// The settings file selected with the profile, including any `IRIS_SETTINGS` override.
pub fn settings_path() -> Option<PathBuf> {
    PROFILE.settings_path()
}
/// Returns the application data directory selected on first use.
pub fn data_dir() -> Option<PathBuf> {
    PROFILE.path()
}
/// Keep the lock on a stable sibling: the data files themselves are replaced by rename.
pub fn lock_file(path: &Path) -> io::Result<std::fs::File> {
    lock_file_with_timeout(path, Duration::from_millis(20))
}
pub fn lock_file_with_timeout(path: &Path, timeout: Duration) -> io::Result<std::fs::File> {
    lock_file_impl(path, timeout, false, open_lock_file)
}
/// Acquires a shared (reader) lock on `path`.
pub fn lock_file_shared_with_timeout(path: &Path, timeout: Duration) -> io::Result<std::fs::File> {
    lock_file_impl(path, timeout, true, open_lock_file)
}

fn lock_file_impl(
    path: &Path,
    timeout: Duration,
    shared: bool,
    mut open: impl FnMut(&Path) -> io::Result<std::fs::File>,
) -> io::Result<std::fs::File> {
    create_parent(path)?;
    let lock = retry_sharing_violation(|| open(path)).map_err(|e| {
        if is_symlink_open_error(&e) {
            io_err(io::ErrorKind::InvalidInput, "lock path is a symlink")
        } else {
            e
        }
    })?;
    let deadline = Deadline::after(timeout);
    loop {
        let res = if shared {
            lock.try_lock_shared()
        } else {
            lock.try_lock()
        };
        match res {
            Ok(()) => return Ok(lock),
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(
                    deadline
                        .remaining_capped(Duration::from_millis(5))
                        .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?,
                );
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

pub fn create_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

pub fn retry_sharing_violation<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for attempt in 1.. {
        match op() {
            Err(e) if cfg!(windows) && attempt < 5 && windows_sharing_violation(&e) => {
                std::thread::sleep(Duration::from_millis(10 * attempt));
            }
            result => return result,
        }
    }
    unreachable!()
}

fn windows_sharing_violation(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(32 | 33 | 1224))
}

/// Atomically writes `bytes` to `path` via a unique sibling `.tmp` file,
/// cleaning up the temp file on failure and retrying briefly on Windows
/// transient sharing locks. Reject a different destination at publication.
pub fn atomic_write(path: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let original = FileStamp::read(path)?;
    atomic_write_at(path, bytes, original.as_ref()).map(drop)
}

/// Use the version already validated by a read-modify-write operation. None
/// means the file was absent, never permission to replace an arbitrary file.
/// The handle identifies the published file even if its pathname is immediately replaced.
pub fn atomic_write_at(
    path: &Path,
    bytes: impl AsRef<[u8]>,
    original: Option<&FileStamp>,
) -> io::Result<std::fs::File> {
    write_impl(path, bytes.as_ref(), false, || {
        FileStamp::verify(path, original)
    })
}

/// Compare from the current file position through EOF with bounded scratch space.
/// A short read is an error, since callers have already checked the file size.
#[inline(never)]
pub fn file_matches_bytes(mut file: std::fs::File, bytes: &[u8]) -> io::Result<bool> {
    let mut buf = [0; 32 * 1024];
    for expected in bytes.chunks(buf.len()) {
        let actual = &mut buf[..expected.len()];
        file.read_exact(actual)?;
        if actual != expected {
            return Ok(false);
        }
    }
    Ok(file.read(&mut buf[..1])? == 0)
}

/// Reads an already-opened regular file up to `max_bytes`, returning
/// `io::ErrorKind::InvalidData` when the file exceeds `max_bytes`.
pub fn read_file_bounded(file: &std::fs::File, max_bytes: usize) -> io::Result<Vec<u8>> {
    read_bounded(file, file.metadata()?.len(), max_bytes)
}

fn read_bounded(file: &std::fs::File, len: u64, max_bytes: usize) -> io::Result<Vec<u8>> {
    let too_big = || {
        io_err(
            io::ErrorKind::InvalidData,
            "file exceeds maximum byte limit",
        )
    };
    if len > max_bytes as u64 {
        return Err(too_big());
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len as usize)
        .map_err(|_| io::ErrorKind::OutOfMemory)?;
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;
    (bytes.len() <= max_bytes)
        .then_some(bytes)
        .ok_or_else(too_big)
}

/// Reads a regular file up to `max_bytes`, returning `Ok(None)` if absent.
pub fn read_regular_file_bounded(path: &Path, max_bytes: usize) -> io::Result<Option<Vec<u8>>> {
    open_regular_with_metadata(path)?
        .map(|(file, meta)| read_bounded(&file, meta.len(), max_bytes))
        .transpose()
}

/// Capture a read-modify-write baseline on the handle supplying the bytes,
/// before reading any of them. Only an absent file yields no stamp.
pub fn read_stamped_file_bounded(
    path: &Path,
    max_bytes: usize,
) -> io::Result<Option<(Vec<u8>, FileStamp)>> {
    open_stamped_file(path)?
        .map(|(file, stamp)| Ok((read_bounded(&file, stamp.len(), max_bytes)?, stamp)))
        .transpose()
}

/// As [`open_regular_file`], retaining the file's revision for a later write.
pub fn open_stamped_file(path: &Path) -> io::Result<Option<(std::fs::File, FileStamp)>> {
    open_regular_with_metadata(path)?
        .map(|(file, meta)| {
            let stamp = FileStamp::from_file(&file, &meta)?;
            Ok((file, stamp))
        })
        .transpose()
}

pub fn read_stamped_utf8_bounded(
    path: &Path,
    max_bytes: usize,
) -> io::Result<Option<(String, FileStamp)>> {
    read_stamped_file_bounded(path, max_bytes)?
        .map(|(bytes, stamp)| Ok((utf8(bytes)?, stamp)))
        .transpose()
}

/// Opens a regular file without following a symlink at the target path.
pub fn open_regular_file(path: &Path) -> io::Result<Option<std::fs::File>> {
    Ok(open_regular_with_metadata(path)?.map(|(file, _)| file))
}

fn require_regular_file(meta: &std::fs::Metadata) -> io::Result<()> {
    let ft = meta.file_type();
    if ft.is_dir() && !is_symlink_or_reparse(meta) {
        return Err(io_err(io::ErrorKind::IsADirectory, "path is a directory"));
    }
    if !ft.is_file() || is_symlink_or_reparse(meta) {
        return Err(io_err(
            io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    Ok(())
}

fn apply_no_follow(options: &mut std::fs::OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
}

fn open_regular_with_metadata(
    path: &Path,
) -> io::Result<Option<(std::fs::File, std::fs::Metadata)>> {
    let meta = match retry_sharing_violation(|| std::fs::symlink_metadata(path)) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    require_regular_file(&meta)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    apply_no_follow(&mut opts);
    let file = match retry_sharing_violation(|| opts.open(path)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if is_symlink_open_error(&e) => {
            return Err(io_err(io::ErrorKind::InvalidInput, "path is a symlink"));
        }
        Err(e) => return Err(e),
    };
    let open_meta = file.metadata()?;
    require_regular_file(&open_meta)?;
    Ok(Some((file, open_meta)))
}

fn is_symlink_open_error(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

fn open_lock_file(path: &Path) -> io::Result<std::fs::File> {
    let check = |meta: &std::fs::Metadata| {
        (!is_symlink_or_reparse(meta) && meta.file_type().is_file())
            .then_some(())
            .ok_or_else(|| {
                io_err(
                    io::ErrorKind::InvalidInput,
                    "lock path is not a regular file",
                )
            })
    };
    match std::fs::symlink_metadata(path) {
        Ok(meta) => check(&meta)?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    apply_no_follow(&mut opts);
    let file = opts.open(path)?;
    check(&file.metadata()?)?;
    Ok(file)
}

/// Reads a regular UTF-8 text file up to `max_bytes`, returning `Ok(None)` if absent.
/// Returns `IsADirectory` / `InvalidInput` on non-regular paths and `InvalidData` on size
/// overflow or invalid UTF-8.
pub fn read_regular_utf8_bounded(path: &Path, max_bytes: usize) -> io::Result<Option<String>> {
    read_regular_file_bounded(path, max_bytes)?
        .map(utf8)
        .transpose()
}

fn utf8(bytes: Vec<u8>) -> io::Result<String> {
    String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Atomically writes sensitive `bytes` to `path` with owner-only `0600` permissions
/// on Unix, with data synchronized before rename and sharing-lock retries on Windows.
///
/// Platform note (Windows): Windows does not apply Unix mode bits; the created file
/// inherits the parent directory's DACL (user-private under `%APPDATA%\Iris`, or the
/// overridden directory's ACL when `IRIS_SETTINGS` / `IRIS_TEST_VAULT` is configured).
pub fn atomic_write_private(path: &Path, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    let original = FileStamp::read(path)?;
    atomic_write_private_at(path, bytes, original.as_ref())
}

/// Like [`atomic_write_at`] for sensitive files.
pub fn atomic_write_private_at(
    path: &Path,
    bytes: impl AsRef<[u8]>,
    original: Option<&FileStamp>,
) -> io::Result<()> {
    atomic_write_private_checked(path, bytes, || FileStamp::verify(path, original)).map(drop)
}

/// Like [`atomic_write_private`], but recheck the destination after syncing
/// the temporary file, immediately before each rename attempt. Callers must
/// still serialize cooperating writers. The returned handle identifies the
/// published file for callers tracking rollback across several writes.
pub fn atomic_write_private_checked(
    path: &Path,
    bytes: impl AsRef<[u8]>,
    check: impl FnMut() -> io::Result<()>,
) -> io::Result<std::fs::File> {
    write_impl(path, bytes.as_ref(), true, check)
}

fn random_temp_name() -> io::Result<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| io_err(io::ErrorKind::Other, "cannot generate temporary file name"))?;
    Ok(format!(".iris.{}.tmp", crate::text::hex_encode(&bytes)))
}

fn remove_owned_temp(tmp: &Path, file: std::fs::File) {
    let owned = file
        .metadata()
        .ok()
        .and_then(|meta| FileStamp::from_file(&file, &meta).ok())
        .is_some_and(|stamp| FileStamp::verify(tmp, Some(&stamp)).is_ok())
        && open_regular_file(tmp)
            .ok()
            .flatten()
            .is_some_and(|cur| same_directory(&file, &cur).unwrap_or(false));
    #[cfg(unix)]
    {
        if owned {
            let _ = std::fs::remove_file(tmp);
        }
        drop(file);
    }
    #[cfg(windows)]
    {
        let held = owned
            .then(|| tmp.parent().filter(|p| !p.as_os_str().is_empty()))
            .flatten()
            .and_then(|p| hold_directory(p).ok());
        // Re-verify once the parent directory is held, then close before unlinking.
        let owned = owned
            && open_regular_file(tmp)
                .ok()
                .flatten()
                .is_some_and(|cur| same_directory(&file, &cur).unwrap_or(false));
        drop(file);
        if owned {
            let _ = retry_sharing_violation(|| std::fs::remove_file(tmp));
        }
        drop(held);
    }
}

fn write_impl(
    path: &Path,
    bytes: &[u8],
    private: bool,
    mut check: impl FnMut() -> io::Result<()>,
) -> io::Result<std::fs::File> {
    let Some(base_name) = path.file_name().filter(|n| !n.is_empty()) else {
        return Err(io_err(
            io::ErrorKind::InvalidInput,
            "atomic write target has no file name",
        ));
    };
    create_parent(path)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut opened = None;
    for _ in 0..64 {
        // Never stage under the destination itself, even on case-insensitive volumes.
        let tmp_name = random_temp_name()?;
        if base_name.eq_ignore_ascii_case(std::ffi::OsStr::new(&tmp_name)) {
            continue;
        }
        let tmp = path.with_file_name(tmp_name);
        match retry_sharing_violation(|| opts.open(&tmp)) {
            Ok(file) => {
                opened = Some((tmp, file));
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    let (tmp, mut file) = opened.ok_or_else(|| {
        io_err(
            io::ErrorKind::AlreadyExists,
            "exhausted atomic temp file retries",
        )
    })?;
    let result = file
        .write_all(bytes)
        .and_then(|()| {
            if private {
                file.sync_all()
            } else {
                file.sync_data()
            }
        })
        .and_then(|()| {
            retry_sharing_violation(|| {
                check()?;
                std::fs::rename(&tmp, path)
            })
        });
    if let Err(err) = result {
        remove_owned_temp(&tmp, file);
        return Err(err);
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use super::retry_sharing_violation;
    use super::{
        atomic_write, atomic_write_private, lock_file_shared_with_timeout, lock_file_with_timeout,
    };
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "iris-base-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn retries_windows_sharing_errors() {
        for code in [32, 33, 1224] {
            let mut calls = 0;
            retry_sharing_violation(|| {
                calls += 1;
                if calls == 1 {
                    Err(io::Error::from_raw_os_error(code))
                } else {
                    Ok(())
                }
            })
            .unwrap();
            assert_eq!(calls, 2);
        }
    }

    #[test]
    fn shared_file_locks_allow_concurrent_readers_and_block_writers() {
        let dir = TestDir::new("fs-shared-lock");
        let lock_path = dir.join("vault.lock");
        let r1 = lock_file_shared_with_timeout(&lock_path, Duration::from_millis(50)).unwrap();
        let r2 = lock_file_shared_with_timeout(&lock_path, Duration::from_millis(50)).unwrap();
        let err = lock_file_with_timeout(&lock_path, Duration::from_millis(15)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        drop((r1, r2));
        let _w = lock_file_with_timeout(&lock_path, Duration::from_millis(50)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn lock_file_rejects_symlink_without_following_target() {
        let dir = TestDir::new("fs-lock-symlink");
        let target = dir.join("target.lock");
        let link = dir.join("vault.lock");
        std::fs::write(&target, b"untouched").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let error = super::lock_file(&link).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
    }

    #[test]
    fn atomic_write_and_private_mode_roundtrip() {
        let dir = TestDir::new("fs-util");

        let pub_file = dir.join("nested/public.txt");
        atomic_write(&pub_file, "hello").unwrap();
        atomic_write(&pub_file, "world").unwrap();
        assert_eq!(std::fs::read_to_string(&pub_file).unwrap(), "world");

        let priv_file = dir.join("nested/secret.json");
        atomic_write_private(&priv_file, b"{\"ok\":true}").unwrap();
        assert_eq!(
            std::fs::read_to_string(&priv_file).unwrap(),
            "{\"ok\":true}"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&priv_file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn stale_destination_never_replaces_an_external_edit() {
        use super::{FileStamp, atomic_write_at};
        let dir = TestDir::new("fs-stamp");
        let path = dir.join("queue.json");
        let stale = |stamp| {
            assert_eq!(
                atomic_write_at(&path, b"edit", stamp).unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            )
        };
        std::fs::write(&path, b"").unwrap();
        stale(None);
        let empty = FileStamp::read(&path).unwrap().unwrap();
        assert!(empty.is_empty());
        let written = atomic_write_at(&path, b"mine", Some(&empty)).unwrap();
        let original = FileStamp::from_file(&written, &written.metadata().unwrap()).unwrap();
        drop(written);
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        atomic_write(&path, b"user").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        stale(Some(&original));
        assert_eq!(std::fs::read(&path).unwrap(), b"user");
        let latest = FileStamp::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        stale(latest.as_ref());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn checked_private_write_rechecks_after_staging_and_cleans_up_on_conflict() {
        let dir = TestDir::new("fs-checked");
        let path = dir.join("settings.conf");
        std::fs::write(&path, "before").unwrap();
        let mut attempts = 0;
        let err = super::atomic_write_private_checked(&path, "replacement", || {
            attempts += 1;
            let staged = std::fs::read_dir(&dir.0)?
                .map(|entry| entry.unwrap().path())
                .find(|p| p != &path)
                .expect("new bytes already staged");
            assert_eq!(std::fs::read(staged)?, b"replacement");
            if cfg!(windows) && attempts == 1 {
                return Err(io::Error::from_raw_os_error(32));
            }
            std::fs::write(&path, "external edit")?;
            Err(io::ErrorKind::InvalidData.into())
        })
        .unwrap_err();
        assert_eq!(attempts, if cfg!(windows) { 2 } else { 1 });
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read(path).unwrap(), b"external edit");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn atomic_write_rejects_nameless_paths_immediately() {
        for bad in ["", ".", "..", "/"] {
            let err = atomic_write(Path::new(bad), b"x").unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    #[test]
    fn comparison_checks_the_last_partial_chunk_and_eof() {
        let dir = TestDir::new("compare");
        let path = dir.join("data");
        let matches =
            |bytes: &[u8]| super::file_matches_bytes(std::fs::File::open(&path).unwrap(), bytes);
        let mut input = vec![7; 65_537];
        std::fs::write(&path, &input).unwrap();
        assert!(matches(&input).unwrap());
        assert!(!matches(&input[..65_536]).unwrap());
        input[65_536] = 8;
        assert!(!matches(&input).unwrap());
        std::fs::write(&path, []).unwrap();
        assert!(matches(&[]).unwrap());
        assert_eq!(
            matches(&input).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn read_regular_bounded_distinguishes_non_regular_targets_from_invalid_data() {
        use super::{open_regular_file, read_regular_file_bounded, read_regular_utf8_bounded};
        fn assert_kind<T: std::fmt::Debug>(res: io::Result<T>, kind: io::ErrorKind) {
            assert_eq!(res.unwrap_err().kind(), kind);
        }

        let dir = TestDir::new("fs-read-regular");
        let missing = dir.join("missing.json");
        assert_eq!(read_regular_file_bounded(&missing, 64).unwrap(), None);
        assert_eq!(read_regular_utf8_bounded(&missing, 64).unwrap(), None);

        let subdir = dir.join("as-dir.json");
        std::fs::create_dir_all(&subdir).unwrap();
        assert_kind(
            read_regular_file_bounded(&subdir, 64),
            io::ErrorKind::IsADirectory,
        );
        assert_kind(
            read_regular_utf8_bounded(&subdir, 64),
            io::ErrorKind::IsADirectory,
        );

        let regular = dir.join("ok.json");
        std::fs::write(&regular, "hello").unwrap();
        assert_eq!(
            read_regular_utf8_bounded(&regular, 64).unwrap().as_deref(),
            Some("hello")
        );
        assert!(open_regular_file(&regular).unwrap().is_some());
        assert_kind(
            read_regular_file_bounded(&regular, 4),
            io::ErrorKind::InvalidData,
        );

        let bad_utf8 = dir.join("bad-utf8.json");
        std::fs::write(&bad_utf8, [0xFF, 0xFE]).unwrap();
        assert_kind(
            read_regular_utf8_bounded(&bad_utf8, 64),
            io::ErrorKind::InvalidData,
        );

        #[cfg(unix)]
        {
            let link = dir.join("link.json");
            std::os::unix::fs::symlink(&regular, &link).unwrap();
            assert_kind(
                read_regular_file_bounded(&link, 64),
                io::ErrorKind::InvalidInput,
            );
            assert_kind(open_regular_file(&link), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn portable_directory_changes_cannot_switch_the_running_profile() {
        let root = TestDir::new("portable-switch");
        let exe = root.join("iris.exe");
        let standard = root.join("standard");
        let portable = root.join(super::PORTABLE_DATA_DIR_NAME);
        let launch =
            || super::resolve_profile_dir_with(None, None, Some(&exe), Some(standard.clone()));

        let first = launch();
        std::fs::create_dir(&portable).unwrap();
        assert_eq!(first.path().as_ref(), Some(&standard));
        assert_eq!(first.portable_path(), None);

        let second = launch();
        assert_eq!(second.path().as_ref(), Some(&portable));
        assert_eq!(second.settings_path(), Some(portable.join("settings.conf")));
        assert_eq!(second.portable_path().as_ref(), Some(&portable));
        std::fs::remove_dir(&portable).unwrap();
        assert_eq!(second.path(), None);
        assert_eq!(second.settings_path(), None);
        assert_eq!(second.portable_path(), None);
        #[cfg(unix)]
        {
            std::fs::create_dir(&standard).unwrap();
            std::os::unix::fs::symlink(&standard, &portable).unwrap();
            assert_eq!(second.path(), None);
            assert_eq!(second.portable_path(), None);
        }
    }

    #[test]
    fn settings_file_and_profile_root_share_override_selection() {
        use std::ffi::OsStr;

        let root = TestDir::new("settings-profile");
        let data = root.join("profile");
        let select = |settings: &str| {
            super::resolve_profile_dir_with(
                Some(OsStr::new(settings)),
                Some(data.as_os_str()),
                None,
                None,
            )
        };
        let empty = select("");
        assert_eq!(empty.path(), Some(data.clone()));
        assert_eq!(empty.settings_path(), Some(data.join("settings.conf")));

        let custom = select("custom.conf");
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(custom.path(), Some(cwd.clone()));
        assert_eq!(custom.settings_path(), Some(cwd.join("custom.conf")));
        assert_eq!(select(".").settings_path(), None);
    }

    #[test]
    fn portable_data_dir_resolves_beside_exe_or_macos_app_bundle_with_strict_precedence() {
        use std::ffi::OsStr;

        let dir = TestDir::new("portable-dir");
        let default_dir = dir.join("default_appdata");

        let usb = dir.join("usb_app");
        std::fs::create_dir_all(&usb).unwrap();
        let exe = usb.join("iris.exe");
        let resolve = |s: Option<&OsStr>, d: Option<&OsStr>| {
            super::resolve_profile_dir_with(s, d, Some(&exe), Some(default_dir.clone()))
        };
        assert_eq!(resolve(None, None).path(), Some(default_dir.clone()));

        let portable_path = usb.join(super::PORTABLE_DATA_DIR_NAME);
        std::fs::write(&portable_path, b"not a directory").unwrap();
        assert_eq!(super::resolve_portable_dir_from_exe(&exe), None);
        std::fs::remove_file(&portable_path).unwrap();

        std::fs::create_dir_all(&portable_path).unwrap();
        assert_eq!(
            super::resolve_portable_dir_from_exe(&exe),
            Some(portable_path.clone())
        );
        assert_eq!(resolve(None, None).path(), Some(portable_path.clone()));

        let env_data = dir.join("env_data");
        let data_override = resolve(None, Some(env_data.as_os_str()));
        assert_eq!(data_override.path(), Some(env_data.clone()));
        assert_eq!(data_override.portable_path(), None);

        let env_settings = dir.join("env_settings/settings.conf");
        let settings_override = resolve(Some(env_settings.as_os_str()), Some(env_data.as_os_str()));
        assert_eq!(settings_override.path(), Some(dir.join("env_settings")));
        assert_eq!(settings_override.portable_path(), None);
        assert_eq!(
            resolve(Some(OsStr::new("")), Some(OsStr::new(""))).path(),
            Some(portable_path.clone())
        );

        // 2. macOS `.app` bundle layout (`<usb>/Iris.app/Contents/MacOS/iris` -> `<usb>/portable_data/`).
        let mac_usb = dir.join("mac_usb");
        let mac_exe = mac_usb.join("Iris.app/Contents/MacOS/iris");
        std::fs::create_dir_all(mac_exe.parent().unwrap()).unwrap();
        let mac_portable = mac_usb.join(super::PORTABLE_DATA_DIR_NAME);
        std::fs::create_dir_all(&mac_portable).unwrap();
        assert_eq!(
            super::resolve_portable_dir_from_exe(&mac_exe),
            Some(mac_portable)
        );

        // 3. Symlinked `portable_data` is rejected on Unix.
        #[cfg(unix)]
        {
            let link_root = dir.join("symlink_app");
            std::fs::create_dir_all(&link_root).unwrap();
            let link_exe = link_root.join("iris");
            let link_portable = link_root.join(super::PORTABLE_DATA_DIR_NAME);
            std::os::unix::fs::symlink(&portable_path, &link_portable).unwrap();
            assert_eq!(super::resolve_portable_dir_from_exe(&link_exe), None);
        }

        // 4. `standard_data_dir` returns the platform default directory independent of portable mode.
        assert_eq!(
            super::standard_data_dir(),
            super::platform_default_data_dir()
        );
    }

    #[test]
    fn lock_file_rejects_directory_immediately_and_tolerates_duration_max() {
        let dir = TestDir::new("fs-lock-dir-fast");
        let subdir = dir.join("dir.lock");
        std::fs::create_dir_all(&subdir).unwrap();

        // Count actual OS open attempts. A slow filesystem or a descheduled
        // test thread cannot tell us whether the sharing retry path ran.
        let reject_once = |path: &Path| {
            for shared in [false, true] {
                let mut attempts = 0;
                let err = super::lock_file_impl(path, Duration::MAX, shared, |target| {
                    attempts += 1;
                    super::open_lock_file(target)
                })
                .unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
                assert_eq!(attempts, 1);
            }
        };
        reject_once(&subdir);

        #[cfg(windows)]
        {
            let target_dir = dir.join("junction_target");
            let junction = dir.join("junction.lock");
            std::fs::create_dir_all(&target_dir).unwrap();
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&junction)
                .arg(&target_dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "mklink /J failed");

            reject_once(&junction);
        }

        let valid = dir.join("valid.lock");
        let _guard = lock_file_with_timeout(&valid, Duration::MAX).unwrap();
    }

    #[test]
    fn platform_default_data_dir_rejects_empty_and_relative_env_vars() {
        use std::ffi::OsString;
        let abs = |s: &str| Some(OsString::from(s));

        // Empty or relative paths never degenerate to a relative CWD path.
        assert_eq!(super::macos_default_data_dir(None), None);
        assert_eq!(super::macos_default_data_dir(abs("")), None);
        assert_eq!(super::macos_default_data_dir(abs("relative/home")), None);
        assert_eq!(super::windows_default_data_dir(abs("")), None);
        assert_eq!(
            super::windows_default_data_dir(abs("relative/appdata")),
            None
        );
        assert_eq!(super::xdg_default_data_dir(abs(""), abs("")), None);
        assert_eq!(
            super::xdg_default_data_dir(abs("relative/xdg"), abs("relative/home")),
            None
        );

        #[cfg(unix)]
        {
            assert_eq!(
                super::macos_default_data_dir(abs("/Users/alice")),
                Some(PathBuf::from(
                    "/Users/alice/Library/Application Support/Iris"
                ))
            );
            // Empty or relative XDG_CONFIG_HOME falls back to absolute HOME/.config/iris.
            assert_eq!(
                super::xdg_default_data_dir(abs(""), abs("/home/alice")),
                Some(PathBuf::from("/home/alice/.config/iris"))
            );
            assert_eq!(
                super::xdg_default_data_dir(abs("rel/cfg"), abs("/home/alice")),
                Some(PathBuf::from("/home/alice/.config/iris"))
            );
            assert_eq!(
                super::xdg_default_data_dir(abs("/srv/xdg"), abs("/home/alice")),
                Some(PathBuf::from("/srv/xdg/iris"))
            );
        }
        #[cfg(windows)]
        {
            assert_eq!(
                super::windows_default_data_dir(abs(r"C:\Users\Alice\AppData\Roaming")),
                Some(PathBuf::from(r"C:\Users\Alice\AppData\Roaming\Iris"))
            );
        }
    }

    #[test]
    fn write_impl_uses_unpredictable_temp_name_and_verifies_identity_before_cleanup() {
        let dir = TestDir::new("ir034-cleanup");
        let target = dir.join("config.toml");

        // 1. Replaced temp file is never deleted on failure, and temp name has 32 random hex chars.
        let mut observed_tmp: Option<PathBuf> = None;
        let err = super::atomic_write_private_checked(&target, b"hello", || {
            let tmp = std::fs::read_dir(&dir.0)
                .unwrap()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(".iris.") && n.ends_with(".tmp"))
                })
                .expect("staging temp file should exist during check");
            let name = tmp.file_name().unwrap().to_str().unwrap().to_owned();
            let hex = name
                .strip_prefix(".iris.")
                .and_then(|s| s.strip_suffix(".tmp"))
                .expect("expected .iris.<hex>.tmp format");
            assert_eq!(hex.len(), 32);
            assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(!name.starts_with(&format!(".iris.{}.", std::process::id())));
            // Replace the staging path with an unrelated victim file.
            let moved = dir.join("moved-aside");
            std::fs::rename(&tmp, &moved).unwrap();
            std::fs::write(&tmp, b"victim-data").unwrap();
            observed_tmp = Some(tmp);
            Err(io::Error::other("abort rename"))
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        let victim = observed_tmp.expect("check must run");
        assert_eq!(std::fs::read(&victim).unwrap(), b"victim-data");
        assert!(!target.exists());

        // 2. Normal failure control: our own untouched staging temp file IS cleaned up.
        let dir2 = TestDir::new("ir034-normal-cleanup");
        let target2 = dir2.join("config.toml");
        let err2 = super::atomic_write_private_checked(&target2, b"hello", || {
            Err(io::Error::other("abort rename"))
        })
        .unwrap_err();
        assert_eq!(err2.kind(), io::ErrorKind::Other);
        assert_eq!(std::fs::read_dir(&dir2.0).unwrap().count(), 0);
    }
}
