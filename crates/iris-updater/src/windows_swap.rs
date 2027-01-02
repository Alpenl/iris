//! Native Windows in-place update swap helper.
//!
//! Replaces the legacy hidden-PowerShell swap script with a standalone, zero-DLL
//! Rust executable (`iris-updater.exe`) invoked with `--apply-swap`. Keeping all
//! swap, rollback, Inno execution, registry version sync, cache cleanup, and
//! Shell icon refresh logic in native Rust + Win32 APIs avoids spawning
//! `powershell.exe` / `csc.exe` and prevents security software (e.g. Huorong
//! "隐藏执行PowerShell") from blocking automated updates or test runs.

#[cfg(any(target_os = "windows", test))]
use std::path::{Path, PathBuf};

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

/// Returns `true` only when the HKCU Inno Setup uninstall key's `InstallLocation`
/// is present, non-empty, and resolves to the same canonical directory as `dst_full`.
/// Missing, blank, or non-`REG_SZ` values fail closed (`false`) so an unrelated copy
/// containing `unins000.exe` never overwrites another installation's uninstall metadata.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn inno_install_location_matches(
    install_location: Option<&str>,
    dst_full: &str,
    resolve_full: impl FnOnce(&str) -> String,
) -> bool {
    let Some(raw) = install_location.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let inst_full = resolve_full(raw);
    if inst_full.trim().is_empty() {
        return false;
    }
    canonical_dir_compare_key(&inst_full).eq_ignore_ascii_case(&canonical_dir_compare_key(dst_full))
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

#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SwapMode {
    Inno,
    Portable,
    DirDelta,
}

#[cfg(any(target_os = "windows", test))]
impl SwapMode {
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "inno" => Ok(Self::Inno),
            "portable" => Ok(Self::Portable),
            "dir_delta" => Ok(Self::DirDelta),
            _ => Err(format!("unsupported update mode: {raw}")),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Inno => "inno",
            Self::Portable => "portable",
            Self::DirDelta => "dir_delta",
        }
    }
}

#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SwapOp {
    DirBak { backup: PathBuf, target: PathBuf },
    DirNew { source: PathBuf, target: PathBuf },
    File { source: PathBuf, target: PathBuf },
}

/// Rebases staged `DirNew`/`File` source paths from `stage_dir` to `active_stage_dir`
/// when a relaunch failure could not rename the hidden `.iris-stage-*` directory back
/// to `stage_dir`, so rollback still vacates `dst` and restores the backup cleanly.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn rebase_swap_ops_for_stage(
    swapped: &mut [SwapOp],
    stage_dir: &Path,
    active_stage_dir: &Path,
) {
    if stage_dir == active_stage_dir {
        return;
    }
    for op in swapped {
        let source = match op {
            SwapOp::DirNew { source, .. } | SwapOp::File { source, .. } => source,
            SwapOp::DirBak { .. } => continue,
        };
        if let Ok(rel) = source.strip_prefix(stage_dir) {
            *source = active_stage_dir.join(rel);
        }
    }
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AppliedDirSwap {
    pub(crate) backup_dir: PathBuf,
    pub(crate) file_backup_dir: PathBuf,
    pub(crate) dst_full_with_sep: String,
    pub(crate) same_vol: bool,
    pub(crate) swapped: Vec<SwapOp>,
}

#[cfg(any(target_os = "windows", test))]
pub(crate) struct SwapTxContext<'a> {
    pub(crate) mode: SwapMode,
    pub(crate) target_pid: u32,
    pub(crate) wait_ticks: u32,
    pub(crate) stage: &'a Path,
}

#[cfg(any(target_os = "windows", test))]
pub(crate) trait SwapTxOps {
    fn wait_for_old_pid(&mut self, pid: u32, wait_ticks: u32) -> bool;
    fn run_inno_installer(&mut self) -> Result<(), String>;
    fn apply_dir_swap(&mut self) -> Result<AppliedDirSwap, String>;
    fn hide_stage_for_relaunch(&mut self) -> Option<PathBuf>;
    fn restore_hidden_stage(&mut self, cleanup_stage: &Path) -> bool;
    /// `None` means the process was still running when the launch check timed out.
    /// A signaled process must supply its exit code. Unobservable launches fail.
    fn relaunch_updated_app(&mut self) -> Result<Option<u32>, String>;
    fn rollback_dir_swap(&mut self, applied: AppliedDirSwap);
    fn update_inno_uninstall_registry(&mut self, dst_full_with_sep: &str);
    fn cleanup_committed(&mut self, backup_dir: Option<&Path>, cleanup_stage: Option<&Path>);
    fn refresh_shell_icons(&mut self);
}

/// Platform-independent transaction coordinator for the Windows in-place swap helper.
///
/// Guarantees:
/// - `update_inno_uninstall_registry` is NEVER called before relaunch succeeds.
/// - If relaunch fails in `portable` or `dir_delta` mode, the hidden staging directory is
///   restored first and `rollback_dir_swap` restores the last known-good version from backup.
/// - Backups, staging caches, and Shell icon refreshes only run after relaunch succeeds.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn execute_swap_transaction(ctx: &SwapTxContext<'_>, ops: &mut impl SwapTxOps) -> i32 {
    if !ops.wait_for_old_pid(ctx.target_pid, ctx.wait_ticks) {
        eprintln!(
            "Update aborted: PID {} still running after {:.1} seconds; installation directory unchanged; staging directory: {}",
            ctx.target_pid,
            f64::from(ctx.wait_ticks) / 10.0,
            ctx.stage.display()
        );
        return 2;
    }

    let applied = match ctx.mode {
        SwapMode::Inno => {
            if let Err(err) = ops.run_inno_installer() {
                eprintln!(
                    "{err}; staging directory preserved: {}",
                    ctx.stage.display()
                );
                return 3;
            }
            None
        }
        SwapMode::Portable | SwapMode::DirDelta => match ops.apply_dir_swap() {
            Ok(applied) => Some(applied),
            Err(err) => {
                if ctx.mode == SwapMode::Portable {
                    eprintln!(
                        "Portable update failed: {err}; installation directory may be incomplete; staged package path: {}; download the full package again from the release page.",
                        ctx.stage.display()
                    );
                } else {
                    eprintln!(
                        "Update failed: {err}; staged package path: {}",
                        ctx.stage.display()
                    );
                }
                return 1;
            }
        },
    };

    let cleanup_stage = ops.hide_stage_for_relaunch();

    let launch_error = match ops.relaunch_updated_app() {
        Ok(None | Some(0)) => None,
        Ok(Some(code)) => Some(format!(
            "relaunched process terminated immediately with status 0x{code:08X}"
        )),
        Err(err) => Some(err),
    };
    if let Some(err) = launch_error {
        eprintln!("Update relaunch failed: {err}");
        let active_stage = match cleanup_stage.as_deref() {
            Some(hidden) if hidden != ctx.stage => {
                if ops.restore_hidden_stage(hidden) {
                    ctx.stage.to_path_buf()
                } else {
                    eprintln!("Staging directory preserved at: {}", hidden.display());
                    hidden.to_path_buf()
                }
            }
            _ => ctx.stage.to_path_buf(),
        };
        if let Some(mut applied) = applied {
            rebase_swap_ops_for_stage(&mut applied.swapped, ctx.stage, &active_stage);
            ops.rollback_dir_swap(applied);
        }
        return 1;
    }

    if ctx.mode == SwapMode::DirDelta
        && let Some(ref applied) = applied
    {
        ops.update_inno_uninstall_registry(&applied.dst_full_with_sep);
    }

    ops.cleanup_committed(
        applied.as_ref().map(|a| a.backup_dir.as_path()),
        cleanup_stage.as_deref(),
    );

    if ctx.mode != SwapMode::Inno {
        ops.refresh_shell_icons();
    }

    0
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
        ERROR_SUCCESS, FILETIME, GetLastError, HANDLE, INVALID_HANDLE_VALUE, MAX_PATH, WAIT_FAILED,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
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
        AppliedDirSwap, SwapMode, SwapOp, SwapTxContext, SwapTxOps, execute_swap_transaction,
        format_inno_arguments, inno_install_location_matches, is_unsafe_cache_root,
        path_within_dir_ci, random_nonce_hex, strip_windows_verbatim_prefix, windows_volume_root,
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
        mode: SwapMode,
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
            let mode = SwapMode::parse(&req_str("IRIS_UPD_MODE")?)?;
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

    fn retry_io<T>(
        attempts: usize,
        delay_ms: u64,
        mut op: impl FnMut() -> io::Result<T>,
    ) -> io::Result<T> {
        for attempt in 0..attempts {
            match op() {
                Ok(val) => return Ok(val),
                Err(err) if attempt + 1 == attempts => return Err(err),
                Err(_) => thread::sleep(Duration::from_millis(delay_ms)),
            }
        }
        unreachable!()
    }

    fn move_or_copy_file(src: &Path, dst: &Path, use_move: bool) -> io::Result<()> {
        if let Some(parent) = dst.parent()
            && !parent.as_os_str().is_empty()
            && !parent.is_dir()
        {
            fs::create_dir_all(parent)?;
        }
        retry_io(20, 25, || {
            if nofollow_meta(dst).is_some() {
                clear_readonly_attr(dst);
            }
            let clean_partial = |p: &Path| {
                if nofollow_meta(p).is_some() {
                    clear_readonly_attr(p);
                    let _ = fs::remove_file(p);
                }
            };
            if use_move {
                match move_file_replace(src, dst) {
                    Ok(()) => Ok(()),
                    Err(err) if err.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE as i32) => {
                        fs::copy(src, dst).inspect_err(|_| clean_partial(dst))?;
                        clear_readonly_attr(src);
                        fs::remove_file(src)
                    }
                    Err(err) => Err(err),
                }
            } else {
                fs::copy(src, dst)
                    .inspect_err(|_| clean_partial(dst))
                    .map(|_| ())
            }
        })
    }

    fn move_dir_with_retry(src: &Path, dst: &Path) -> io::Result<()> {
        retry_io(20, 25, || fs::rename(src, dst))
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

    fn rb_fail(ok: &mut bool, msg: String) {
        *ok = false;
        eprintln!("{msg}");
    }

    fn split_dir_entries(
        entries: impl Iterator<Item = fs::DirEntry>,
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let (mut dirs, mut files) = (Vec::new(), Vec::new());
        for entry in entries {
            let path = entry.path();
            if is_real_dir_nofollow(&path) {
                dirs.push(path);
            } else {
                files.push(path);
            }
        }
        (dirs, files)
    }

    fn restore_tree_literal(src: &Path, dst: &Path, use_move: bool, ok: &mut bool) {
        if !is_real_dir_nofollow(src) {
            return;
        }
        if !dst.is_dir()
            && let Err(err) = fs::create_dir_all(dst)
        {
            return rb_fail(
                ok,
                format!(
                    "Rollback failed to create directory {}: {err}",
                    dst.display()
                ),
            );
        }
        let entries = match fs::read_dir(src) {
            Ok(entries) => entries,
            Err(err) => {
                return rb_fail(
                    ok,
                    format!("Rollback failed to list directory {}: {err}", src.display()),
                );
            }
        };
        let (dirs, files) = split_dir_entries(entries.flatten());
        for dir in dirs {
            if let Some(name) = dir.file_name() {
                restore_tree_literal(&dir, &dst.join(name), use_move, ok);
            }
        }
        for file in files {
            if let Some(name) = file.file_name() {
                let target = dst.join(name);
                if let Err(err) = move_or_copy_file(&file, &target, use_move) {
                    rb_fail(
                        ok,
                        format!(
                            "Rollback failed to restore file {}: {err}",
                            target.display()
                        ),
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
        let raw_entries: Vec<_> = fs::read_dir(src)?.collect::<io::Result<Vec<_>>>()?;
        let (dirs, files) = split_dir_entries(raw_entries.into_iter());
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
                    Err(err) => {
                        if pushed_dir_bak {
                            let restored = match swapped.last() {
                                Some(SwapOp::DirBak {
                                    backup,
                                    target: orig_target,
                                }) if backup.is_dir() && !orig_target.exists() => {
                                    move_dir_with_retry(backup, orig_target).is_ok()
                                }
                                _ => false,
                            };
                            if restored {
                                swapped.pop();
                            } else {
                                return Err(err);
                            }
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

    fn backup_and_delete_file(src: &Path, bak: &Path, same_vol: bool) -> Result<(), String> {
        move_or_copy_file(src, bak, same_vol)
            .map_err(|e| format!("failed to back up deleted file {}: {e}", src.display()))?;
        if !same_vol {
            clear_readonly_attr(src);
            fs::remove_file(src)
                .map_err(|e| format!("failed to delete obsolete file {}: {e}", src.display()))?;
        }
        Ok(())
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
        if !hex_encode(digest(&SHA256, &bytes).as_ref()).eq_ignore_ascii_case(&env.delete_sha256) {
            return Err("Delta delete list changed".into());
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| "Delta delete list is not valid UTF-8".to_owned())?;
        for rel in text.split('\n').filter(|r| !r.is_empty()) {
            if sanitize_delete_rel_path(rel).is_none() {
                return Err(format!("Unsafe relative path in delta delete list: {rel}"));
            }
            if crate::is_protected_update_rel_path(rel) {
                continue;
            }
            let norm = rel.replace('/', "\\");
            let cand = full_path(&env.dst.join(&norm));
            if is_protected_inno_uninstaller_name(&norm)
                || cand
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(is_protected_inno_uninstaller_name)
            {
                continue;
            }
            if path_within_dir_ci(&cand.to_string_lossy(), dst_full_with_sep)
                && ensure_no_symlink_ancestors(&env.dst, Path::new(&norm)).is_ok()
                && is_regular_file_nofollow(&cand)
            {
                backup_and_delete_file(&cand, &file_backup_dir.join(&norm), same_vol)?;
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
            if is_regular_file_nofollow(&path)
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("dll"))
                && let Some(name) = path.file_name()
            {
                backup_and_delete_file(&path, &file_backup_dir.join(name), same_vol)?;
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

        let inst_loc = read_reg_sz(guard.0, "InstallLocation");
        if !inno_install_location_matches(inst_loc.as_deref(), dst_full_with_sep, |raw| {
            full_path_string(Path::new(raw))
        }) {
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

    #[derive(Clone, Copy)]
    enum ShellWaitMode {
        Full,
        BriefLaunchCheck,
    }

    fn shell_execute(
        file: &Path,
        parameters: Option<&str>,
        working_dir: Option<&Path>,
        show: i32,
        wait_mode: ShellWaitMode,
    ) -> Result<Option<u32>, String> {
        let file_w = to_wide_null(file.as_os_str());
        let params_w = parameters.map(to_wide_null);
        let dir_w = working_dir.map(|d| to_wide_null(d.as_os_str()));
        let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOCLOSEPROCESS;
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
        if sei.hProcess.is_null() || sei.hProcess == INVALID_HANDLE_VALUE {
            return Err("no process handle returned".into());
        }
        let guard = OwnedHandle(sei.hProcess);
        let timeout = match wait_mode {
            ShellWaitMode::Full => INFINITE,
            ShellWaitMode::BriefLaunchCheck => 250,
        };
        // SAFETY: Valid process handle owned by `guard`.
        match unsafe { WaitForSingleObject(guard.0, timeout) } {
            WAIT_TIMEOUT if matches!(wait_mode, ShellWaitMode::BriefLaunchCheck) => {
                return Ok(None);
            }
            WAIT_OBJECT_0 => {}
            WAIT_FAILED => {
                return Err(format!(
                    "WaitForSingleObject failed: {}",
                    io::Error::last_os_error()
                ));
            }
            other => return Err(format!("unexpected process wait result 0x{other:08X}")),
        }
        let mut exit_code = 0;
        // SAFETY: The process is signaled and `guard` still owns its handle.
        if unsafe { GetExitCodeProcess(guard.0, &mut exit_code) } == 0 {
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
            if retry_io(5, 100, || remove_entry_force(&path)).is_err()
                && fs::symlink_metadata(&path).is_ok()
            {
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
        for item in std::iter::once(exe)
            .filter(|p| p.is_file())
            .chain(existing_lnks.iter().map(PathBuf::as_path))
        {
            let w = to_wide_null(item.as_os_str());
            // SAFETY: NUL-terminated UTF-16 path with `SHCNF_PATHW`.
            unsafe {
                SHChangeNotify(
                    SHCNE_UPDATEITEM as i32,
                    path_flags,
                    w.as_ptr().cast(),
                    ptr::null(),
                );
            }
        }
        // SAFETY: Null item pointers with `SHCNF_IDLIST` flush association icon cache.
        unsafe {
            SHChangeNotify(
                SHCNE_ASSOCCHANGED as i32,
                SHCNF_IDLIST | SHCNF_FLUSH,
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
        let mut ok = true;
        for op in swapped.iter().rev() {
            match op {
                SwapOp::DirNew { source, target } if target.is_dir() => {
                    if !source.exists() {
                        if let Err(e) = move_dir_with_retry(target, source) {
                            rb_fail(
                                &mut ok,
                                format!(
                                    "Rollback failed to move staged directory back {}: {e}",
                                    target.display()
                                ),
                            );
                        }
                    } else {
                        rb_fail(
                            &mut ok,
                            format!(
                                "Rollback skipped staged directory because source still exists: {}",
                                source.display()
                            ),
                        );
                    }
                }
                SwapOp::DirBak { backup, target } if backup.is_dir() => {
                    if target.is_dir() {
                        let _ = remove_empty_dirs(target);
                    }
                    if !target.exists() {
                        if let Err(e) = move_dir_with_retry(backup, target) {
                            rb_fail(
                                &mut ok,
                                format!(
                                    "Rollback failed to restore backup directory {}: {e}",
                                    target.display()
                                ),
                            );
                        }
                    } else {
                        rb_fail(
                            &mut ok,
                            format!(
                                "Rollback could not restore backup directory because destination is non-empty: {}",
                                target.display()
                            ),
                        );
                    }
                }
                SwapOp::File { source, target } if target.is_file() => {
                    if same_vol {
                        if let Err(e) = move_or_copy_file(target, source, true) {
                            rb_fail(
                                &mut ok,
                                format!(
                                    "Rollback failed to move staged file back {}: {e}",
                                    target.display()
                                ),
                            );
                        }
                    } else {
                        clear_readonly_attr(target);
                        if let Err(e) = fs::remove_file(target) {
                            rb_fail(
                                &mut ok,
                                format!(
                                    "Rollback failed to remove copied file {}: {e}",
                                    target.display()
                                ),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        restore_tree_literal(file_backup_dir, dst, same_vol, &mut ok);
        if backup_dir.exists() {
            if ok {
                let _ = remove_entry_force(backup_dir);
            } else {
                eprintln!(
                    "Rollback incomplete; original backup preserved at: {}",
                    backup_dir.display()
                );
            }
        }
    }

    struct WinSwapBackend {
        env: SwapEnv,
        backup_root: PathBuf,
        pid: u32,
        swap_nonce: String,
        started: Instant,
    }

    impl SwapTxOps for WinSwapBackend {
        fn wait_for_old_pid(&mut self, pid: u32, wait_ticks: u32) -> bool {
            let exited = wait_for_pid_exit(pid, wait_ticks);
            if exited {
                println!(
                    "Old process exited ({} ms)",
                    self.started.elapsed().as_millis()
                );
                let _ = io::stdout().flush();
            }
            exited
        }

        fn run_inno_installer(&mut self) -> Result<(), String> {
            let params = format_inno_arguments(&self.env.dst)
                .map_err(|err| format!("Inno installer failed to start ({err})"))?;
            println!("Running Inno installer: {}", self.env.src.display());
            let _ = io::stdout().flush();
            match shell_execute(
                &self.env.src,
                Some(&params),
                None,
                SW_HIDE,
                ShellWaitMode::Full,
            ) {
                Ok(Some(0)) => {
                    println!("Inno installer exited with code: 0");
                    Ok(())
                }
                Ok(Some(code)) => {
                    println!("Inno installer exited with code: {code}");
                    Err(format!("Inno installer failed with exit code {code}"))
                }
                other => {
                    let msg = other.err().unwrap_or_else(|| "no process handle".into());
                    Err(format!("Inno installer failed to start ({msg})"))
                }
            }
        }

        fn apply_dir_swap(&mut self) -> Result<AppliedDirSwap, String> {
            let bak = self
                .backup_root
                .join(format!(".iris-backup-{}-{}", self.pid, self.swap_nonce));
            if bak.exists() || fs::symlink_metadata(&bak).is_ok() {
                return Err(format!(
                    "Update aborted: backup directory already exists: {}",
                    bak.display()
                ));
            }
            let (file_backup_dir, dir_backup_dir) = (bak.join("f"), bak.join("d"));
            for sub in [&file_backup_dir, &dir_backup_dir] {
                fs::create_dir_all(sub).map_err(|e| {
                    format!("failed to create backup directory {}: {e}", sub.display())
                })?;
            }
            let mut dst_full_with_sep = full_path_string(&self.env.dst)
                .trim_end_matches(['\\', '/'])
                .to_owned();
            dst_full_with_sep.push('\\');
            let same_vol = probe_same_volume(&self.env.dst, &bak, self.pid, &self.swap_nonce);
            let mut swapped = Vec::new();
            let apply_res: Result<(), String> = (|| {
                if !self.env.src.is_dir() {
                    return Err(format!(
                        "Staged payload directory missing: {}",
                        self.env.src.display()
                    ));
                }
                if self.env.mode == SwapMode::DirDelta {
                    apply_dir_delta_deletions(
                        &self.env,
                        &dst_full_with_sep,
                        &file_backup_dir,
                        same_vol,
                    )?;
                } else {
                    apply_portable_dll_deletions(&self.env.dst, &file_backup_dir, same_vol)?;
                }
                apply_tree_fast(
                    &self.env.src,
                    &self.env.dst,
                    &file_backup_dir,
                    same_vol,
                    &mut swapped,
                    &dir_backup_dir,
                )
                .map_err(|e| format!("failed to replace payload files: {e}"))?;
                Ok(())
            })();
            if let Err(err) = apply_res {
                rollback_directory_swap(&swapped, &file_backup_dir, &self.env.dst, same_vol, &bak);
                return Err(err);
            }
            println!(
                "Payload swap completed ({} ms, sameVol={same_vol})",
                self.started.elapsed().as_millis()
            );
            Ok(AppliedDirSwap {
                backup_dir: bak,
                file_backup_dir,
                dst_full_with_sep,
                same_vol,
                swapped,
            })
        }

        fn hide_stage_for_relaunch(&mut self) -> Option<PathBuf> {
            if !self.env.stage.is_dir() {
                return None;
            }
            let candidate = self
                .backup_root
                .join(format!(".iris-stage-{}-{}", self.pid, self.swap_nonce));
            if fs::rename(&self.env.stage, &candidate).is_ok() {
                Some(candidate)
            } else {
                Some(self.env.stage.clone())
            }
        }

        fn restore_hidden_stage(&mut self, cleanup_stage: &Path) -> bool {
            !self.env.stage.exists()
                && fs::symlink_metadata(&self.env.stage).is_err()
                && move_dir_with_retry(cleanup_stage, &self.env.stage).is_ok()
        }

        fn relaunch_updated_app(&mut self) -> Result<Option<u32>, String> {
            println!(
                "Relaunching updated application: {} ({} ms)",
                self.env.exe.display(),
                self.started.elapsed().as_millis()
            );
            let _ = io::stdout().flush();
            shell_execute(
                &self.env.exe,
                None,
                Some(&self.env.dst),
                SW_SHOWNORMAL,
                ShellWaitMode::BriefLaunchCheck,
            )
        }

        fn rollback_dir_swap(&mut self, applied: AppliedDirSwap) {
            rollback_directory_swap(
                &applied.swapped,
                &applied.file_backup_dir,
                &self.env.dst,
                applied.same_vol,
                &applied.backup_dir,
            );
        }

        fn update_inno_uninstall_registry(&mut self, dst_full_with_sep: &str) {
            update_inno_uninstall_registry(&self.env.dst, dst_full_with_sep, &self.env.version);
        }

        fn cleanup_committed(&mut self, backup_dir: Option<&Path>, cleanup_stage: Option<&Path>) {
            if let Some(bak) = backup_dir
                && bak.exists()
            {
                let _ = remove_entry_force(bak);
            }
            if let Some(stage_to_clean) = cleanup_stage {
                let _ = retry_io(5, 100, || remove_entry_force(stage_to_clean));
            }
            clear_update_cache(&self.backup_root);
        }

        fn refresh_shell_icons(&mut self) {
            refresh_shell_icons(&self.env.exe);
        }
    }

    pub(super) fn run_from_env() -> i32 {
        let started = Instant::now();
        let env = match SwapEnv::from_process_env() {
            Ok(env) => env,
            Err(err) => {
                eprintln!("Update failed: {err}");
                return 1;
            }
        };

        println!(
            "Starting Windows update swap (mode={}, pid={}, dst={})",
            env.mode.as_str(),
            env.target_pid,
            env.dst.display()
        );
        let _ = io::stdout().flush();

        let backup_root = env
            .stage
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(&env.stage)
            .to_path_buf();
        let ctx_mode = env.mode;
        let ctx_pid = env.target_pid;
        let ctx_ticks = env.wait_ticks;
        let ctx_stage = env.stage.clone();
        let mut backend = WinSwapBackend {
            env,
            backup_root,
            pid: std::process::id(),
            swap_nonce: random_nonce_hex(),
            started,
        };
        let ctx = SwapTxContext {
            mode: ctx_mode,
            target_pid: ctx_pid,
            wait_ticks: ctx_ticks,
            stage: &ctx_stage,
        };
        let code = execute_swap_transaction(&ctx, &mut backend);
        let _ = io::stdout().flush();
        code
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
            shell_execute(
                exe,
                Some(&argument),
                Some(dst),
                SW_HIDE,
                ShellWaitMode::Full
            )
            .unwrap(),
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
        let bad = "| |.|..|C:|C:\\|c:/|\\\\?\\C:|\\\\?\\C:\\|\\\\server|\\\\server\\share|\\\\server\\share\\|\\\\?\\UNC\\server\\share|\\\\?\\UNC\\server\\share\\|\\\\?\\unc\\server\\share\\|\\\\?\\Volume{01234567-89ab-cdef-0123-456789abcdef}\\";
        for unsafe_root in bad.split('|') {
            assert!(is_unsafe_cache_root(unsafe_root), "{unsafe_root:?}");
        }
        let good = r"C:\Users\Alice\AppData\Roaming\Iris\updates|\\?\C:\Users\Alice\AppData\Roaming\Iris\updates|\\server\share\Iris\updates|\\?\UNC\server\share\Iris\updates|\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\Iris\updates";
        for safe_root in good.split('|') {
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

    struct MockSwapOps {
        pid_exited: bool,
        inno_res: Result<(), String>,
        apply_res: Result<AppliedDirSwap, String>,
        hidden_stage: Option<PathBuf>,
        restore_stage_ok: bool,
        relaunch_res: Result<Option<u32>, String>,
        events: Vec<String>,
        rolled_back: Option<AppliedDirSwap>,
    }

    impl MockSwapOps {
        fn new_dir_swap(stage: &Path) -> Self {
            Self {
                pid_exited: true,
                inno_res: Ok(()),
                apply_res: Ok(AppliedDirSwap {
                    backup_dir: PathBuf::from(r"C:\Updates\.iris-backup-1-abc"),
                    file_backup_dir: PathBuf::from(r"C:\Updates\.iris-backup-1-abc\f"),
                    dst_full_with_sep: r"C:\Apps\Iris\".into(),
                    same_vol: true,
                    swapped: vec![
                        SwapOp::DirBak {
                            backup: PathBuf::from(r"C:\Updates\.iris-backup-1-abc\d\0"),
                            target: PathBuf::from(r"C:\Apps\Iris\Resources"),
                        },
                        SwapOp::DirNew {
                            source: stage.join("extracted/Iris/Resources"),
                            target: PathBuf::from(r"C:\Apps\Iris\Resources"),
                        },
                        SwapOp::File {
                            source: stage.join("extracted/Iris/iris.exe"),
                            target: PathBuf::from(r"C:\Apps\Iris\iris.exe"),
                        },
                    ],
                }),
                hidden_stage: Some(PathBuf::from(r"C:\Updates\.iris-stage-1-abc")),
                restore_stage_ok: true,
                relaunch_res: Ok(None),
                events: Vec::new(),
                rolled_back: None,
            }
        }
    }

    impl SwapTxOps for MockSwapOps {
        fn wait_for_old_pid(&mut self, _pid: u32, _wait_ticks: u32) -> bool {
            self.events.push("wait".into());
            self.pid_exited
        }

        fn run_inno_installer(&mut self) -> Result<(), String> {
            self.events.push("inno".into());
            self.inno_res.clone()
        }

        fn apply_dir_swap(&mut self) -> Result<AppliedDirSwap, String> {
            self.events.push("apply".into());
            std::mem::replace(&mut self.apply_res, Err("apply consumed".into()))
        }

        fn hide_stage_for_relaunch(&mut self) -> Option<PathBuf> {
            self.events.push("hide_stage".into());
            self.hidden_stage.clone()
        }

        fn restore_hidden_stage(&mut self, _cleanup_stage: &Path) -> bool {
            self.events.push("restore_stage".into());
            self.restore_stage_ok
        }

        fn relaunch_updated_app(&mut self) -> Result<Option<u32>, String> {
            self.events.push("relaunch".into());
            self.relaunch_res.clone()
        }

        fn rollback_dir_swap(&mut self, applied: AppliedDirSwap) {
            self.events.push("rollback".into());
            self.rolled_back = Some(applied);
        }

        fn update_inno_uninstall_registry(&mut self, dst_full_with_sep: &str) {
            self.events.push(format!("reg:{dst_full_with_sep}"));
        }

        fn cleanup_committed(&mut self, backup_dir: Option<&Path>, cleanup_stage: Option<&Path>) {
            self.events.push(format!(
                "cleanup:bak={},stage={}",
                backup_dir.is_some(),
                cleanup_stage.is_some()
            ));
        }

        fn refresh_shell_icons(&mut self) {
            self.events.push("icons".into());
        }
    }

    #[test]
    fn ir024_failed_or_unverifiable_launch_aborts_before_commit() {
        let stage = Path::new(r"C:\Updates\v1.0.0");
        for mode in [SwapMode::DirDelta, SwapMode::Portable] {
            let ctx = SwapTxContext {
                mode,
                target_pid: 42,
                wait_ticks: 10,
                stage,
            };
            // 259 is also a possible exit code once the process has signaled.
            for launch in [
                Ok(Some(1)),
                Ok(Some(2)),
                Ok(Some(259)),
                Ok(Some(0xC000_0135)),
                Ok(Some(0xC000_007B)),
                Ok(Some(0xC000_0005)),
                Ok(Some(0xC000_0142)),
                Err("no process handle returned".into()),
                Err("WaitForSingleObject failed".into()),
                Err("GetExitCodeProcess failed".into()),
            ] {
                let mut ops = MockSwapOps::new_dir_swap(stage);
                ops.relaunch_res = launch;
                assert_eq!(execute_swap_transaction(&ctx, &mut ops), 1);
                assert_eq!(
                    ops.events,
                    [
                        "wait",
                        "apply",
                        "hide_stage",
                        "relaunch",
                        "restore_stage",
                        "rollback"
                    ],
                    "{mode:?} {:?}",
                    ops.relaunch_res
                );
                assert!(ops.rolled_back.is_some());
            }
        }
    }

    #[test]
    fn ir024_dir_delta_relaunch_failure_rolls_back_without_touching_inno_registry() {
        let stage = PathBuf::from(r"C:\Updates\v1.0.0");
        let mut ops = MockSwapOps::new_dir_swap(&stage);
        ops.relaunch_res = Err("ShellExecuteExW failed: missing DLL".into());
        let ctx = SwapTxContext {
            mode: SwapMode::DirDelta,
            target_pid: 42,
            wait_ticks: 10,
            stage: &stage,
        };

        let code = execute_swap_transaction(&ctx, &mut ops);
        assert_eq!(code, 1);
        assert_eq!(
            ops.events,
            vec![
                "wait",
                "apply",
                "hide_stage",
                "relaunch",
                "restore_stage",
                "rollback"
            ]
        );
        let rolled = ops.rolled_back.expect("rollback must receive applied swap");
        // Stage was restored back to `stage`, so swap sources keep pointing inside `stage`.
        assert_eq!(
            rolled.swapped[2],
            SwapOp::File {
                source: stage.join("extracted/Iris/iris.exe"),
                target: PathBuf::from(r"C:\Apps\Iris\iris.exe"),
            }
        );
    }

    #[test]
    fn ir024_relaunch_failure_when_stage_restore_fails_rebases_sources_onto_hidden_stage() {
        let stage = PathBuf::from(r"C:\Updates\v1.0.0");
        let hidden = PathBuf::from(r"C:\Updates\.iris-stage-1-abc");
        let mut ops = MockSwapOps::new_dir_swap(&stage);
        ops.hidden_stage = Some(hidden.clone());
        ops.restore_stage_ok = false;
        ops.relaunch_res = Err("status 0xC0000135".into());
        let ctx = SwapTxContext {
            mode: SwapMode::Portable,
            target_pid: 42,
            wait_ticks: 10,
            stage: &stage,
        };

        let code = execute_swap_transaction(&ctx, &mut ops);
        assert_eq!(code, 1);
        assert_eq!(
            ops.events,
            vec![
                "wait",
                "apply",
                "hide_stage",
                "relaunch",
                "restore_stage",
                "rollback"
            ]
        );
        let rolled = ops.rolled_back.expect("rollback must still run");
        assert_eq!(
            rolled.swapped,
            vec![
                SwapOp::DirBak {
                    backup: PathBuf::from(r"C:\Updates\.iris-backup-1-abc\d\0"),
                    target: PathBuf::from(r"C:\Apps\Iris\Resources"),
                },
                SwapOp::DirNew {
                    source: hidden.join("extracted/Iris/Resources"),
                    target: PathBuf::from(r"C:\Apps\Iris\Resources"),
                },
                SwapOp::File {
                    source: hidden.join("extracted/Iris/iris.exe"),
                    target: PathBuf::from(r"C:\Apps\Iris\iris.exe"),
                },
            ]
        );
    }

    #[test]
    fn ir024_dir_delta_success_defers_inno_registry_until_after_relaunch() {
        let stage = PathBuf::from(r"C:\Updates\v1.0.0");
        let mut ops = MockSwapOps::new_dir_swap(&stage);
        let ctx = SwapTxContext {
            mode: SwapMode::DirDelta,
            target_pid: 42,
            wait_ticks: 10,
            stage: &stage,
        };

        let code = execute_swap_transaction(&ctx, &mut ops);
        assert_eq!(code, 0);
        assert_eq!(
            ops.events,
            vec![
                "wait",
                "apply",
                "hide_stage",
                "relaunch",
                r"reg:C:\Apps\Iris\",
                "cleanup:bak=true,stage=true",
                "icons",
            ]
        );
        assert!(ops.rolled_back.is_none());
    }

    #[test]
    fn ir024_portable_and_inno_controls_and_abort_paths_preserve_invariants() {
        let stage = PathBuf::from(r"C:\Updates\v1.0.0");

        // Portable success: never updates Inno uninstall registry.
        let mut port_ok = MockSwapOps::new_dir_swap(&stage);
        port_ok.relaunch_res = Ok(Some(0));
        let port_ctx = SwapTxContext {
            mode: SwapMode::Portable,
            target_pid: 7,
            wait_ticks: 5,
            stage: &stage,
        };
        assert_eq!(execute_swap_transaction(&port_ctx, &mut port_ok), 0);
        assert_eq!(
            port_ok.events,
            vec![
                "wait",
                "apply",
                "hide_stage",
                "relaunch",
                "cleanup:bak=true,stage=true",
                "icons",
            ]
        );

        // Inno relaunch failure: restores stage, never clears cache.
        let mut inno_fail = MockSwapOps::new_dir_swap(&stage);
        inno_fail.relaunch_res = Err("launch failed".into());
        let inno_ctx = SwapTxContext {
            mode: SwapMode::Inno,
            target_pid: 7,
            wait_ticks: 5,
            stage: &stage,
        };
        assert_eq!(execute_swap_transaction(&inno_ctx, &mut inno_fail), 1);
        assert_eq!(
            inno_fail.events,
            vec!["wait", "inno", "hide_stage", "relaunch", "restore_stage"]
        );

        // Inno success: commits without extra registry write or icon refresh.
        let mut inno_ok = MockSwapOps::new_dir_swap(&stage);
        assert_eq!(execute_swap_transaction(&inno_ctx, &mut inno_ok), 0);
        assert_eq!(
            inno_ok.events,
            vec![
                "wait",
                "inno",
                "hide_stage",
                "relaunch",
                "cleanup:bak=false,stage=true",
            ]
        );

        // Live old PID aborts immediately with exit code 2.
        let mut live_pid = MockSwapOps::new_dir_swap(&stage);
        live_pid.pid_exited = false;
        assert_eq!(execute_swap_transaction(&port_ctx, &mut live_pid), 2);
        assert_eq!(live_pid.events, vec!["wait"]);

        assert_eq!(SwapMode::parse("inno"), Ok(SwapMode::Inno));
        assert_eq!(SwapMode::parse("portable"), Ok(SwapMode::Portable));
        assert_eq!(SwapMode::parse("dir_delta"), Ok(SwapMode::DirDelta));
        assert_eq!(SwapMode::Inno.as_str(), "inno");
        assert_eq!(SwapMode::Portable.as_str(), "portable");
        assert_eq!(SwapMode::DirDelta.as_str(), "dir_delta");
        assert!(SwapMode::parse("unknown").is_err());
    }

    #[test]
    fn inno_install_location_match_fails_closed_when_missing_or_mismatched() {
        let dst = r"\\?\C:\Users\Alice\AppData\Local\Programs\Iris\";
        let identity = |raw: &str| raw.to_owned();

        // Missing, blank, or non-matching InstallLocation must fail closed.
        assert!(!inno_install_location_matches(None, dst, identity));
        assert!(!inno_install_location_matches(Some(""), dst, identity));
        assert!(!inno_install_location_matches(
            Some("   \t\r\n "),
            dst,
            identity
        ));
        assert!(!inno_install_location_matches(
            Some(r"D:\Portable\Iris"),
            dst,
            identity
        ));
        assert!(!inno_install_location_matches(
            Some(r"C:\Users\Alice\AppData\Local\Programs\Iris"),
            dst,
            |_| String::new()
        ));

        // Exact, case-folded, trailing-slash, forward-slash, and verbatim-prefixed matches pass.
        for matching in [
            r"C:\Users\Alice\AppData\Local\Programs\Iris",
            r"c:\users\alice\appdata\local\programs\iris\",
            r"  \\?\C:\Users\Alice\AppData\Local\Programs\Iris\  ",
            "C:/Users/Alice/AppData/Local/Programs/Iris/",
        ] {
            assert!(
                inno_install_location_matches(Some(matching), dst, identity),
                "expected match for {matching:?}"
            );
        }
    }
}
