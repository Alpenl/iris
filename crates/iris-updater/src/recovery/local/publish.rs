//! Publish a whole generation exactly once. Unix rename can silently replace
//! an existing empty directory. Use the host's exclusive operation instead.
use super::{Failure, Result, checked_root, sync_dir};
use std::{io, path::Path};

pub(super) fn publish(source: &Path, target: &Path) -> Result<()> {
    checked_root(source)?;
    let parent = target.parent().ok_or(Failure::InvalidRecord)?;
    checked_root(parent)?;
    move_new(source, target).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => Failure::Replay,
        _ => e.into(),
    })?;
    sync_dir(parent)?;
    sync_dir(source.parent().ok_or(Failure::InvalidRecord)?)
}

#[cfg(unix)]
fn move_new(source: &Path, target: &Path) -> io::Result<()> {
    use iris_base::fs_util;
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, io::AsRawFd},
    };
    let selected = |path: &Path| {
        let parent = fs_util::open_directory(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let name = CString::new(
            path.file_name()
                .ok_or(io::ErrorKind::InvalidInput)?
                .as_bytes(),
        )?;
        Ok::<_, io::Error>((parent, name))
    };
    let (from, old) = selected(source)?;
    let (to, new) = selected(target)?;
    // SAFETY: both parent descriptors and NUL-terminated leaf names are
    // alive for this call. Unsupported volumes must fail without fallback.
    let result = unsafe {
        #[cfg(target_os = "macos")]
        {
            libc::renameatx_np(
                from.as_raw_fd(),
                old.as_ptr(),
                to.as_raw_fd(),
                new.as_ptr(),
                libc::RENAME_EXCL,
            )
        }
        #[cfg(target_os = "linux")]
        {
            libc::renameat2(
                from.as_raw_fd(),
                old.as_ptr(),
                to.as_raw_fd(),
                new.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        }
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
fn move_new(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let from = wide(source);
    let to = wide(target);
    // SAFETY: both absolute paths are NUL-terminated and held for the call.
    // Do not request replacement or a cross-volume copy.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
