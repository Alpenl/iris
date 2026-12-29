//! No UNC, device namespace, redirected drive, junction or alternate stream.
//! Inspect ancestors from the drive down before opening the next component.
use super::require;
use std::{
    fs::OpenOptions,
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_ADD_FILE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FileIdInfo,
        GetDriveTypeW, GetFileInformationByHandleEx, GetVolumeInformationByHandleW,
        QueryDosDeviceW,
    },
    System::{
        SystemServices::FILE_READ_ONLY_VOLUME,
        WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE},
    },
};

fn drive(path: &Path) -> Option<[u16; 4]> {
    let text = path.to_str()?;
    let name = text.strip_prefix(r"\\?\").unwrap_or(text);
    let [letter, b':', b'\\', ..] = name.as_bytes() else {
        return None;
    };
    if !letter.is_ascii_alphabetic()
        || name.encode_utf16().count() > 32_767
        || name[3..].contains([':', '\0', '/'])
        || name[3..].split('\\').any(|part| part.ends_with(['.', ' ']))
    {
        return None;
    }
    Some([u16::from(*letter), b':' as u16, b'\\' as u16, 0])
}

fn local_volume(target: &str) -> bool {
    target
        .strip_prefix(r"\Device\HarddiskVolume")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

pub(in crate::startup::forward) fn local(path: &Path) -> bool {
    let Some(root) = drive(path) else {
        return false;
    };
    // Inspect the DOS device namespace before following a drive mapping.
    // No UNC, redirector or SUBST target is probed, even to ask its type.
    let drive = [root[0], root[1], 0];
    let mut mapping = [0u16; 512];
    // SAFETY: a terminated drive name and a buffer measured in code units.
    let n = unsafe { QueryDosDeviceW(drive.as_ptr(), mapping.as_mut_ptr(), mapping.len() as u32) };
    let Some(first) = mapping[..n as usize].split(|unit| *unit == 0).next() else {
        return false;
    };
    if !String::from_utf16(first).is_ok_and(|target| local_volume(&target)) {
        return false;
    }
    // SAFETY: root contains a single drive letter, colon, slash and NUL.
    if !matches!(
        unsafe { GetDriveTypeW(root.as_ptr()) },
        DRIVE_FIXED | DRIVE_REMOVABLE
    ) {
        return false;
    }
    path.ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .all(|part| {
            part.symlink_metadata()
                .is_ok_and(|meta| meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
        })
}

/// Use the directory object's volume and file ID, never a path in the
/// pipe name. The same check binds the peer to the installed executable.
pub(super) fn object(path: &Path, directory: bool) -> io::Result<(u64, u128)> {
    inspect(path, directory, 0)
}

/// Test the profile's actual directory access without creating a probe.
pub(in crate::startup::forward) fn writable(path: &Path) -> bool {
    inspect(path, true, FILE_ADD_FILE).is_ok()
}

fn inspect(path: &Path, directory: bool, extra_access: u32) -> io::Result<(u64, u128)> {
    require(local(path))?;
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | extra_access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    require(
        meta.is_dir() == directory && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
    )?;
    let handle = file.as_raw_handle();
    if directory {
        let mut flags = 0;
        // SAFETY: the directory stays open. Only the flags output is used.
        let ok = unsafe {
            GetVolumeInformationByHandleW(
                handle,
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                null_mut(),
                0,
            )
        };
        require(ok != 0 && flags & FILE_READ_ONLY_VOLUME == 0)?;
    }
    let mut id = FILE_ID_INFO::default();
    // SAFETY: FileIdInfo requires precisely FILE_ID_INFO and its byte size.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut id).cast(),
            size_of_val(&id) as u32,
        )
    };
    let index = u128::from_le_bytes(id.FileId.Identifier);
    require(ok != 0 && index != 0)?;
    Ok((id.VolumeSerialNumber, index))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_direct_local_disk_mappings_can_be_probed() {
        assert!(local_volume(r"\Device\HarddiskVolume23"));
        for mapping in [
            r"\Device\Mup\server\share",
            r"\Device\LanmanRedirector\server\share",
            r"\??\C:\substituted",
            r"\Device\HarddiskVolume1\junction",
            r"\Device\HarddiskVolume",
            "",
        ] {
            assert!(!local_volume(mapping));
        }
    }

    #[test]
    fn reject_remote_and_device_paths_before_any_filesystem_operation() {
        for name in [
            r"\\server\share\a.wav",
            r"\\?\UNC\server\share\a.wav",
            r"\\.\pipe\open",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\a.mp4",
            r"C:\a.mp4:other",
            r"C:\..\a.mp4",
            r"C:relative.mp4",
            "https://example.invalid/a.mp4",
        ] {
            assert!(drive(Path::new(name)).is_none());
        }
        for name in [r"C:\clips\中文 1.mp4", r"\\?\D:\media\a.wav"] {
            assert!(drive(Path::new(name)).is_some());
        }
    }
}
