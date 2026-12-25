//! Platform-isolated OS Recycle Bin / Trash helper for verified local photos.
//!
//! Never performs permanent `unlink`/`remove_file` deletion: volumes that do not
//! support Recycle Bin / Trash fail safely and preserve the original file.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use iris_core::library;
use iris_core::photo::FileVersion;
use iris_core::photo::transfer::LocalPhoto;

/// Typed, path-free error classification for moving a local photo to OS Trash / Recycle Bin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrashError {
    /// Cancelled before handing off to the OS Trash API.
    Cancelled,
    /// Original file disappeared, changed identity, or is a symlink/reparse point/directory.
    Changed,
    /// Target is not on a local filesystem (e.g. UNC/SMB network share or remote URI).
    NotLocal,
    /// Volume does not support Recycle Bin / Trash or file exceeds Recycle Bin policy;
    /// refused rather than permanently deleting.
    UnsupportedVolume,
    /// File is currently locked / in use by another handle or application.
    InUse,
    /// Insufficient permissions or read-only volume/file.
    PermissionDenied,
    /// Generic OS failure.
    Failed,
}

/// Captures a verified [`LocalPhoto`] matching `expected` and moves it to the OS
/// Recycle Bin (Windows) or Trash (macOS).
pub(crate) fn capture_and_trash_local_photo(
    path: PathBuf,
    expected: &FileVersion,
    cancelled: &AtomicBool,
) -> Result<(), TrashError> {
    if cancelled.load(Ordering::Acquire) {
        return Err(TrashError::Cancelled);
    }
    if !path.is_absolute() || library::is_slow_network_path(&path) {
        return Err(TrashError::NotLocal);
    }
    let source =
        LocalPhoto::capture(path, Some(expected)).map_err(|err| classify_io_error(&err))?;
    trash_local_photo(&source, cancelled)
}

pub(super) fn classify_io_error(err: &std::io::Error) -> TrashError {
    #[cfg(target_os = "windows")]
    if matches!(err.raw_os_error(), Some(32 | 33)) {
        // ERROR_SHARING_VIOLATION (32) / ERROR_LOCK_VIOLATION (33)
        return TrashError::InUse;
    }
    match err.kind() {
        std::io::ErrorKind::PermissionDenied => TrashError::PermissionDenied,
        _ => TrashError::Changed,
    }
}

/// Moves a previously captured local photo to the OS Recycle Bin (Windows) or Trash (macOS).
///
/// Re-verifies the file's identity (`LocalPhoto::open`) and immediately drops our read
/// handle before invoking the OS shell/Foundation Trash API so our own handle never blocks
/// Windows recycling. Never permanently unlinks files.
pub(crate) fn trash_local_photo(
    source: &LocalPhoto,
    cancelled: &AtomicBool,
) -> Result<(), TrashError> {
    if cancelled.load(Ordering::Acquire) {
        return Err(TrashError::Cancelled);
    }
    if library::is_slow_network_path(source.path()) {
        return Err(TrashError::NotLocal);
    }
    match source.open() {
        Ok(file) => drop(file),
        Err(err) => return Err(classify_io_error(&err)),
    }
    if cancelled.load(Ordering::Acquire) {
        return Err(TrashError::Cancelled);
    }

    #[cfg(target_os = "windows")]
    {
        super::windows::trash_local_photo(source, cancelled)
    }
    #[cfg(target_os = "macos")]
    {
        super::macos::trash_local_photo(source.path())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (source, cancelled);
        Err(TrashError::UnsupportedVolume)
    }
}

/// Normalized Win32 drive-letter UTF-16 path (NUL-terminated) and its 3-char drive root (`C:\`).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WindowsTrashPath {
    pub(super) wide_nul: Vec<u16>,
    pub(super) root_nul: [u16; 4],
}

/// Strips `\\?\` verbatim drive prefixes, converts `/` to `\`, rejects interior NULs,
/// UNC/network/device paths, and relative paths so `SHCreateItemFromParsingName` and
/// `GetDriveTypeW` receive a clean local fixed-drive path.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) fn normalize_windows_trash_wide_path(
    raw: &[u16],
) -> Result<WindowsTrashPath, TrashError> {
    if raw.is_empty() || raw.contains(&0) {
        return Err(TrashError::Changed);
    }
    const BACKSLASH: u16 = b'\\' as u16;
    const SLASH: u16 = b'/' as u16;
    const QUESTION: u16 = b'?' as u16;
    const COLON: u16 = b':' as u16;

    let is_ascii_alpha = |u: u16| {
        (b'A' as u16..=b'Z' as u16).contains(&u) || (b'a' as u16..=b'z' as u16).contains(&u)
    };
    let eq_ascii_ci =
        |u: u16, ascii_lower: u8| u <= 0x7F && (u as u8).to_ascii_lowercase() == ascii_lower;

    // Reject `\\?\UNC\...` (case-insensitive) explicitly as non-local.
    if raw.len() >= 8
        && raw[0] == BACKSLASH
        && raw[1] == BACKSLASH
        && raw[2] == QUESTION
        && raw[3] == BACKSLASH
        && eq_ascii_ci(raw[4], b'u')
        && eq_ascii_ci(raw[5], b'n')
        && eq_ascii_ci(raw[6], b'c')
        && raw[7] == BACKSLASH
    {
        return Err(TrashError::NotLocal);
    }

    let body = if raw.len() >= 6
        && raw[0] == BACKSLASH
        && raw[1] == BACKSLASH
        && raw[2] == QUESTION
        && raw[3] == BACKSLASH
        && is_ascii_alpha(raw[4])
        && raw[5] == COLON
    {
        &raw[4..]
    } else if raw.len() >= 2
        && (raw[0] == BACKSLASH || raw[0] == SLASH)
        && (raw[1] == BACKSLASH || raw[1] == SLASH)
    {
        // UNC (`\\server\share`) or device (`\\.\...`) path: never local fixed-drive media.
        return Err(TrashError::NotLocal);
    } else {
        raw
    };

    if body.len() < 4
        || !is_ascii_alpha(body[0])
        || body[1] != COLON
        || (body[2] != BACKSLASH && body[2] != SLASH)
    {
        return Err(TrashError::NotLocal);
    }

    let mut wide_nul = Vec::with_capacity(body.len() + 1);
    for &unit in body {
        wide_nul.push(if unit == SLASH { BACKSLASH } else { unit });
    }
    wide_nul.push(0);

    let drive = (body[0] as u8).to_ascii_uppercase() as u16;
    Ok(WindowsTrashPath {
        wide_nul,
        root_nul: [drive, COLON, BACKSLASH, 0],
    })
}

/// Classifies Win32 `GetDriveTypeW` return values: only `DRIVE_FIXED` (3) is eligible
/// for silent Recycle Bin moves without risking permanent deletion on removable/network media.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) const fn classify_windows_drive_type(drive_type: u32) -> Result<(), TrashError> {
    const DRIVE_FIXED_RAW: u32 = 3;
    const DRIVE_REMOTE_RAW: u32 = 4;
    match drive_type {
        DRIVE_FIXED_RAW => Ok(()),
        DRIVE_REMOTE_RAW => Err(TrashError::NotLocal),
        _ => Err(TrashError::UnsupportedVolume),
    }
}

/// Maps Windows `IFileOperation` / `COPYENGINE_E_*` / Win32 HRESULTs into [`TrashError`].
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) const fn classify_windows_trash_hr(hr: i32) -> TrashError {
    // Official Windows SDK `sherrors.h` (`windows::Win32::UI::Shell::COPYENGINE_E_*`) values.
    const COPYENGINE_E_REQUIRES_ELEVATION: i32 = 0x8027_0002_u32 as i32;
    const COPYENGINE_E_ACCESS_DENIED_SRC: i32 = 0x8027_0021_u32 as i32;
    const COPYENGINE_E_ACCESS_DENIED_DEST: i32 = 0x8027_0022_u32 as i32;
    const COPYENGINE_E_PATH_NOT_FOUND_SRC: i32 = 0x8027_0023_u32 as i32;
    const COPYENGINE_E_NET_DISCONNECT_SRC: i32 = 0x8027_0025_u32 as i32;
    const COPYENGINE_E_SHARING_VIOLATION_SRC: i32 = 0x8027_0027_u32 as i32;
    const COPYENGINE_E_SHARING_VIOLATION_DEST: i32 = 0x8027_0028_u32 as i32;
    const COPYENGINE_E_RECYCLE_UNKNOWN_ERROR: i32 = 0x8027_0035_u32 as i32;
    const COPYENGINE_E_RECYCLE_FORCE_NUKE: i32 = 0x8027_0036_u32 as i32;
    const COPYENGINE_E_RECYCLE_SIZE_TOO_BIG: i32 = 0x8027_0037_u32 as i32;
    const COPYENGINE_E_RECYCLE_PATH_TOO_LONG: i32 = 0x8027_0038_u32 as i32;
    const COPYENGINE_E_RECYCLE_BIN_NOT_FOUND: i32 = 0x8027_003A_u32 as i32;
    const COPYENGINE_E_ACCESSDENIED_READONLY: i32 = 0x8027_003F_u32 as i32;
    const HRESULT_FILE_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;
    const HRESULT_PATH_NOT_FOUND: i32 = 0x8007_0003_u32 as i32;
    const HRESULT_ACCESS_DENIED: i32 = 0x8007_0005_u32 as i32;
    const HRESULT_WRITE_PROTECT: i32 = 0x8007_0013_u32 as i32;
    const HRESULT_SHARING_VIOLATION: i32 = 0x8007_0020_u32 as i32;
    const HRESULT_LOCK_VIOLATION: i32 = 0x8007_0021_u32 as i32;

    match hr {
        COPYENGINE_E_SHARING_VIOLATION_SRC
        | COPYENGINE_E_SHARING_VIOLATION_DEST
        | HRESULT_SHARING_VIOLATION
        | HRESULT_LOCK_VIOLATION => TrashError::InUse,
        COPYENGINE_E_RECYCLE_PATH_TOO_LONG
        | COPYENGINE_E_RECYCLE_SIZE_TOO_BIG
        | COPYENGINE_E_RECYCLE_BIN_NOT_FOUND
        | COPYENGINE_E_RECYCLE_FORCE_NUKE
        | COPYENGINE_E_RECYCLE_UNKNOWN_ERROR => TrashError::UnsupportedVolume,
        COPYENGINE_E_REQUIRES_ELEVATION
        | COPYENGINE_E_ACCESS_DENIED_SRC
        | COPYENGINE_E_ACCESS_DENIED_DEST
        | COPYENGINE_E_ACCESSDENIED_READONLY
        | HRESULT_ACCESS_DENIED
        | HRESULT_WRITE_PROTECT => TrashError::PermissionDenied,
        COPYENGINE_E_NET_DISCONNECT_SRC => TrashError::NotLocal,
        COPYENGINE_E_PATH_NOT_FOUND_SRC | HRESULT_FILE_NOT_FOUND | HRESULT_PATH_NOT_FOUND => {
            TrashError::Changed
        }
        _ => TrashError::Failed,
    }
}

/// Maps macOS `NSError` `(domain, code)` pairs from `NSFileManager trashItemAtURL:` into [`TrashError`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn classify_macos_trash_error_code(domain: Option<&str>, code: isize) -> TrashError {
    match domain {
        Some("NSCocoaErrorDomain") => match code {
            3328 => TrashError::UnsupportedVolume, // NSFeatureUnsupportedError
            257 | 513 | 642 => TrashError::PermissionDenied, // Read/Write NoPermission, ReadOnlyVolume
            4 | 260 => TrashError::Changed,                  // NoSuchFile / ReadNoSuchFile
            _ => TrashError::Failed,
        },
        Some("NSPOSIXErrorDomain") => match code {
            1 | 13 | 30 => TrashError::PermissionDenied, // EPERM, EACCES, EROFS
            16 => TrashError::InUse,                     // EBUSY
            2 => TrashError::Changed,                    // ENOENT
            45 => TrashError::UnsupportedVolume,         // ENOTSUP
            _ => TrashError::Failed,
        },
        _ => TrashError::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn windows_trash_path_normalizer_strips_verbatim_and_rejects_non_local_paths() {
        let normal = normalize_windows_trash_wide_path(&wide(r"C:\Photos\img.jpg")).unwrap();
        assert_eq!(
            String::from_utf16_lossy(&normal.wide_nul[..normal.wide_nul.len() - 1]),
            r"C:\Photos\img.jpg"
        );
        assert_eq!(String::from_utf16_lossy(&normal.root_nul[..3]), r"C:\");

        let verbatim =
            normalize_windows_trash_wide_path(&wide(r"\\?\d:\Albums/2026/a.png")).unwrap();
        assert_eq!(
            String::from_utf16_lossy(&verbatim.wide_nul[..verbatim.wide_nul.len() - 1]),
            r"d:\Albums\2026\a.png"
        );
        assert_eq!(String::from_utf16_lossy(&verbatim.root_nul[..3]), r"D:\");

        for non_local in [
            r"\\server\share\photo.jpg",
            r"\\?\UNC\server\share\photo.jpg",
            r"\\?\unc\nas\photos\a.png",
            r"\\.\C:\photo.jpg",
            r"relative\photo.jpg",
            r"C:relative.jpg",
        ] {
            assert_eq!(
                normalize_windows_trash_wide_path(&wide(non_local)),
                Err(TrashError::NotLocal),
                "expected NotLocal for {non_local}"
            );
        }

        assert_eq!(
            normalize_windows_trash_wide_path(&[]),
            Err(TrashError::Changed)
        );
        let mut with_nul = wide(r"C:\a.jpg");
        with_nul.insert(3, 0);
        assert_eq!(
            normalize_windows_trash_wide_path(&with_nul),
            Err(TrashError::Changed)
        );
    }

    #[test]
    fn windows_drive_and_hresult_classifiers_cover_recycle_safety_and_locks() {
        assert_eq!(classify_windows_drive_type(3), Ok(()));
        assert_eq!(classify_windows_drive_type(4), Err(TrashError::NotLocal));
        for unsupported in [0, 1, 2, 5, 6] {
            assert_eq!(
                classify_windows_drive_type(unsupported),
                Err(TrashError::UnsupportedVolume)
            );
        }

        assert_eq!(
            classify_windows_trash_hr(0x8027_0027_u32 as i32),
            TrashError::InUse
        );
        assert_eq!(
            classify_windows_trash_hr(0x8007_0020_u32 as i32),
            TrashError::InUse
        );
        assert_eq!(
            classify_windows_trash_hr(0x8027_003A_u32 as i32),
            TrashError::UnsupportedVolume
        );
        assert_eq!(
            classify_windows_trash_hr(0x8027_0037_u32 as i32),
            TrashError::UnsupportedVolume
        );
        assert_eq!(
            classify_windows_trash_hr(0x8027_0036_u32 as i32),
            TrashError::UnsupportedVolume
        );
        assert_eq!(
            classify_windows_trash_hr(0x8007_0005_u32 as i32),
            TrashError::PermissionDenied
        );
        assert_eq!(
            classify_windows_trash_hr(0x8027_0021_u32 as i32),
            TrashError::PermissionDenied
        );
        assert_eq!(
            classify_windows_trash_hr(0x8027_003F_u32 as i32),
            TrashError::PermissionDenied
        );
        assert_eq!(
            classify_windows_trash_hr(0x8027_0025_u32 as i32),
            TrashError::NotLocal
        );
        assert_eq!(
            classify_windows_trash_hr(0x8007_0002_u32 as i32),
            TrashError::Changed
        );
        assert_eq!(
            classify_windows_trash_hr(0x8027_0023_u32 as i32),
            TrashError::Changed
        );
        assert_eq!(
            classify_windows_trash_hr(0x8000_4005_u32 as i32),
            TrashError::Failed
        );

        #[cfg(target_os = "windows")]
        {
            use windows::Win32::UI::Shell::{
                COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC,
                COPYENGINE_E_ACCESSDENIED_READONLY, COPYENGINE_E_NET_DISCONNECT_SRC,
                COPYENGINE_E_PATH_NOT_FOUND_SRC, COPYENGINE_E_RECYCLE_BIN_NOT_FOUND,
                COPYENGINE_E_RECYCLE_FORCE_NUKE, COPYENGINE_E_RECYCLE_PATH_TOO_LONG,
                COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, COPYENGINE_E_RECYCLE_UNKNOWN_ERROR,
                COPYENGINE_E_REQUIRES_ELEVATION, COPYENGINE_E_SHARING_VIOLATION_DEST,
                COPYENGINE_E_SHARING_VIOLATION_SRC,
            };
            assert_eq!(
                classify_windows_trash_hr(COPYENGINE_E_SHARING_VIOLATION_SRC.0),
                TrashError::InUse
            );
            assert_eq!(
                classify_windows_trash_hr(COPYENGINE_E_SHARING_VIOLATION_DEST.0),
                TrashError::InUse
            );
            for hr in [
                COPYENGINE_E_RECYCLE_PATH_TOO_LONG,
                COPYENGINE_E_RECYCLE_SIZE_TOO_BIG,
                COPYENGINE_E_RECYCLE_BIN_NOT_FOUND,
                COPYENGINE_E_RECYCLE_FORCE_NUKE,
                COPYENGINE_E_RECYCLE_UNKNOWN_ERROR,
            ] {
                assert_eq!(
                    classify_windows_trash_hr(hr.0),
                    TrashError::UnsupportedVolume
                );
            }
            for hr in [
                COPYENGINE_E_REQUIRES_ELEVATION,
                COPYENGINE_E_ACCESS_DENIED_SRC,
                COPYENGINE_E_ACCESS_DENIED_DEST,
                COPYENGINE_E_ACCESSDENIED_READONLY,
            ] {
                assert_eq!(
                    classify_windows_trash_hr(hr.0),
                    TrashError::PermissionDenied
                );
            }
            assert_eq!(
                classify_windows_trash_hr(COPYENGINE_E_NET_DISCONNECT_SRC.0),
                TrashError::NotLocal
            );
            assert_eq!(
                classify_windows_trash_hr(COPYENGINE_E_PATH_NOT_FOUND_SRC.0),
                TrashError::Changed
            );
        }
    }

    #[test]
    fn macos_trash_error_classifier_maps_cocoa_and_posix_codes() {
        assert_eq!(
            classify_macos_trash_error_code(Some("NSCocoaErrorDomain"), 3328),
            TrashError::UnsupportedVolume
        );
        assert_eq!(
            classify_macos_trash_error_code(Some("NSCocoaErrorDomain"), 513),
            TrashError::PermissionDenied
        );
        assert_eq!(
            classify_macos_trash_error_code(Some("NSCocoaErrorDomain"), 642),
            TrashError::PermissionDenied
        );
        assert_eq!(
            classify_macos_trash_error_code(Some("NSCocoaErrorDomain"), 4),
            TrashError::Changed
        );
        assert_eq!(
            classify_macos_trash_error_code(Some("NSPOSIXErrorDomain"), 13),
            TrashError::PermissionDenied
        );
        assert_eq!(
            classify_macos_trash_error_code(Some("NSPOSIXErrorDomain"), 16),
            TrashError::InUse
        );
        assert_eq!(
            classify_macos_trash_error_code(Some("NSPOSIXErrorDomain"), 45),
            TrashError::UnsupportedVolume
        );
        assert_eq!(
            classify_macos_trash_error_code(Some("NSPOSIXErrorDomain"), 2),
            TrashError::Changed
        );
        assert_eq!(classify_macos_trash_error_code(None, 0), TrashError::Failed);
    }

    #[test]
    fn trash_local_photo_rejects_cancelled_and_replaced_files_without_touching_disk() {
        let dir = std::env::temp_dir().join(format!("iris-trash-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let photo = dir.join("sample.jpg");
        std::fs::write(&photo, b"\xFF\xD8\xFF\xD9").unwrap();
        let captured = LocalPhoto::capture(photo.clone(), None).unwrap();

        let cancelled = AtomicBool::new(true);
        assert_eq!(
            trash_local_photo(&captured, &cancelled),
            Err(TrashError::Cancelled)
        );
        assert!(photo.is_file(), "cancelled trash must keep original file");

        // Replace file with different bytes after capture -> FileVersion mismatch rejects cleanly.
        std::fs::write(&photo, b"\xFF\xD8\xFF\xE0\x00\x10JFIF\x00\xFF\xD9").unwrap();
        let active = AtomicBool::new(false);
        assert_eq!(
            trash_local_photo(&captured, &active),
            Err(TrashError::Changed)
        );
        assert!(photo.is_file(), "version-mismatched trash must keep file");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
