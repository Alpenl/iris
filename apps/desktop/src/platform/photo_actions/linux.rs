//! Linux XDG Trash implementation (freedesktop.org Trash Specification 1.0).
//! Uses an atomic `.trashinfo` creation (`create_new`) and same-device `rename`.
//! Fails closed on cross-device mounts, symlinked trash directories, permission
//! refusals or verification failure — NEVER falls back to permanent deletion.
#[cfg(target_os = "linux")]
use super::{CancelToken, Photo};
use iris_base::fs_util::is_symlink_or_reparse;
#[cfg(target_os = "linux")]
use std::time::{SystemTime, UNIX_EPOCH};
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::{
    ffi::OsStrExt,
    fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
};

#[cfg(target_os = "linux")]
pub(super) fn trash(photo: &Photo, cancel: &CancelToken) -> bool {
    let Some(root) = default_trash_root() else {
        return false;
    };
    let now = utc_now();
    move_to_xdg_trash(photo.path(), &root, now, || photo.verify(cancel).is_ok()).is_ok()
}

#[cfg(target_os = "linux")]
pub(super) fn wallpaper(_: &Photo, _: &CancelToken) -> bool {
    false
}

#[cfg(target_os = "linux")]
pub(super) fn clipboard_epoch() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
pub(super) struct Payload(gpui::Image);

#[cfg(target_os = "linux")]
impl Payload {
    pub(super) fn pixels(png: Vec<u8>, _: u32, _: u32, _: &[u8]) -> Option<Self> {
        Some(Self(gpui::Image::from_bytes(gpui::ImageFormat::Png, png)))
    }

    pub(super) fn file(_: &Photo) -> Option<Self> {
        None
    }

    pub(super) fn publish(
        self,
        source: Option<&Photo>,
        token: &CancelToken,
        _: u64,
        _: &gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        if token.is_cancelled() || source.is_some_and(|photo| photo.verify(token).is_err()) {
            return false;
        }
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&self.0));
        true
    }
}

#[cfg(any(test, target_os = "linux"))]
fn is_posix_absolute(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.is_absolute()
    }
    #[cfg(not(unix))]
    {
        path.to_str().is_some_and(|s| s.starts_with('/'))
    }
}

#[cfg(any(test, target_os = "linux"))]
fn resolve_trash_root(xdg_data_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(xdg) = xdg_data_home.filter(|v| !v.is_empty()) {
        let base = Path::new(xdg);
        if is_posix_absolute(base) {
            return Some(base.join("Trash"));
        }
    }
    let home = home.filter(|v| !v.is_empty())?;
    let base = Path::new(home);
    is_posix_absolute(base).then(|| base.join(".local").join("share").join("Trash"))
}

#[cfg(target_os = "linux")]
fn default_trash_root() -> Option<PathBuf> {
    resolve_trash_root(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

#[cfg(any(test, target_os = "linux"))]
fn utc_date_time(unix_secs: u64) -> (i32, u8, u8, u8, u8, u8) {
    // Howard Hinnant's civil_from_days algorithm (Gregorian calendar, UTC).
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = (rem / 3600) as u8;
    let minute = ((rem % 3600) / 60) as u8;
    let second = (rem % 60) as u8;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let year = (y + i64::from(m <= 2)) as i32;
    (year, m, d, hour, minute, second)
}

#[cfg(target_os = "linux")]
fn utc_now() -> (i32, u8, u8, u8, u8, u8) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    utc_date_time(secs)
}

#[cfg(any(test, target_os = "linux"))]
fn percent_encode_path(path: &Path) -> String {
    #[cfg(unix)]
    let raw = path.as_os_str().as_bytes();
    #[cfg(not(unix))]
    let owned = path.to_string_lossy().into_owned();
    #[cfg(not(unix))]
    let raw = owned.as_bytes();

    let mut out = String::with_capacity(raw.len());
    for &b in raw {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(char::from(HEX[(b >> 4) as usize]));
            out.push(char::from(HEX[(b & 0x0f) as usize]));
        }
    }
    out
}

#[cfg(any(test, target_os = "linux"))]
fn ensure_safe_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_dir() || is_symlink_or_reparse(&meta) {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(false);
            #[cfg(unix)]
            builder.mode(0o700);
            builder.create(path)?;
            let meta = fs::symlink_metadata(path)?;
            if !meta.is_dir() || is_symlink_or_reparse(&meta) {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

#[cfg(any(test, target_os = "linux"))]
pub(super) fn move_to_xdg_trash(
    source: &Path,
    trash_root: &Path,
    now_utc: (i32, u8, u8, u8, u8, u8),
    verify: impl FnOnce() -> bool,
) -> io::Result<PathBuf> {
    if !source.is_absolute() || !trash_root.is_absolute() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let file_name = source
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && !n.contains('/') && !n.contains('\0'))
        .ok_or(ErrorKind::InvalidInput)?;

    // Ensure parent of Trash exists without creating symlinks, then verify
    // Trash, Trash/files, and Trash/info are real directories.
    if let Some(parent) = trash_root.parent() {
        let meta = fs::symlink_metadata(parent)?;
        if !meta.is_dir() || is_symlink_or_reparse(&meta) {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    ensure_safe_dir(trash_root)?;
    let files_dir = trash_root.join("files");
    let info_dir = trash_root.join("info");
    ensure_safe_dir(&files_dir)?;
    ensure_safe_dir(&info_dir)?;

    let src_meta = fs::symlink_metadata(source)?;
    if !src_meta.is_file() || is_symlink_or_reparse(&src_meta) {
        return Err(ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    {
        let files_meta = fs::symlink_metadata(&files_dir)?;
        if src_meta.dev() != files_meta.dev() {
            // Cross-device trash requires copying + unlinking; fail closed instead
            // of ever permanently deleting or risking partial copy loss.
            return Err(ErrorKind::CrossesDevices.into());
        }
    }

    let (year, month, day, hour, minute, second) = now_utc;
    let info_body = format!(
        "[Trash Info]\nPath={}\nDeletionDate={year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}\n",
        percent_encode_path(source)
    );

    // Atomically claim a unique .trashinfo entry first per freedesktop Trash spec.
    let mut claimed = None;
    for attempt in 1..=64u32 {
        let candidate_name = if attempt == 1 {
            file_name.to_owned()
        } else {
            format!("{file_name}.{attempt}")
        };
        let info_path = info_dir.join(format!("{candidate_name}.trashinfo"));
        let dest_path = files_dir.join(&candidate_name);
        if dest_path.symlink_metadata().is_ok() {
            continue;
        }
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        match opts.open(&info_path) {
            Ok(mut file) => {
                if file.write_all(info_body.as_bytes()).is_err() || file.sync_all().is_err() {
                    let _ = fs::remove_file(&info_path);
                    return Err(ErrorKind::Other.into());
                }
                claimed = Some((info_path, dest_path));
                break;
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    let Some((info_path, dest_path)) = claimed else {
        return Err(ErrorKind::AlreadyExists.into());
    };

    if !verify() {
        let _ = fs::remove_file(&info_path);
        return Err(ErrorKind::Interrupted.into());
    }

    match fs::rename(source, &dest_path) {
        Ok(()) => Ok(dest_path),
        Err(err) => {
            let _ = fs::remove_file(&info_path);
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_trash_creates_atomic_trashinfo_and_moves_same_device_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let source = root.join("my photo #1.png");
        fs::write(&source, b"png-bytes").unwrap();
        let trash_root = root.join("Trash");

        let moved =
            move_to_xdg_trash(&source, &trash_root, (2026, 12, 30, 7, 45, 9), || true).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&moved).unwrap(), b"png-bytes");
        assert_eq!(moved, trash_root.join("files").join("my photo #1.png"));

        let info =
            fs::read_to_string(trash_root.join("info").join("my photo #1.png.trashinfo")).unwrap();
        assert!(info.starts_with("[Trash Info]\nPath="));
        assert!(info.contains("my%20photo%20%231.png\n"));
        assert!(info.ends_with("DeletionDate=2026-12-30T07:45:09\n"));

        // Second identical filename gets a unique .2 suffix without clobbering.
        fs::write(&source, b"second-copy").unwrap();
        let second =
            move_to_xdg_trash(&source, &trash_root, (2026, 12, 30, 7, 46, 0), || true).unwrap();
        assert_eq!(second, trash_root.join("files").join("my photo #1.png.2"));
        assert_eq!(fs::read(&moved).unwrap(), b"png-bytes");
        assert_eq!(fs::read(&second).unwrap(), b"second-copy");
    }

    #[test]
    fn xdg_trash_fails_closed_without_deleting_on_verify_denial_or_symlink_root() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let source = root.join("keep.jpg");
        fs::write(&source, b"keep-me").unwrap();
        let trash_root = root.join("Trash");

        let err =
            move_to_xdg_trash(&source, &trash_root, (2026, 12, 30, 8, 0, 0), || false).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Interrupted);
        assert_eq!(fs::read(&source).unwrap(), b"keep-me");
        assert!(!trash_root.join("info").join("keep.jpg.trashinfo").exists());

        #[cfg(unix)]
        {
            let real_dir = root.join("real");
            fs::create_dir(&real_dir).unwrap();
            let linked_trash = root.join("LinkedTrash");
            std::os::unix::fs::symlink(&real_dir, &linked_trash).unwrap();
            let err = move_to_xdg_trash(&source, &linked_trash, (2026, 12, 30, 8, 0, 0), || true)
                .unwrap_err();
            assert_eq!(err.kind(), ErrorKind::PermissionDenied);
            assert_eq!(fs::read(&source).unwrap(), b"keep-me");
        }
    }

    #[test]
    fn resolves_xdg_data_home_or_home_and_formats_utc_epoch_dates() {
        assert_eq!(
            resolve_trash_root(Some(OsStr::new("/var/data")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/var/data/Trash"))
        );
        assert_eq!(
            resolve_trash_root(Some(OsStr::new("relative")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.local/share/Trash"))
        );
        assert_eq!(resolve_trash_root(None, None), None);
        assert_eq!(utc_date_time(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc_date_time(1_709_164_800), (2024, 2, 29, 0, 0, 0));
    }
}
