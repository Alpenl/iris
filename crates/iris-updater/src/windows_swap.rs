//! Native Windows in-place update swap helper.
//!
//! Replaces the legacy hidden-PowerShell swap script with a standalone, zero-DLL
//! Rust executable (`iris-updater.exe`) invoked with `--apply-swap`. Keeping all
//! swap, rollback, Inno execution, registry version sync, cache cleanup, and
//! Shell icon refresh logic in native Rust + Win32 APIs avoids spawning
//! `powershell.exe` / `csc.exe` and prevents security software (e.g. Huorong
//! "隐藏执行PowerShell") from blocking automated updates or test runs.

#[cfg(any(target_os = "windows", test))]
use std::path::Path;

#[cfg(target_os = "windows")]
use crate::delta::hex_encode;

/// Executable filename shipped next to `iris.exe` on Windows.
pub const WINDOWS_SWAP_HELPER_EXE: &str = "iris-updater.exe";

/// Required CLI flag so accidental double-clicks on `iris-updater.exe` exit cleanly
/// without reading environment variables or modifying files.
pub const WINDOWS_SWAP_APPLY_ARG: &str = "--apply-swap";

/// Prefix used when staging a detached copy of `iris-updater.exe` under `updates_root`
/// so the swapper can safely replace `app_dir/iris-updater.exe` in place.
pub const WINDOWS_HELPER_STAGE_PREFIX: &str = ".iris-updater-";

/// Generates a 128-bit random lowercase hex nonce for collision-free backup/stage paths.
#[cfg(target_os = "windows")]
pub(crate) fn random_nonce_hex() -> String {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 16];
    let rng = SystemRandom::new();
    if rng.fill(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes.copy_from_slice(&nanos.to_le_bytes());
    }
    hex_encode(&bytes)
}

/// Returns true when `name` is a staged temporary helper copy created under `updates_root`.
pub(crate) fn is_staged_helper_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(WINDOWS_HELPER_STAGE_PREFIX)
        && lower.ends_with(".exe")
        && lower.len() > WINDOWS_HELPER_STAGE_PREFIX.len() + 4
}

#[cfg(any(target_os = "windows", test))]
fn is_drive_prefix(b: &[u8]) -> bool {
    b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b.len() == 2 || matches!(b[2], b'\\' | b'/'))
}

/// Strips safe Win32 verbatim prefixes (`\\?\C:...` -> `C:...` and `\\?\UNC\server\share...`
/// -> `\\server\share...`) so volume comparisons, Inno Setup `/DIR="..."`, and registry
/// `InstallLocation` checks agree across canonicalized and standard Win32 paths.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn strip_windows_verbatim_prefix(path: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if is_drive_prefix(b) {
            return std::borrow::Cow::Borrowed(rest);
        }
        if b.len() >= 3
            && b[..3].eq_ignore_ascii_case(b"UNC")
            && (b.len() == 3 || matches!(b[3], b'\\' | b'/'))
        {
            let tail = rest[3..].trim_start_matches(['\\', '/']);
            return if tail.is_empty() {
                std::borrow::Cow::Borrowed(r"\\")
            } else {
                std::borrow::Cow::Owned(format!(r"\\{tail}"))
            };
        }
    }
    std::borrow::Cow::Borrowed(path)
}

/// Normalizes a directory path to a canonical trailing-backslash Win32 comparison form
/// with verbatim `\\?\` / `\\?\UNC\` stripped.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn canonical_dir_compare_key(normalized_path: &str) -> String {
    let stripped = strip_windows_verbatim_prefix(normalized_path.trim());
    let mut clean = stripped.trim_end_matches(['\\', '/']).replace('/', "\\");
    if !clean.is_empty() {
        clean.push('\\');
    }
    clean
}

/// Validates and formats silent Inno Setup arguments with a quoted `/DIR="..."` target,
/// stripping safe `\\?\` / `\\?\UNC\` prefixes and trimming trailing `\` so `\"` never
/// escapes the closing quote in Win32 command-line parsing.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn format_inno_arguments(dst: &Path) -> Result<String, String> {
    let raw = dst
        .to_str()
        .ok_or_else(|| "installation directory is not valid UTF-8".to_owned())?;
    if raw.is_empty() || raw.chars().any(|ch| matches!(ch, '"' | '\r' | '\n' | '\0')) {
        return Err(
            "installation directory contains unsupported control or quote characters".into(),
        );
    }
    let unprefixed = strip_windows_verbatim_prefix(raw.trim());
    if unprefixed.starts_with(r"\\?\") {
        return Err("installation directory uses an unsupported Win32 device namespace".into());
    }
    let cleaned = unprefixed.trim_end_matches(['\\', '/']);
    if is_unsafe_cache_root(cleaned) {
        return Err("installation directory cannot be an empty or bare volume root".into());
    }
    Ok(format!(
        "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /DIR=\"{cleaned}\""
    ))
}

/// Extracts the Windows volume root (e.g. `C:` or `\\server\share`) from a normalized path,
/// stripped of safe verbatim prefixes and trailing separators.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_volume_root(normalized_path: &str) -> String {
    let unprefixed = strip_windows_verbatim_prefix(normalized_path.trim());
    let trimmed = unprefixed.trim_end_matches(['\\', '/']);
    if is_drive_prefix(trimmed.as_bytes()) {
        return trimmed[..2].to_owned();
    }
    if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        if let Some(vol) = rest.split(['\\', '/']).find(|s| !s.is_empty()) {
            return format!(r"\\?\{vol}");
        }
        return r"\\?\".to_owned();
    }
    if let Some(rest) = trimmed.strip_prefix(r"\\") {
        let mut parts = rest.split(['\\', '/']).filter(|s| !s.is_empty());
        return match (parts.next(), parts.next()) {
            (Some(server), Some(share)) => format!(r"\\{server}\{share}"),
            (Some(server), None) => format!(r"\\{server}"),
            _ => r"\\".to_owned(),
        };
    }
    String::new()
}

/// Returns true if `normalized_path` is empty, relative `.` / `..`, or a filesystem volume root
/// that must never be recursively cleared.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn is_unsafe_cache_root(normalized_path: &str) -> bool {
    let unprefixed = strip_windows_verbatim_prefix(normalized_path.trim());
    let trimmed = unprefixed.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return true;
    }
    let root = windows_volume_root(trimmed);
    !root.is_empty() && trimmed.eq_ignore_ascii_case(&root)
}

/// Returns true when `candidate` is strictly inside `dir_with_trailing_sep` (case-insensitive).
#[cfg(any(target_os = "windows", test))]
pub(crate) fn path_within_dir_ci(candidate: &str, dir_with_trailing_sep: &str) -> bool {
    let cand_lc = candidate.to_ascii_lowercase();
    let dir_lc = dir_with_trailing_sep.to_ascii_lowercase();
    cand_lc.len() > dir_lc.len() && cand_lc.starts_with(&dir_lc)
}

/// Entrypoint invoked by `iris-updater.exe --apply-swap`.
pub fn run_windows_swap_helper() -> std::process::ExitCode {
    #[cfg(target_os = "windows")]
    {
        let code = win::run_from_env();
        let clamped = u8::try_from(code).unwrap_or(1);
        std::process::ExitCode::from(clamped)
    }
    #[cfg(not(target_os = "windows"))]
    {
        eprintln!("iris-updater swap helper is only supported on Windows");
        std::process::ExitCode::from(1)
    }
}

#[cfg(all(test, windows))]
pub(crate) use win::swap_probe;

#[cfg(target_os = "windows")]
mod win {
    use std::ffi::{OsStr, OsString};
    use std::fs;
    use std::io::{self, Read, Write};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::ptr;
    use std::thread;
    use std::time::{Duration, Instant};

    use ring::digest::{SHA256, digest};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_NOT_SAME_DEVICE,
        ERROR_SUCCESS, FILETIME, GetLastError, HANDLE, INVALID_HANDLE_VALUE, MAX_PATH,
        WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
        GetFullPathNameW, MOVEFILE_REPLACE_EXISTING, MoveFileExW, OPEN_EXISTING, SYNCHRONIZE,
        SetFileAttributesW, SetFileTime,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Shell::{
        CSIDL_APPDATA, CSIDL_DESKTOPDIRECTORY, CSIDL_PROGRAMS, SEE_MASK_FLAG_NO_UI,
        SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHCNE_ASSOCCHANGED, SHCNE_UPDATEITEM,
        SHCNF_FLUSH, SHCNF_IDLIST, SHCNF_PATHW, SHChangeNotify, SHELLEXECUTEINFOW,
        SHGetFolderPathW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

    use super::{
        canonical_dir_compare_key, format_inno_arguments, is_unsafe_cache_root, path_within_dir_ci,
        random_nonce_hex, strip_windows_verbatim_prefix, windows_volume_root,
    };
    use crate::delta::{ensure_no_symlink_ancestors, hex_encode, sanitize_delete_rel_path};
    use crate::{is_protected_inno_uninstaller_name, open_regular_nofollow};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const MAX_DELETE_LIST_BYTES: usize = 4 * 1024 * 1024;
    const INNO_UNINSTALL_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{D8B2D853-0F4D-490C-B55E-61F686D0C1E8}_is1";

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: `self.0` is an owned Win32 kernel handle opened by this module.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct OwnedRegKey(HKEY);

    impl Drop for OwnedRegKey {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned registry key opened via `RegOpenKeyExW`.
                unsafe {
                    RegCloseKey(self.0);
                }
            }
        }
    }

    struct SwapEnv {
        mode: String,
        target_pid: u32,
        wait_ticks: u32,
        src: PathBuf,
        dst: PathBuf,
        exe: PathBuf,
        stage: PathBuf,
        version: String,
        delete_bytes: usize,
        delete_sha256: String,
    }

    impl SwapEnv {
        fn from_process_env() -> Result<Self, String> {
            let req_str = |key: &str| -> Result<String, String> {
                std::env::var(key)
                    .map_err(|_| format!("missing required environment variable {key}"))
            };
            let req_path = |key: &str| -> Result<PathBuf, String> {
                std::env::var_os(key)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .ok_or_else(|| format!("missing required environment variable {key}"))
            };
            let mode = req_str("IRIS_UPD_MODE")?;
            if !matches!(mode.as_str(), "inno" | "portable" | "dir_delta") {
                return Err(format!("unsupported update mode: {mode}"));
            }
            let target_pid = req_str("IRIS_UPD_PID")?
                .parse::<u32>()
                .map_err(|_| "invalid IRIS_UPD_PID".to_owned())?;
            let wait_ticks = req_str("IRIS_UPD_WAIT_TICKS")?
                .parse::<u32>()
                .map_err(|_| "invalid IRIS_UPD_WAIT_TICKS".to_owned())?;
            let src = req_path("IRIS_UPD_SRC")?;
            let dst = req_path("IRIS_UPD_DST")?;
            let exe = req_path("IRIS_UPD_EXE")?;
            let stage = req_path("IRIS_UPD_STAGE")?;
            let version = std::env::var("IRIS_UPD_VERSION").unwrap_or_default();
            let delete_bytes = std::env::var("IRIS_UPD_DELETE_BYTES")
                .unwrap_or_else(|_| "0".to_owned())
                .parse::<usize>()
                .map_err(|_| "invalid IRIS_UPD_DELETE_BYTES".to_owned())?;
            if delete_bytes > MAX_DELETE_LIST_BYTES {
                return Err("IRIS_UPD_DELETE_BYTES exceeds 4 MiB safety limit".to_owned());
            }
            let delete_sha256 = std::env::var("IRIS_UPD_DELETE_SHA256").unwrap_or_default();
            Ok(Self {
                mode,
                target_pid,
                wait_ticks,
                src,
                dst,
                exe,
                stage,
                version,
                delete_bytes,
                delete_sha256,
            })
        }
    }

    enum SwapOp {
        DirBak { backup: PathBuf, target: PathBuf },
        DirNew { source: PathBuf, target: PathBuf },
        File { source: PathBuf, target: PathBuf },
    }

    fn to_wide_null(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
    }

    fn full_path(path: &Path) -> PathBuf {
        let wide = to_wide_null(path.as_os_str());
        // SAFETY: Query required buffer length with null output buffer.
        let required =
            unsafe { GetFullPathNameW(wide.as_ptr(), 0, ptr::null_mut(), ptr::null_mut()) };
        if required == 0 {
            return path.to_path_buf();
        }
        let mut buf = vec![0u16; required as usize + 1];
        // SAFETY: `buf` has capacity for `required + 1` UTF-16 code units.
        let written = unsafe {
            GetFullPathNameW(
                wide.as_ptr(),
                buf.len() as u32,
                buf.as_mut_ptr(),
                ptr::null_mut(),
            )
        };
        if written == 0 || written as usize >= buf.len() {
            return path.to_path_buf();
        }
        buf.truncate(written as usize);
        PathBuf::from(OsString::from_wide(&buf))
    }

    fn full_path_string(path: &Path) -> String {
        full_path(path).to_string_lossy().into_owned()
    }

    fn wait_for_pid_exit(pid: u32, wait_ticks: u32) -> bool {
        if pid == 0 {
            return true;
        }
        let wait_ms = wait_ticks.saturating_mul(100);
        // SAFETY: Win32 `OpenProcess` with `SYNCHRONIZE` returns a handle or null.
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if !handle.is_null() {
            let guard = OwnedHandle(handle);
            // SAFETY: Valid process handle owned by `guard`.
            let wait_res = unsafe { WaitForSingleObject(guard.0, wait_ms) };
            return wait_res == WAIT_OBJECT_0;
        }
        // SAFETY: Reads thread-local last error set by `OpenProcess`.
        let err = unsafe { GetLastError() };
        if err == ERROR_INVALID_PARAMETER {
            return true;
        }
        if err == ERROR_ACCESS_DENIED {
            let max_steps = wait_ticks.saturating_mul(2);
            for _ in 0..max_steps {
                if !is_pid_alive(pid) {
                    return true;
                }
                thread::sleep(Duration::from_millis(50));
            }
            return !is_pid_alive(pid);
        }
        !is_pid_alive(pid)
    }

    fn is_pid_alive(pid: u32) -> bool {
        // SAFETY: Queries process existence without mutating it.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            // SAFETY: Reads last error set by `OpenProcess`.
            let err = unsafe { GetLastError() };
            return err == ERROR_ACCESS_DENIED;
        }
        let guard = OwnedHandle(handle);
        let mut exit_code: u32 = 0;
        // SAFETY: Valid process handle owned by `guard`.
        let ok = unsafe { GetExitCodeProcess(guard.0, &mut exit_code) };
        const STILL_ACTIVE: u32 = 259;
        ok != 0 && exit_code == STILL_ACTIVE
    }

    fn clear_readonly_attr(path: &Path) {
        let wide = to_wide_null(path.as_os_str());
        // SAFETY: NUL-terminated UTF-16 path passed to `SetFileAttributesW`.
        unsafe {
            let _ = SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_NORMAL);
        }
    }

    fn is_reparse_point(path: &Path) -> bool {
        fs::symlink_metadata(path)
            .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    }

    fn nofollow_meta(path: &Path) -> Option<fs::Metadata> {
        fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
    }

    fn is_regular_file_nofollow(path: &Path) -> bool {
        nofollow_meta(path).is_some_and(|m| m.file_type().is_file())
    }

    fn is_real_dir_nofollow(path: &Path) -> bool {
        nofollow_meta(path).is_some_and(|m| m.file_type().is_dir())
    }

    fn move_file_replace(src: &Path, dst: &Path) -> io::Result<()> {
        let src_w = to_wide_null(src.as_os_str());
        let dst_w = to_wide_null(dst.as_os_str());
        // SAFETY: Both pointers are NUL-terminated UTF-16 buffers.
        let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) };
        if ok != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn move_or_copy_file(src: &Path, dst: &Path, use_move: bool) -> io::Result<()> {
        if let Some(parent) = dst.parent()
            && !parent.as_os_str().is_empty()
            && !parent.is_dir()
        {
            fs::create_dir_all(parent)?;
        }
        for attempt in 0..20 {
            let res: io::Result<()> = (|| {
                if let Ok(meta) = fs::symlink_metadata(dst)
                    && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                {
                    clear_readonly_attr(dst);
                }
                if use_move {
                    match move_file_replace(src, dst) {
                        Ok(()) => Ok(()),
                        Err(err) if err.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE as i32) => {
                            fs::copy(src, dst)?;
                            clear_readonly_attr(src);
                            fs::remove_file(src)?;
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    fs::copy(src, dst)?;
                    Ok(())
                }
            })();
            match res {
                Ok(()) => return Ok(()),
                Err(err) if attempt == 19 => return Err(err),
                Err(_) => thread::sleep(Duration::from_millis(25)),
            }
        }
        unreachable!()
    }

    fn move_dir_with_retry(src: &Path, dst: &Path) -> io::Result<()> {
        for attempt in 0..20 {
            match fs::rename(src, dst) {
                Ok(()) => return Ok(()),
                Err(err) if attempt == 19 => return Err(err),
                Err(_) => thread::sleep(Duration::from_millis(25)),
            }
        }
        unreachable!()
    }

    fn remove_empty_dirs(dir: &Path) -> io::Result<()> {
        if !is_real_dir_nofollow(dir) {
            return Ok(());
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if is_real_dir_nofollow(&path) {
                remove_empty_dirs(&path)?;
            }
        }
        if fs::read_dir(dir)?.next().is_none() {
            clear_readonly_attr(dir);
            fs::remove_dir(dir)?;
        }
        Ok(())
    }

    /// Recursively deletes a file or directory without following symlinks/junctions,
    /// clearing read-only attributes on non-reparse targets as needed.
    fn remove_entry_force(path: &Path) -> io::Result<()> {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        let attrs = meta.file_attributes();
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                return fs::remove_dir(path);
            }
            return fs::remove_file(path);
        }
        if meta.file_type().is_dir() {
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                remove_entry_force(&entry.path())?;
            }
            clear_readonly_attr(path);
            fs::remove_dir(path)
        } else {
            clear_readonly_attr(path);
            fs::remove_file(path)
        }
    }

    fn restore_tree_literal(src: &Path, dst: &Path, use_move: bool, ok: &mut bool) {
        if !is_real_dir_nofollow(src) {
            return;
        }
        if !dst.is_dir()
            && let Err(err) = fs::create_dir_all(dst)
        {
            *ok = false;
            eprintln!(
                "Rollback failed to create directory {}: {err}",
                dst.display()
            );
            return;
        }
        let entries = match fs::read_dir(src) {
            Ok(entries) => entries,
            Err(err) => {
                *ok = false;
                eprintln!("Rollback failed to list directory {}: {err}", src.display());
                return;
            }
        };
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if is_real_dir_nofollow(&path) {
                dirs.push(path);
            } else {
                files.push(path);
            }
        }
        for dir in dirs {
            if let Some(name) = dir.file_name() {
                restore_tree_literal(&dir, &dst.join(name), use_move, ok);
            }
        }
        for file in files {
            if let Some(name) = file.file_name() {
                let target = dst.join(name);
                if let Err(err) = move_or_copy_file(&file, &target, use_move) {
                    *ok = false;
                    eprintln!(
                        "Rollback failed to restore file {}: {err}",
                        target.display()
                    );
                }
            }
        }
    }

    fn apply_tree_fast(
        src: &Path,
        dst: &Path,
        bak: &Path,
        use_move: bool,
        swapped: &mut Vec<SwapOp>,
        dir_bak_root: &Path,
    ) -> io::Result<()> {
        if !dst.is_dir() {
            fs::create_dir_all(dst)?;
        }
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let path = entry.path();
            if is_real_dir_nofollow(&path) {
                dirs.push(path);
            } else {
                files.push(path);
            }
        }
        for dir in dirs {
            let Some(name) = dir.file_name() else {
                continue;
            };
            let target = dst.join(name);
            let bak_target = bak.join(name);
            let mut moved_dir = false;
            if use_move {
                let mut pushed_dir_bak = false;
                let attempt_res: io::Result<()> = (|| {
                    if target.is_dir() && !is_reparse_point(&target) {
                        let dir_bak = dir_bak_root.join(swapped.len().to_string());
                        fs::rename(&target, &dir_bak)?;
                        swapped.push(SwapOp::DirBak {
                            backup: dir_bak,
                            target: target.clone(),
                        });
                        pushed_dir_bak = true;
                    }
                    fs::rename(&dir, &target)?;
                    swapped.push(SwapOp::DirNew {
                        source: dir.clone(),
                        target: target.clone(),
                    });
                    Ok(())
                })();
                match attempt_res {
                    Ok(()) => moved_dir = true,
                    Err(_) => {
                        if pushed_dir_bak
                            && let Some(SwapOp::DirBak {
                                backup,
                                target: orig_target,
                            }) = swapped.last()
                            && backup.is_dir()
                            && !orig_target.exists()
                            && fs::rename(backup, orig_target).is_ok()
                        {
                            swapped.pop();
                        }
                    }
                }
            }
            if !moved_dir {
                apply_tree_fast(&dir, &target, &bak_target, use_move, swapped, dir_bak_root)?;
            }
        }
        for file in files {
            let Some(name) = file.file_name() else {
                continue;
            };
            let target = dst.join(name);
            let bak_target = bak.join(name);
            if is_regular_file_nofollow(&target) && !bak_target.exists() {
                move_or_copy_file(&target, &bak_target, use_move)?;
            }
            move_or_copy_file(&file, &target, use_move)?;
            swapped.push(SwapOp::File {
                source: file,
                target,
            });
        }
        Ok(())
    }

    fn probe_same_volume(dst: &Path, backup_dir: &Path, pid: u32, nonce: &str) -> bool {
        let dst_full = full_path_string(dst);
        let bak_full = full_path_string(backup_dir);
        let dst_root = windows_volume_root(&dst_full);
        let bak_root = windows_volume_root(&bak_full);
        let mut same_vol = !dst_root.is_empty() && dst_root.eq_ignore_ascii_case(&bak_root);
        if same_vol && dst.is_dir() {
            let probe_name = format!(".iris-vol-probe-{pid}-{nonce}");
            let probe_src = backup_dir.join(&probe_name);
            let probe_dst = dst.join(&probe_name);
            let probe_ok = (|| -> io::Result<()> {
                fs::write(&probe_src, b"1")?;
                fs::rename(&probe_src, &probe_dst)?;
                fs::remove_file(&probe_dst)?;
                Ok(())
            })()
            .is_ok();
            let _ = fs::remove_file(&probe_src);
            let _ = fs::remove_file(&probe_dst);
            if !probe_ok {
                same_vol = false;
            }
        }
        same_vol
    }

    fn apply_dir_delta_deletions(
        env: &SwapEnv,
        dst_full_with_sep: &str,
        file_backup_dir: &Path,
        same_vol: bool,
    ) -> Result<(), String> {
        if env.delete_bytes == 0 {
            return Ok(());
        }
        let list_path = env.stage.join("delete-list.txt");
        let file = open_regular_nofollow(&list_path).map_err(|e| {
            format!(
                "failed to open delta delete list {}: {e}",
                list_path.display()
            )
        })?;
        let mut bytes = Vec::with_capacity(env.delete_bytes.min(1024 * 1024));
        file.take(env.delete_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("failed to read delta delete list: {e}"))?;
        if bytes.len() != env.delete_bytes {
            return Err("Delta delete list size changed".into());
        }
        let actual = hex_encode(digest(&SHA256, &bytes).as_ref());
        if !actual.eq_ignore_ascii_case(&env.delete_sha256) {
            return Err("Delta delete list changed".into());
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| "Delta delete list is not valid UTF-8".to_owned())?;
        for rel in text.split('\n') {
            if rel.is_empty() {
                continue;
            }
            if sanitize_delete_rel_path(rel).is_none() {
                return Err(format!("Unsafe relative path in delta delete list: {rel}"));
            }
            let norm = rel.replace('/', "\\");
            if is_protected_inno_uninstaller_name(&norm) {
                continue;
            }
            let cand = full_path(&env.dst.join(&norm));
            if cand
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_protected_inno_uninstaller_name)
            {
                continue;
            }
            let cand_str = cand.to_string_lossy();
            if path_within_dir_ci(&cand_str, dst_full_with_sep)
                && ensure_no_symlink_ancestors(&env.dst, Path::new(&norm)).is_ok()
                && is_regular_file_nofollow(&cand)
            {
                let bak_path = file_backup_dir.join(&norm);
                move_or_copy_file(&cand, &bak_path, same_vol).map_err(|e| {
                    format!("failed to back up deleted file {}: {e}", cand.display())
                })?;
                if !same_vol {
                    clear_readonly_attr(&cand);
                    fs::remove_file(&cand).map_err(|e| {
                        format!("failed to delete obsolete file {}: {e}", cand.display())
                    })?;
                }
            }
        }
        Ok(())
    }

    fn apply_portable_dll_deletions(
        dst: &Path,
        file_backup_dir: &Path,
        same_vol: bool,
    ) -> Result<(), String> {
        let Ok(entries) = fs::read_dir(dst) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_regular_file_nofollow(&path) {
                continue;
            }
            let Some(name) = path.file_name() else {
                continue;
            };
            let is_dll = Path::new(name)
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"));
            if !is_dll {
                continue;
            }
            let bak_path = file_backup_dir.join(name);
            move_or_copy_file(&path, &bak_path, same_vol)
                .map_err(|e| format!("failed to back up DLL {}: {e}", path.display()))?;
            if !same_vol {
                clear_readonly_attr(&path);
                fs::remove_file(&path)
                    .map_err(|e| format!("failed to remove old DLL {}: {e}", path.display()))?;
            }
        }
        Ok(())
    }

    fn update_inno_uninstall_registry(dst: &Path, dst_full_with_sep: &str, version: &str) {
        let is_inno_dir = dst.join("unins000.exe").is_file() || dst.join("unins001.exe").is_file();
        if version.is_empty() || !is_inno_dir {
            return;
        }
        let subkey_w = to_wide_null(INNO_UNINSTALL_SUBKEY);
        let mut hkey: HKEY = ptr::null_mut();
        // SAFETY: Opens HKCU Uninstall key for reading/updating version metadata.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey_w.as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if status != ERROR_SUCCESS || hkey.is_null() {
            return;
        }
        let guard = OwnedRegKey(hkey);

        let dst_key = canonical_dir_compare_key(dst_full_with_sep);
        let loc_matches = match read_reg_sz(guard.0, "InstallLocation") {
            Some(inst_loc) if !inst_loc.trim().is_empty() => {
                let inst_full = full_path_string(Path::new(inst_loc.trim()));
                canonical_dir_compare_key(&inst_full).eq_ignore_ascii_case(&dst_key)
            }
            _ => true,
        };
        if !loc_matches {
            return;
        }
        write_reg_sz(guard.0, "DisplayVersion", version);
        write_reg_sz(guard.0, "DisplayName", &format!("Iris version {version}"));
    }

    fn read_reg_sz(hkey: HKEY, value_name: &str) -> Option<String> {
        let name_w = to_wide_null(value_name);
        let mut value_type: u32 = 0;
        let mut byte_len: u32 = 0;
        // SAFETY: First call queries required byte size.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                ptr::null(),
                &mut value_type,
                ptr::null_mut(),
                &mut byte_len,
            )
        };
        if status != ERROR_SUCCESS || value_type != REG_SZ || byte_len == 0 || byte_len > 65_536 {
            return None;
        }
        let mut buf = vec![0u8; byte_len as usize];
        // SAFETY: Buffer matches `byte_len` reported by `RegQueryValueExW`.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                ptr::null(),
                &mut value_type,
                buf.as_mut_ptr(),
                &mut byte_len,
            )
        };
        if status != ERROR_SUCCESS || value_type != REG_SZ {
            return None;
        }
        let utf16: Vec<u16> = buf[..byte_len as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .take_while(|&u| u != 0)
            .collect();
        Some(OsString::from_wide(&utf16).to_string_lossy().into_owned())
    }

    fn write_reg_sz(hkey: HKEY, value_name: &str, value: &str) {
        let name_w = to_wide_null(value_name);
        let val_w = to_wide_null(value);
        let byte_len = (val_w.len() * std::mem::size_of::<u16>()) as u32;
        // SAFETY: NUL-terminated UTF-16 string and exact byte count including NUL.
        unsafe {
            let _ = RegSetValueExW(
                hkey,
                name_w.as_ptr(),
                0,
                REG_SZ,
                val_w.as_ptr().cast::<u8>(),
                byte_len,
            );
        }
    }

    fn shell_execute(
        file: &Path,
        parameters: Option<&str>,
        working_dir: Option<&Path>,
        show: i32,
        wait_process: bool,
    ) -> Result<Option<u32>, String> {
        let file_w = to_wide_null(file.as_os_str());
        let params_w = parameters.map(to_wide_null);
        let dir_w = working_dir.map(|d| to_wide_null(d.as_os_str()));
        let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
        if wait_process {
            sei.fMask |= SEE_MASK_NOCLOSEPROCESS;
        }
        sei.lpFile = file_w.as_ptr();
        if let Some(ref p) = params_w {
            sei.lpParameters = p.as_ptr();
        }
        if let Some(ref d) = dir_w {
            sei.lpDirectory = d.as_ptr();
        }
        sei.nShow = show;

        // SAFETY: All pointers in `sei` remain valid for the duration of `ShellExecuteExW`.
        let ok = unsafe { ShellExecuteExW(&mut sei) };
        if ok == 0 {
            return Err(format!(
                "ShellExecuteExW failed: {}",
                io::Error::last_os_error()
            ));
        }
        if !wait_process {
            return Ok(None);
        }
        if sei.hProcess.is_null() {
            return Err("no process handle returned".into());
        }
        let guard = OwnedHandle(sei.hProcess);
        // SAFETY: Valid process handle owned by `guard`.
        unsafe {
            WaitForSingleObject(guard.0, INFINITE);
        }
        let mut exit_code: u32 = 1;
        // SAFETY: Valid process handle owned by `guard`.
        let got_code = unsafe { GetExitCodeProcess(guard.0, &mut exit_code) };
        if got_code == 0 {
            return Err(format!(
                "GetExitCodeProcess failed: {}",
                io::Error::last_os_error()
            ));
        }
        Ok(Some(exit_code))
    }

    fn clear_update_cache(cache_root: &Path) {
        let full_root_str = full_path_string(cache_root)
            .trim_end_matches(['\\', '/'])
            .to_owned();
        if is_unsafe_cache_root(&full_root_str) {
            eprintln!("Update cache cleanup skipped for unsafe root: {full_root_str}");
            return;
        }
        let full_root = PathBuf::from(&full_root_str);
        if !full_root.is_dir() {
            return;
        }
        let self_exe_full = std::env::current_exe().ok().map(|p| full_path_string(&p));
        let Ok(entries) = fs::read_dir(&full_root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("swap.log"))
            {
                continue;
            }
            if let Some(ref self_exe) = self_exe_full
                && strip_windows_verbatim_prefix(&full_path_string(&path))
                    .eq_ignore_ascii_case(&strip_windows_verbatim_prefix(self_exe))
            {
                // Our own staged helper executable stays image-locked until process exit;
                // the relaunched Iris instance removes it on startup via `cleanup_stale_updates`.
                continue;
            }
            let mut removed = false;
            for attempt in 0..5 {
                if remove_entry_force(&path).is_ok() {
                    removed = true;
                    break;
                }
                if attempt < 4 {
                    thread::sleep(Duration::from_millis(100));
                }
            }
            if !removed && fs::symlink_metadata(&path).is_ok() {
                eprintln!(
                    "Update cache entry preserved after cleanup retries: {}",
                    path.display()
                );
            }
        }
    }

    fn known_folder_path(csidl: u32) -> Option<PathBuf> {
        let mut buf = [0u16; MAX_PATH as usize + 1];
        // SAFETY: `buf` has at least `MAX_PATH` UTF-16 code units as required by `SHGetFolderPathW`.
        let hr = unsafe {
            SHGetFolderPathW(
                ptr::null_mut(),
                csidl as i32,
                ptr::null_mut(),
                0,
                buf.as_mut_ptr(),
            )
        };
        if hr < 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            return None;
        }
        Some(PathBuf::from(OsString::from_wide(&buf[..len])))
    }

    fn touch_file_mtime_now(path: &Path) {
        let wide = to_wide_null(path.as_os_str());
        // SAFETY: Opens existing file for attribute write with full sharing.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_WRITE_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return;
        }
        let guard = OwnedHandle(handle);
        let mut now = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        // SAFETY: `now` is a valid mutable `FILETIME` struct and `guard.0` is an open handle.
        unsafe {
            GetSystemTimeAsFileTime(&mut now);
            let _ = SetFileTime(guard.0, ptr::null(), ptr::null(), &now);
        }
    }

    fn refresh_shell_icons(exe: &Path) {
        let mut candidates = Vec::new();
        if let Some(programs) = known_folder_path(CSIDL_PROGRAMS) {
            candidates.push(programs.join(r"Iris\Iris.lnk"));
        }
        if let Some(desktop) = known_folder_path(CSIDL_DESKTOPDIRECTORY) {
            candidates.push(desktop.join("Iris.lnk"));
        }
        if let Some(appdata) = known_folder_path(CSIDL_APPDATA) {
            candidates
                .push(appdata.join(
                    r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar\Iris.lnk",
                ));
        }

        let mut existing_lnks = Vec::new();
        for lnk in candidates {
            if lnk.is_file() {
                touch_file_mtime_now(&lnk);
                existing_lnks.push(lnk);
            }
        }

        let path_flags = SHCNF_PATHW | SHCNF_FLUSH;
        let idlist_flags = SHCNF_IDLIST | SHCNF_FLUSH;
        if exe.is_file() {
            let exe_w = to_wide_null(exe.as_os_str());
            // SAFETY: NUL-terminated UTF-16 path with `SHCNF_PATHW`.
            unsafe {
                SHChangeNotify(
                    SHCNE_UPDATEITEM as i32,
                    path_flags,
                    exe_w.as_ptr().cast(),
                    ptr::null(),
                );
            }
        }
        for lnk in &existing_lnks {
            let lnk_w = to_wide_null(lnk.as_os_str());
            // SAFETY: NUL-terminated UTF-16 path with `SHCNF_PATHW`.
            unsafe {
                SHChangeNotify(
                    SHCNE_UPDATEITEM as i32,
                    path_flags,
                    lnk_w.as_ptr().cast(),
                    ptr::null(),
                );
            }
        }
        // SAFETY: Null item pointers with `SHCNF_IDLIST` flush association icon cache.
        unsafe {
            SHChangeNotify(
                SHCNE_ASSOCCHANGED as i32,
                idlist_flags,
                ptr::null(),
                ptr::null(),
            );
        }

        if let Some(system_root) = std::env::var_os("SystemRoot") {
            let ie4 = PathBuf::from(system_root).join(r"System32\ie4uinit.exe");
            if ie4.is_file()
                && let Ok(mut child) = Command::new(&ie4)
                    .arg("-show")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
            {
                let deadline = Instant::now() + Duration::from_secs(3);
                while Instant::now() < deadline {
                    if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }

    fn rollback_directory_swap(
        swapped: &[SwapOp],
        file_backup_dir: &Path,
        dst: &Path,
        same_vol: bool,
        backup_dir: &Path,
    ) {
        let mut rollback_ok = true;
        for op in swapped.iter().rev() {
            match op {
                SwapOp::DirNew { source, target } => {
                    if target.is_dir() {
                        if !source.exists() {
                            if let Err(err) = move_dir_with_retry(target, source) {
                                rollback_ok = false;
                                eprintln!(
                                    "Rollback failed to move staged directory back {}: {err}",
                                    target.display()
                                );
                            }
                        } else {
                            rollback_ok = false;
                            eprintln!(
                                "Rollback skipped staged directory because source still exists: {}",
                                source.display()
                            );
                        }
                    }
                }
                SwapOp::DirBak { backup, target } => {
                    if backup.is_dir() {
                        if target.is_dir() {
                            let _ = remove_empty_dirs(target);
                        }
                        if !target.exists() {
                            if let Err(err) = move_dir_with_retry(backup, target) {
                                rollback_ok = false;
                                eprintln!(
                                    "Rollback failed to restore backup directory {}: {err}",
                                    target.display()
                                );
                            }
                        } else {
                            rollback_ok = false;
                            eprintln!(
                                "Rollback could not restore backup directory because destination is non-empty: {}",
                                target.display()
                            );
                        }
                    }
                }
                SwapOp::File { source, target } => {
                    if same_vol {
                        if target.is_file()
                            && let Err(err) = move_or_copy_file(target, source, true)
                        {
                            rollback_ok = false;
                            eprintln!(
                                "Rollback failed to move staged file back {}: {err}",
                                target.display()
                            );
                        }
                    } else if target.is_file() {
                        clear_readonly_attr(target);
                        if let Err(err) = fs::remove_file(target) {
                            rollback_ok = false;
                            eprintln!(
                                "Rollback failed to remove copied file {}: {err}",
                                target.display()
                            );
                        }
                    }
                }
            }
        }
        restore_tree_literal(file_backup_dir, dst, same_vol, &mut rollback_ok);
        if backup_dir.exists() {
            if rollback_ok {
                let _ = remove_entry_force(backup_dir);
            } else {
                eprintln!(
                    "Rollback incomplete; original backup preserved at: {}",
                    backup_dir.display()
                );
            }
        }
    }

    pub(super) fn run_from_env() -> i32 {
        let sw = Instant::now();
        let env = match SwapEnv::from_process_env() {
            Ok(env) => env,
            Err(err) => {
                eprintln!("Update failed: {err}");
                return 1;
            }
        };

        println!(
            "Starting Windows update swap (mode={}, pid={}, dst={})",
            env.mode,
            env.target_pid,
            env.dst.display()
        );
        let _ = io::stdout().flush();

        if !wait_for_pid_exit(env.target_pid, env.wait_ticks) {
            eprintln!(
                "Update aborted: PID {} still running after {:.1} seconds; installation directory unchanged; staging directory: {}",
                env.target_pid,
                f64::from(env.wait_ticks) / 10.0,
                env.stage.display()
            );
            return 2;
        }
        println!("Old process exited ({} ms)", sw.elapsed().as_millis());
        let _ = io::stdout().flush();

        let backup_root = env
            .stage
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(&env.stage)
            .to_path_buf();
        let pid = std::process::id();
        let swap_nonce = random_nonce_hex();
        let mut backup_dir: Option<PathBuf> = None;

        if env.mode == "inno" {
            let params = match format_inno_arguments(&env.dst) {
                Ok(params) => params,
                Err(err) => {
                    eprintln!(
                        "Inno installer failed to start ({err}); staging directory preserved: {}",
                        env.stage.display()
                    );
                    return 3;
                }
            };
            println!("Running Inno installer: {}", env.src.display());
            let _ = io::stdout().flush();
            match shell_execute(&env.src, Some(&params), None, SW_HIDE, true) {
                Ok(Some(0)) => {
                    println!("Inno installer exited with code: 0");
                }
                Ok(Some(code)) => {
                    println!("Inno installer exited with code: {code}");
                    eprintln!(
                        "Inno installer failed with exit code {code}; staging directory preserved: {}",
                        env.stage.display()
                    );
                    return 3;
                }
                Ok(None) => {
                    eprintln!(
                        "Inno installer failed to start (no process handle); staging directory preserved: {}",
                        env.stage.display()
                    );
                    return 3;
                }
                Err(err) => {
                    eprintln!(
                        "Inno installer failed to start ({err}); staging directory preserved: {}",
                        env.stage.display()
                    );
                    return 3;
                }
            }
        } else {
            let dir_result: Result<PathBuf, String> = (|| {
                let bak = backup_root.join(format!(".iris-backup-{pid}-{swap_nonce}"));
                if bak.exists() || fs::symlink_metadata(&bak).is_ok() {
                    return Err(format!(
                        "Update aborted: backup directory already exists: {}",
                        bak.display()
                    ));
                }
                let file_backup_dir = bak.join("f");
                let dir_backup_dir = bak.join("d");
                fs::create_dir_all(&file_backup_dir).map_err(|e| {
                    format!(
                        "failed to create backup directory {}: {e}",
                        file_backup_dir.display()
                    )
                })?;
                fs::create_dir_all(&dir_backup_dir).map_err(|e| {
                    format!(
                        "failed to create backup directory {}: {e}",
                        dir_backup_dir.display()
                    )
                })?;
                let mut dst_full_with_sep = full_path_string(&env.dst)
                    .trim_end_matches(['\\', '/'])
                    .to_owned();
                dst_full_with_sep.push('\\');
                let same_vol = probe_same_volume(&env.dst, &bak, pid, &swap_nonce);
                let mut swapped = Vec::new();
                let apply_res: Result<(), String> = (|| {
                    if !env.src.is_dir() {
                        return Err(format!(
                            "Staged payload directory missing: {}",
                            env.src.display()
                        ));
                    }
                    if env.mode == "dir_delta" {
                        apply_dir_delta_deletions(
                            &env,
                            &dst_full_with_sep,
                            &file_backup_dir,
                            same_vol,
                        )?;
                    } else {
                        apply_portable_dll_deletions(&env.dst, &file_backup_dir, same_vol)?;
                    }
                    apply_tree_fast(
                        &env.src,
                        &env.dst,
                        &file_backup_dir,
                        same_vol,
                        &mut swapped,
                        &dir_backup_dir,
                    )
                    .map_err(|e| format!("failed to replace payload files: {e}"))?;
                    Ok(())
                })();
                if let Err(err) = apply_res {
                    rollback_directory_swap(&swapped, &file_backup_dir, &env.dst, same_vol, &bak);
                    return Err(err);
                }
                println!(
                    "Payload swap completed ({} ms, sameVol={same_vol})",
                    sw.elapsed().as_millis()
                );
                if env.mode == "dir_delta" {
                    update_inno_uninstall_registry(&env.dst, &dst_full_with_sep, &env.version);
                }
                Ok(bak)
            })();
            match dir_result {
                Ok(bak) => backup_dir = Some(bak),
                Err(err) => {
                    if env.mode == "portable" {
                        eprintln!(
                            "Portable update failed: {err}; installation directory may be incomplete; staged package path: {}; download the full package again from the release page.",
                            env.stage.display()
                        );
                    } else {
                        eprintln!(
                            "Update failed: {err}; staged package path: {}",
                            env.stage.display()
                        );
                    }
                    return 1;
                }
            }
        }

        let cleanup_stage = if env.stage.is_dir() {
            let candidate = backup_root.join(format!(".iris-stage-{pid}-{swap_nonce}"));
            if fs::rename(&env.stage, &candidate).is_ok() {
                Some(candidate)
            } else {
                Some(env.stage.clone())
            }
        } else {
            None
        };

        println!(
            "Relaunching updated application: {} ({} ms)",
            env.exe.display(),
            sw.elapsed().as_millis()
        );
        let _ = io::stdout().flush();

        if let Err(err) = shell_execute(&env.exe, None, Some(&env.dst), SW_SHOWNORMAL, false) {
            eprintln!("Update relaunch failed: {err}");
            return 1;
        }

        if let Some(ref bak) = backup_dir
            && bak.exists()
        {
            let _ = remove_entry_force(bak);
        }
        if let Some(ref stage_to_clean) = cleanup_stage {
            for attempt in 0..5 {
                if !stage_to_clean.exists() {
                    break;
                }
                let _ = remove_entry_force(stage_to_clean);
                if stage_to_clean.exists() && attempt < 4 {
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
        clear_update_cache(&backup_root);

        if env.mode != "inno" {
            refresh_shell_icons(&env.exe);
        }

        let _ = io::stdout().flush();
        0
    }

    // Exercise the native portable replacement and relaunch without running
    // refresh_shell_icons, which also touches the signed-in user's shortcuts.
    #[cfg(test)]
    pub(crate) fn swap_probe(exe: &Path, staged: &crate::StagedUpdate, report: &Path) {
        let dst = exe.parent().unwrap();
        let root = staged.staging_dir.parent().unwrap();
        let bak = root.join("backup");
        let bak_files = bak.join("f");
        let bak_dirs = bak.join("d");
        fs::create_dir_all(&bak_files).unwrap();
        fs::create_dir_all(&bak_dirs).unwrap();
        let mut swapped = Vec::new();
        apply_portable_dll_deletions(dst, &bak_files, true).unwrap();
        apply_tree_fast(
            &staged.payload_path,
            dst,
            &bak_files,
            true,
            &mut swapped,
            &bak_dirs,
        )
        .unwrap();
        let argument = format!("\"{}\"", report.display());
        assert_eq!(
            shell_execute(exe, Some(&argument), Some(dst), SW_HIDE, true).unwrap(),
            Some(0)
        );
        clear_update_cache(root);
    }

    #[cfg(test)]
    mod win_tests {
        use super::*;

        #[test]
        fn portable_swap_preserves_portable_data_directory_untouched() {
            let root = std::env::temp_dir()
                .join(format!("iris-portable-swap-keep-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let src = root.join("src");
            let dst = root.join("dst");
            let bak_f = root.join("bak/f");
            let bak_d = root.join("bak/d");
            fs::create_dir_all(&src).unwrap();
            fs::create_dir_all(dst.join("portable_data/plugins-v2")).unwrap();
            fs::create_dir_all(&bak_f).unwrap();
            fs::create_dir_all(&bak_d).unwrap();

            fs::write(dst.join("iris.exe"), b"old-exe").unwrap();
            fs::write(dst.join("obsolete.dll"), b"old-dll").unwrap();
            fs::write(dst.join("portable_data/settings.conf"), b"speed = 1.50\n").unwrap();
            fs::write(
                dst.join("portable_data/plugins-v2/user.txt"),
                b"keep-plugin",
            )
            .unwrap();

            fs::write(src.join("iris.exe"), b"new-exe").unwrap();
            fs::write(src.join("fresh.dll"), b"new-dll").unwrap();

            let mut swapped = Vec::new();
            apply_portable_dll_deletions(&dst, &bak_f, true).unwrap();
            apply_tree_fast(&src, &dst, &bak_f, true, &mut swapped, &bak_d).unwrap();

            assert_eq!(fs::read(dst.join("iris.exe")).unwrap(), b"new-exe");
            assert_eq!(fs::read(dst.join("fresh.dll")).unwrap(), b"new-dll");
            assert!(!dst.join("obsolete.dll").exists());
            assert_eq!(
                fs::read(dst.join("portable_data/settings.conf")).unwrap(),
                b"speed = 1.50\n"
            );
            assert_eq!(
                fs::read(dst.join("portable_data/plugins-v2/user.txt")).unwrap(),
                b"keep-plugin"
            );

            let _ = fs::remove_dir_all(&root);
        }

        #[test]
        fn remove_entry_force_unlinks_ntfs_junction_without_following_or_clearing_target_attrs() {
            let root =
                std::env::temp_dir().join(format!("iris-reparse-unlink-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let external = root.join("external_target");
            let stage = root.join("stage");
            fs::create_dir_all(&external).unwrap();
            fs::create_dir_all(&stage).unwrap();

            let sentinel = external.join("keep.txt");
            fs::write(&sentinel, b"precious").unwrap();

            // Mark `external` directory as read-only (`FILE_ATTRIBUTE_READONLY = 0x1`) to prove
            // `remove_entry_force` never invokes `SetFileAttributesW` across the junction target.
            let ext_w = to_wide_null(external.as_os_str());
            unsafe {
                let _ = SetFileAttributesW(ext_w.as_ptr(), FILE_ATTRIBUTE_DIRECTORY | 0x1);
            }
            let junction = stage.join("linked_dir");
            let status = Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&junction)
                .arg(&external)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "mklink /J failed");

            remove_entry_force(&stage).unwrap();
            assert!(fs::symlink_metadata(&stage).is_err());
            assert_eq!(fs::read(&sentinel).unwrap(), b"precious");
            let target_attrs = fs::symlink_metadata(&external).unwrap().file_attributes();
            assert_ne!(
                target_attrs & 0x1,
                0,
                "target directory read-only attribute must not be cleared through junction"
            );

            clear_readonly_attr(&external);
            let _ = fs::remove_dir_all(&root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::is_protected_inno_uninstaller_name;

    #[test]
    fn protected_inno_uninstaller_names_are_case_insensitive() {
        for protected in [
            "unins000.exe",
            "UNINS000.EXE",
            "unins000.dat",
            "unins001.exe",
            "Unins001.Dat",
            "unins000.exe.",
            "unins000.exe ",
        ] {
            assert!(is_protected_inno_uninstaller_name(protected), "{protected}");
        }
        for normal in [
            "iris.exe",
            "iris-updater.exe",
            "unins002.exe",
            "foo\\unins000.exe",
        ] {
            assert!(!is_protected_inno_uninstaller_name(normal), "{normal}");
        }
    }

    #[test]
    fn staged_helper_filename_matching_is_strict() {
        assert!(is_staged_helper_filename(".iris-updater-1234-abcdef.exe"));
        assert!(is_staged_helper_filename(".IRIS-UPDATER-1-2.EXE"));
        assert!(!is_staged_helper_filename(".iris-updater-.exe"));
        assert!(!is_staged_helper_filename("iris-updater.exe"));
        assert!(!is_staged_helper_filename("swap.log"));
        assert!(!is_staged_helper_filename("v0.0.55"));
    }

    #[test]
    fn cache_root_safety_guard_and_volume_root_handle_verbatim_drive_and_unc_roots() {
        for unsafe_root in [
            "",
            " ",
            ".",
            "..",
            r"C:",
            r"C:\",
            r"c:/",
            r"\\?\C:",
            r"\\?\C:\",
            r"\\server",
            r"\\server\share",
            r"\\server\share\",
            r"\\?\UNC\server\share",
            r"\\?\UNC\server\share\",
            r"\\?\unc\server\share\",
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\",
        ] {
            assert!(is_unsafe_cache_root(unsafe_root), "{unsafe_root:?}");
        }
        for safe_root in [
            r"C:\Users\Alice\AppData\Roaming\Iris\updates",
            r"\\?\C:\Users\Alice\AppData\Roaming\Iris\updates",
            r"\\server\share\Iris\updates",
            r"\\?\UNC\server\share\Iris\updates",
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\Iris\updates",
        ] {
            assert!(!is_unsafe_cache_root(safe_root), "{safe_root:?}");
        }

        // Same-volume comparison normalizes verbatim `\\?\C:` to `C:` and `\\?\UNC\...` to `\\...`.
        assert_eq!(
            windows_volume_root(r"\\?\C:\Program Files\Iris"),
            windows_volume_root(r"C:\Users\Alice\AppData\Roaming\Iris")
        );
        assert_eq!(
            windows_volume_root(r"\\?\UNC\nas\apps\Iris"),
            windows_volume_root(r"\\nas\apps\Iris\updates")
        );
        assert!(
            canonical_dir_compare_key(r"\\?\C:\Users\Alice\AppData\Local\Programs\Iris")
                .eq_ignore_ascii_case(&canonical_dir_compare_key(
                    r"C:\Users\Alice\AppData\Local\Programs\Iris\"
                ))
        );
    }

    #[test]
    fn format_inno_arguments_strips_verbatim_trims_trailing_slash_and_rejects_injection_chars() {
        let formatted = format_inno_arguments(Path::new(r"C:\Program Files\Iris [Media]")).unwrap();
        assert_eq!(
            formatted,
            r#"/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /DIR="C:\Program Files\Iris [Media]""#
        );
        // Trailing backslashes and safe verbatim `\\?\C:\` / `\\?\UNC\` prefixes must never
        // produce `\"` before the closing quote or pass `\\?\` to Inno Setup.
        assert_eq!(
            format_inno_arguments(Path::new(r"\\?\C:\Program Files\Iris\")).unwrap(),
            r#"/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /DIR="C:\Program Files\Iris""#
        );
        assert_eq!(
            format_inno_arguments(Path::new(r"\\?\UNC\nas\apps\Iris\")).unwrap(),
            r#"/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /DIR="\\nas\apps\Iris""#
        );
        for bad in [
            "",
            r"C:\",
            r"\\?\C:\",
            r"\\server\share\",
            "C:\\bad\"quote",
            "C:\\bad\nline",
            "C:\\bad\rline",
        ] {
            assert!(format_inno_arguments(Path::new(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn path_within_dir_ci_checks_strict_prefix_containment() {
        assert!(path_within_dir_ci(
            r"C:\Apps\Iris\compliance\LICENSE",
            r"C:\apps\iris\"
        ));
        assert!(!path_within_dir_ci(
            r"C:\Apps\Iris2\iris.exe",
            r"C:\Apps\Iris\"
        ));
        assert!(!path_within_dir_ci(r"C:\Apps\Iris\", r"C:\Apps\Iris\"));
    }
}
