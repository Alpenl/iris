//! Verified ordinary-build PDF component discovery and OS-isolated launching.
//! Locates `iris-pdf-worker[.exe]` ONLY as a regular-file sibling of the
//! running executable, verifies `FileStamp` + SHA-256 against the pinned
//! sibling `iris-pdf-worker.sha256` manifest, never searches `PATH`/CWD/docs,
//! spawns zero workers at startup, and fails closed to `PdfEngine::default()`.
use super::{
    ApprovedPdfHost, PdfEngine, channel::WorkerEndpoint, process::WorkerProcess, session::MEMORY,
};
use iris_base::{
    fs_util::{FileStamp, is_symlink_or_reparse, new_file::content_sha256, open_regular_file},
    rt::{CancelToken, Deadline},
    text::hex_encode,
};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) const WORKER_NAME: &str = if cfg!(windows) {
    "iris-pdf-worker.exe"
} else {
    "iris-pdf-worker"
};
pub(crate) const DIGEST_NAME: &str = "iris-pdf-worker.sha256";
const MAX_WORKER_BYTES: u64 = 64 << 20;
const MAX_MANIFEST_BYTES: u64 = 256;

/// Discover and verify the sibling `iris-pdf-worker` next to `current_exe()`.
/// Performs hash verification only; never spawns a child process at startup.
pub(crate) fn discover_installed() -> PdfEngine {
    let Ok(exe) = std::env::current_exe() else {
        return PdfEngine::default();
    };
    match verify_sibling(&exe) {
        Some(host) => PdfEngine::from(Arc::new(host) as Arc<dyn ApprovedPdfHost>),
        None => PdfEngine::default(),
    }
}

pub(crate) struct InstalledPdfHost {
    worker_path: PathBuf,
    stamp: FileStamp,
    revocation: CancelToken,
}

fn parse_digest_manifest(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let token = trimmed.split_ascii_whitespace().next()?;
    if token.len() != 64
        || !token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let rest = trimmed[token.len()..].trim();
    if !rest.is_empty() && rest != WORKER_NAME && rest != format!("*{WORKER_NAME}") {
        return None;
    }
    Some(token.to_owned())
}

fn read_regular_bounded(path: &Path, max: u64) -> Option<(Vec<u8>, FileStamp)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || is_symlink_or_reparse(&meta) || meta.len() == 0 || meta.len() > max {
        return None;
    }
    let mut file = open_regular_file(path).ok()??;
    let file_meta = file.metadata().ok()?;
    if file_meta.len() == 0 || file_meta.len() > max {
        return None;
    }
    let stamp = FileStamp::from_file(&file, &file_meta).ok()?;
    let mut bytes = Vec::with_capacity(file_meta.len() as usize);
    (&mut file).take(max + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != file_meta.len() {
        return None;
    }
    // Re-verify the path still names the same file after reading.
    FileStamp::verify(path, Some(&stamp)).ok()?;
    Some((bytes, stamp))
}

#[cfg(target_os = "macos")]
fn bundle_contents(dir: &Path) -> Option<PathBuf> {
    use std::ffi::OsStr;

    if dir.file_name() != Some(OsStr::new("MacOS")) {
        return None;
    }
    let contents = dir.parent()?;
    if contents.file_name() != Some(OsStr::new("Contents")) {
        return None;
    }
    let contents_meta = fs::symlink_metadata(contents).ok()?;
    if !contents_meta.is_dir() || is_symlink_or_reparse(&contents_meta) {
        return None;
    }
    let info = contents.join("Info.plist");
    let info_meta = fs::symlink_metadata(&info).ok()?;
    if !info_meta.is_file() || is_symlink_or_reparse(&info_meta) {
        return None;
    }
    Some(contents.to_path_buf())
}

fn digest_manifest_path(dir: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    if let Some(contents) = bundle_contents(dir) {
        // Apple `codesign` rejects non-Mach-O files inside `Contents/MacOS/`, so
        // packaged macOS `.app` bundles seal `iris-pdf-worker.sha256` inside
        // `Contents/Resources/` instead.
        let resources = contents.join("Resources");
        let meta = fs::symlink_metadata(&resources).ok()?;
        if !meta.is_dir() || is_symlink_or_reparse(&meta) {
            return None;
        }
        return Some(resources.join(DIGEST_NAME));
    }
    Some(dir.join(DIGEST_NAME))
}

pub(crate) fn verify_sibling(exe_path: &Path) -> Option<InstalledPdfHost> {
    if !exe_path.is_absolute() {
        return None;
    }
    let dir = exe_path.parent()?;
    let dir_meta = fs::symlink_metadata(dir).ok()?;
    if !dir_meta.is_dir() || is_symlink_or_reparse(&dir_meta) {
        return None;
    }
    let worker_path = dir.join(WORKER_NAME);
    let digest_path = digest_manifest_path(dir)?;
    let (manifest_bytes, _) = read_regular_bounded(&digest_path, MAX_MANIFEST_BYTES)?;
    let expected = parse_digest_manifest(std::str::from_utf8(&manifest_bytes).ok()?)?;
    let (worker_bytes, stamp) = read_regular_bounded(&worker_path, MAX_WORKER_BYTES)?;
    if hex_encode(&content_sha256(&worker_bytes)) != expected {
        return None;
    }
    Some(InstalledPdfHost {
        worker_path,
        stamp,
        revocation: CancelToken::new(),
    })
}

impl ApprovedPdfHost for InstalledPdfHost {
    fn revocation(&self) -> &CancelToken {
        &self.revocation
    }

    fn launch(&self, channel: WorkerEndpoint, deadline: Deadline) -> io::Result<WorkerProcess> {
        if self.revocation.is_cancelled() || deadline.is_expired() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // Re-verify the installed sibling has not been swapped or symlinked since startup.
        let meta = fs::symlink_metadata(&self.worker_path)?;
        if !meta.is_file() || is_symlink_or_reparse(&meta) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        FileStamp::verify(&self.worker_path, Some(&self.stamp))?;
        let _ = MEMORY;
        launch_isolated(self, channel)
    }
}

#[cfg(target_os = "macos")]
fn launch_isolated(host: &InstalledPdfHost, channel: WorkerEndpoint) -> io::Result<WorkerProcess> {
    use std::process::{Command, Stdio};

    // Flat executable layout (e.g. `target/debug/iris-pdf-worker`): allow ONLY
    // executing the verified binary and stat'ing its parent directory so
    // `CFBundleGetMainBundle()` reads the embedded `__TEXT,__info_plist`.
    const FLAT_POLICY: &str = r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow sysctl-read)
(allow process-exec file-read* file-map-executable (literal (param "WORKER")))
(allow file-read-metadata (literal (param "DIR")))"#;

    // Packaged macOS `.app` bundle layout (`Iris.app/Contents/MacOS/iris-pdf-worker`):
    // `CFBundleGetMainBundle()` resolves the enclosing `Contents/Info.plist`
    // rather than the embedded Mach-O section. Grant stat-only metadata on the
    // bundle ancestor chain and read-only access ONLY to the literal
    // `Contents/Info.plist` file — never `Resources`, sibling files, or user data.
    const BUNDLE_POLICY: &str = r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow sysctl-read)
(allow process-exec file-read* file-map-executable (literal (param "WORKER")))
(allow file-read-metadata (literal (param "DIR")) (literal (param "CONTENTS")) (literal (param "BUNDLE")))
(allow file-read-data file-read-metadata (literal (param "INFO_PLIST")))"#;

    let sandbox = Path::new("/usr/bin/sandbox-exec");
    if !sandbox.is_file() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let worker = host.worker_path.canonicalize()?;
    let dir = worker.parent().ok_or(io::ErrorKind::PermissionDenied)?;
    let (stdin, stdout) = channel.into_stdio()?;
    let mut cmd = Command::new(sandbox);
    cmd.env_clear()
        .current_dir("/")
        .arg("-D")
        .arg(format!("WORKER={}", worker.display()))
        .arg("-D")
        .arg(format!("DIR={}", dir.display()));
    if let Some(contents) = bundle_contents(dir) {
        let bundle = contents.parent().ok_or(io::ErrorKind::PermissionDenied)?;
        let bundle_meta = fs::symlink_metadata(bundle)?;
        if !bundle_meta.is_dir() || is_symlink_or_reparse(&bundle_meta) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let info = contents.join("Info.plist");
        cmd.arg("-D")
            .arg(format!("CONTENTS={}", contents.display()))
            .arg("-D")
            .arg(format!("BUNDLE={}", bundle.display()))
            .arg("-D")
            .arg(format!("INFO_PLIST={}", info.display()))
            .arg("-p")
            .arg(BUNDLE_POLICY);
    } else {
        cmd.arg("-p").arg(FLAT_POLICY);
    }
    let child = cmd
        .arg(&worker)
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()?;
    Ok(WorkerProcess::from_child(child))
}

#[cfg(target_os = "linux")]
fn launch_isolated(host: &InstalledPdfHost, channel: WorkerEndpoint) -> io::Result<WorkerProcess> {
    use std::process::{Command, Stdio};

    // On Linux, `iris-pdf-worker` preloads Poppler/Cairo and then immediately
    // self-seals with Landlock (empty ruleset) + PR_SET_NO_NEW_PRIVS + seccomp-bpf
    // + setrlimit, verifying denials BEFORE emitting READY or reading any PDF bytes.
    let worker = host.worker_path.canonicalize()?;
    let (stdin, stdout) = channel.into_stdio()?;
    let child = Command::new(&worker)
        .env_clear()
        .current_dir("/")
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()?;
    Ok(WorkerProcess::from_child(child))
}

#[cfg(target_os = "windows")]
fn launch_isolated(host: &InstalledPdfHost, channel: WorkerEndpoint) -> io::Result<WorkerProcess> {
    win_sandbox::launch(&host.worker_path, channel)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn launch_isolated(
    _host: &InstalledPdfHost,
    _channel: WorkerEndpoint,
) -> io::Result<WorkerProcess> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "windows")]
mod win_sandbox {
    use super::*;
    use crate::platform::pdf::channel::OwnedHandle;
    use std::{
        ffi::c_void,
        os::windows::ffi::OsStrExt,
        ptr::{null, null_mut},
        sync::atomic::{AtomicU64, Ordering},
    };
    use windows_sys::Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, GENERIC_WRITE, GetLastError, HANDLE,
            HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, LocalFree, SetHandleInformation,
        },
        Security::{
            ACL, EqualSid, FreeSid, GetTokenInformation, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
            TOKEN_QUERY, TokenAppContainerSid, TokenCapabilities,
        },
        Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
        System::Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken,
            PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW,
            TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
        },
    };

    static PROFILE_SEQ: AtomicU64 = AtomicU64::new(1);

    const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
    const PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES: usize = 0x0002_0009;
    const PROC_THREAD_ATTRIBUTE_JOB_LIST: usize = 0x0002_000D;

    const JOB_OBJECT_LIMIT_ACTIVE_PROCESS: u32 = 0x0000_0008;
    const JOB_OBJECT_LIMIT_PROCESS_MEMORY: u32 = 0x0000_0100;
    const JOB_OBJECT_LIMIT_JOB_MEMORY: u32 = 0x0000_0200;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const JOB_OBJECT_EXTENDED_LIMIT_INFO_CLASS: u32 = 9;

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        vals: [u64; 6],
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInfo {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInfo {
        basic: JobObjectBasicLimitInfo,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[repr(C)]
    struct TrusteeW {
        multiple_trustee: *mut TrusteeW,
        multiple_trustee_operation: u32,
        trustee_form: u32,
        trustee_type: u32,
        name: *mut u16,
    }

    #[repr(C)]
    struct ExplicitAccessW {
        permissions: u32,
        mode: u32,
        inheritance: u32,
        trustee: TrusteeW,
    }

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attrs: *const c_void, name: *const u16) -> HANDLE;
        fn SetInformationJobObject(job: HANDLE, class: u32, info: *const c_void, len: u32) -> i32;
        fn IsProcessInJob(process: HANDLE, job: HANDLE, result: *mut i32) -> i32;
        fn LoadLibraryExW(name: *const u16, file: HANDLE, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *const c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
    }

    #[link(name = "userenv")]
    unsafe extern "system" {
        fn CreateAppContainerProfile(
            name: *const u16,
            display_name: *const u16,
            description: *const u16,
            capabilities: *const SID_AND_ATTRIBUTES,
            capability_count: u32,
            sid: *mut *mut c_void,
        ) -> i32;
        fn DeleteAppContainerProfile(name: *const u16) -> i32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetNamedSecurityInfoW(
            name: *const u16,
            object_type: u32,
            sec_info: u32,
            owner: *mut *mut c_void,
            group: *mut *mut c_void,
            dacl: *mut *mut ACL,
            sacl: *mut *mut ACL,
            sd: *mut *mut c_void,
        ) -> u32;
        fn SetEntriesInAclW(
            count: u32,
            entries: *const ExplicitAccessW,
            old_acl: *const ACL,
            new_acl: *mut *mut ACL,
        ) -> u32;
        fn SetNamedSecurityInfoW(
            name: *mut u16,
            object_type: u32,
            sec_info: u32,
            owner: *mut c_void,
            group: *mut c_void,
            dacl: *mut ACL,
            sacl: *mut ACL,
        ) -> u32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn win32_path(p: &Path) -> PathBuf {
        let s = p.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
            PathBuf::from(format!(r"\\{stripped}"))
        } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
            PathBuf::from(stripped)
        } else {
            p.to_path_buf()
        }
    }

    fn wide_path(p: &Path) -> Vec<u16> {
        win32_path(p)
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    struct AcProfile {
        name: Vec<u16>,
        sid: *mut c_void,
        granted_paths: Vec<PathBuf>,
    }

    // SAFETY: AcProfile exclusively owns its Win32 SID allocation and profile name;
    // it is moved once into `WorkerProcess` and dropped on worker teardown.
    unsafe impl Send for AcProfile {}
    // SAFETY: Only accessed via `&mut` or single ownership.
    unsafe impl Sync for AcProfile {}

    impl AcProfile {
        fn create() -> io::Result<Self> {
            let pid = std::process::id();
            let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
            let name = wide(&format!("iris.next.pdf.{pid}.{seq}"));
            let display = wide("Iris PDF Worker");
            let desc = wide("Disposable isolated offline PDF page worker");
            let mut sid: *mut c_void = null_mut();
            // SAFETY: valid NUL-terminated UTF-16 strings and null capabilities (zero caps).
            let hr = unsafe {
                CreateAppContainerProfile(
                    name.as_ptr(),
                    display.as_ptr(),
                    desc.as_ptr(),
                    null(),
                    0,
                    &mut sid,
                )
            };
            if hr != 0 || sid.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "failed to create fresh AppContainer profile",
                ));
            }
            Ok(Self {
                name,
                sid,
                granted_paths: Vec::new(),
            })
        }
    }

    impl Drop for AcProfile {
        fn drop(&mut self) {
            const REVOKE_ACCESS: u32 = 4;
            if !self.sid.is_null() {
                // Revoke any temporary per-page NTFS ACEs in reverse order (worker, then parent)
                // before freeing the SID and deleting the disposable profile.
                for path in self.granted_paths.drain(..).rev() {
                    let _ = update_sid_ace(&path, self.sid, 0, REVOKE_ACCESS);
                }
                // SAFETY: SID allocated by CreateAppContainerProfile.
                unsafe {
                    FreeSid(self.sid);
                }
            }
            if !self.name.is_empty() {
                // SAFETY: valid profile name created by this process.
                unsafe {
                    let _ = DeleteAppContainerProfile(self.name.as_ptr());
                }
            }
        }
    }

    fn step_err(step: &'static str, err: io::Error) -> io::Error {
        io::Error::new(err.kind(), format!("{step}: {err}"))
    }

    fn last_err(step: &'static str) -> io::Error {
        step_err(step, io::Error::last_os_error())
    }

    fn verify_no_loopback_exemption(sid: *mut c_void) -> io::Result<()> {
        type NetIsoGetConfigFn =
            unsafe extern "system" fn(*mut u32, *mut *mut SID_AND_ATTRIBUTES) -> u32;

        let dll = wide("api-ms-win-net-isolation-l1-1-0.dll");
        // SAFETY: LOAD_LIBRARY_SEARCH_SYSTEM32 restricts resolution strictly to System32.
        let module =
            unsafe { LoadLibraryExW(dll.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return Err(last_err("LoadLibraryExW(net-isolation)"));
        }
        struct LibGuard(*mut c_void);
        impl Drop for LibGuard {
            fn drop(&mut self) {
                // SAFETY: module handle loaded by LoadLibraryExW above.
                unsafe {
                    FreeLibrary(self.0);
                }
            }
        }
        let _lib = LibGuard(module);

        // SAFETY: NUL-terminated ASCII symbol name on loaded system module.
        let proc = unsafe {
            GetProcAddress(
                module,
                c"NetworkIsolationGetAppContainerConfig".as_ptr().cast(),
            )
        };
        if proc.is_null() {
            return Err(last_err(
                "GetProcAddress(NetworkIsolationGetAppContainerConfig)",
            ));
        }
        // SAFETY: symbol ABI matches NetworkIsolationGetAppContainerConfig.
        let get_config = unsafe { std::mem::transmute::<*const c_void, NetIsoGetConfigFn>(proc) };

        let mut count: u32 = 0;
        let mut entries: *mut SID_AND_ATTRIBUTES = null_mut();
        // SAFETY: queries system AppContainer loopback exemption list.
        let status = unsafe { get_config(&mut count, &mut entries) };
        if status != 0 {
            return Err(step_err(
                "NetworkIsolationGetAppContainerConfig",
                io::Error::from_raw_os_error(status as i32),
            ));
        }
        let result = (|| {
            if count > 0 && entries.is_null() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            for i in 0..count as usize {
                // SAFETY: entries contains `count` valid SID_AND_ATTRIBUTES items.
                let entry = unsafe { &*entries.add(i) };
                if entry.Sid.is_null() || unsafe { EqualSid(entry.Sid, sid) } != 0 {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
            }
            Ok(())
        })();
        if !entries.is_null() {
            // SAFETY: allocated by NetworkIsolationGetAppContainerConfig.
            unsafe {
                LocalFree(entries.cast());
            }
        }
        result
    }

    fn verify_suspended(process: HANDLE, job: HANDLE, sid: *mut c_void) -> io::Result<()> {
        let mut in_job: i32 = 0;
        // SAFETY: valid process and job handles.
        if unsafe { IsProcessInJob(process, job, &mut in_job) } == 0 || in_job == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "IsProcessInJob failed or false",
            ));
        }
        let mut token: HANDLE = null_mut();
        // SAFETY: valid suspended process handle.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 || token.is_null() {
            return Err(last_err("OpenProcessToken"));
        }
        let token = OwnedHandle(token);

        let mut buf = [0usize; 32];
        let mut ret_len: u32 = 0;
        // SAFETY: querying TokenAppContainerSid into pointer-aligned buffer.
        if unsafe {
            GetTokenInformation(
                token.raw(),
                TokenAppContainerSid,
                buf.as_mut_ptr().cast(),
                std::mem::size_of_val(&buf) as u32,
                &mut ret_len,
            )
        } == 0
            || (ret_len as usize) < std::mem::size_of::<*mut c_void>()
        {
            return Err(last_err("GetTokenInformation(TokenAppContainerSid)"));
        }
        let actual_sid = buf[0] as *mut c_void;
        if actual_sid.is_null() || unsafe { EqualSid(actual_sid, sid) } == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "AppContainer SID mismatch",
            ));
        }

        // Verify zero AppContainer capabilities.
        buf.fill(0);
        ret_len = 0;
        // SAFETY: querying TokenCapabilities into pointer-aligned buffer.
        if unsafe {
            GetTokenInformation(
                token.raw(),
                TokenCapabilities,
                buf.as_mut_ptr().cast(),
                std::mem::size_of_val(&buf) as u32,
                &mut ret_len,
            )
        } == 0
            || ret_len < 4
        {
            return Err(last_err("GetTokenInformation(TokenCapabilities)"));
        }
        let cap_count = buf[0] as u32;
        if cap_count != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("unexpected AppContainer capability count {cap_count}"),
            ));
        }
        verify_no_loopback_exemption(sid)
    }

    fn update_sid_ace(
        path: &Path,
        sid: *mut c_void,
        permissions: u32,
        mode: u32,
    ) -> io::Result<()> {
        const SE_FILE_OBJECT: u32 = 1;
        const DACL_SECURITY_INFORMATION: u32 = 4;
        const NO_INHERITANCE: u32 = 0;
        const TRUSTEE_IS_SID: u32 = 0;
        const TRUSTEE_IS_UNKNOWN: u32 = 0;

        let mut path_w = wide_path(path);
        let mut old_dacl: *mut ACL = null_mut();
        let mut sd: *mut c_void = null_mut();
        // SAFETY: reads DACL of the target object.
        let rc = unsafe {
            GetNamedSecurityInfoW(
                path_w.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut old_dacl,
                null_mut(),
                &mut sd,
            )
        };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        let ea = ExplicitAccessW {
            permissions,
            mode,
            inheritance: NO_INHERITANCE,
            trustee: TrusteeW {
                multiple_trustee: null_mut(),
                multiple_trustee_operation: 0,
                trustee_form: TRUSTEE_IS_SID,
                trustee_type: TRUSTEE_IS_UNKNOWN,
                name: sid.cast(),
            },
        };
        let mut new_dacl: *mut ACL = null_mut();
        // SAFETY: applies GRANT_ACCESS or REVOKE_ACCESS for the disposable SID only.
        let rc2 = unsafe { SetEntriesInAclW(1, &ea, old_dacl, &mut new_dacl) };
        if !sd.is_null() {
            unsafe {
                LocalFree(sd);
            }
        }
        if rc2 != 0 || new_dacl.is_null() {
            return Err(io::Error::from_raw_os_error(rc2 as i32));
        }
        // SAFETY: writes updated DACL back to ONLY the single target object.
        let rc3 = unsafe {
            SetNamedSecurityInfoW(
                path_w.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                new_dacl,
                null_mut(),
            )
        };
        unsafe {
            LocalFree(new_dacl.cast());
        }
        if rc3 != 0 {
            return Err(io::Error::from_raw_os_error(rc3 as i32));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn dacl_ace_count(path: &Path) -> io::Result<u16> {
        const SE_FILE_OBJECT: u32 = 1;
        const DACL_SECURITY_INFORMATION: u32 = 4;

        let path_w = wide_path(path);
        let mut dacl: *mut ACL = null_mut();
        let mut sd: *mut c_void = null_mut();
        // SAFETY: reads DACL header of target file/directory.
        let rc = unsafe {
            GetNamedSecurityInfoW(
                path_w.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut sd,
            )
        };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        let count = if dacl.is_null() {
            0
        } else {
            // SAFETY: valid ACL pointer returned inside `sd` by GetNamedSecurityInfoW.
            unsafe { (*dacl).AceCount }
        };
        if !sd.is_null() {
            unsafe {
                LocalFree(sd);
            }
        }
        Ok(count)
    }

    /// Grant non-inheritable READ+EXECUTE on ONLY the single worker executable
    /// and its immediate directory object (never inheritable, so sibling files
    /// remain denied) when running from a developer/temp tree lacking
    /// ALL APPLICATION PACKAGES access — matching `probe_component_windows.py`.
    /// Records every granted path on `profile` so `AcProfile::drop` always
    /// revokes the temporary ACEs on both failure and worker exit.
    fn grant_worker_rx_only(worker: &Path, profile: &mut AcProfile) -> io::Result<()> {
        const FILE_GENERIC_READ_EXECUTE: u32 = 0x0012_00A9;
        const GRANT_ACCESS: u32 = 1;

        let clean = win32_path(worker);
        if let Some(parent) = clean.parent() {
            let parent_buf = parent.to_path_buf();
            update_sid_ace(
                &parent_buf,
                profile.sid,
                FILE_GENERIC_READ_EXECUTE,
                GRANT_ACCESS,
            )
            .map_err(|e| step_err("grant_non_inheritable_ace(parent)", e))?;
            profile.granted_paths.push(parent_buf);
        }
        update_sid_ace(&clean, profile.sid, FILE_GENERIC_READ_EXECUTE, GRANT_ACCESS)
            .map_err(|e| step_err("grant_non_inheritable_ace(worker)", e))?;
        profile.granted_paths.push(clean);
        Ok(())
    }

    fn spawn_once(
        worker: &Path,
        handles: &mut [HANDLE; 3],
        job: HANDLE,
        sid: *mut c_void,
    ) -> Result<PROCESS_INFORMATION, (&'static str, io::Error)> {
        let mut attr_size: usize = 0;
        // SAFETY: query required attribute list buffer size for 3 attributes.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), 3, 0, &mut attr_size);
        }
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || attr_size == 0 {
            return Err((
                "InitializeProcThreadAttributeList(size)",
                io::Error::last_os_error(),
            ));
        }
        let mut attr_buf = vec![0usize; attr_size.div_ceil(std::mem::size_of::<usize>())];
        let attr_list = attr_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        // SAFETY: pointer-aligned buffer is at least `attr_size` bytes.
        if unsafe { InitializeProcThreadAttributeList(attr_list, 3, 0, &mut attr_size) } == 0 {
            return Err((
                "InitializeProcThreadAttributeList(init)",
                io::Error::last_os_error(),
            ));
        }
        struct AttrListGuard(LPPROC_THREAD_ATTRIBUTE_LIST);
        impl Drop for AttrListGuard {
            fn drop(&mut self) {
                // SAFETY: initialized by InitializeProcThreadAttributeList.
                unsafe {
                    DeleteProcThreadAttributeList(self.0);
                }
            }
        }
        let _guard = AttrListGuard(attr_list);

        let mut caps = SECURITY_CAPABILITIES {
            AppContainerSid: sid,
            Capabilities: null_mut(),
            CapabilityCount: 0,
            Reserved: 0,
        };
        let mut job_handle = job;
        for (attr, ptr, len) in [
            (
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                handles.as_mut_ptr().cast::<c_void>(),
                std::mem::size_of_val(handles),
            ),
            (
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                (&mut caps as *mut SECURITY_CAPABILITIES).cast::<c_void>(),
                std::mem::size_of::<SECURITY_CAPABILITIES>(),
            ),
            (
                PROC_THREAD_ATTRIBUTE_JOB_LIST,
                (&mut job_handle as *mut HANDLE).cast::<c_void>(),
                std::mem::size_of::<HANDLE>(),
            ),
        ] {
            // SAFETY: pointers remain valid through CreateProcessW below.
            if unsafe {
                UpdateProcThreadAttribute(attr_list, 0, attr, ptr, len, null_mut(), null_mut())
            } == 0
            {
                return Err(("UpdateProcThreadAttribute", io::Error::last_os_error()));
            }
        }

        let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = handles[0];
        startup.StartupInfo.hStdOutput = handles[1];
        startup.StartupInfo.hStdError = handles[2];
        startup.lpAttributeList = attr_list;

        let clean = win32_path(worker);
        let worker_dir = clean.parent().ok_or((
            "worker.parent",
            io::Error::from(io::ErrorKind::InvalidInput),
        ))?;
        let app = wide_path(&clean);
        let mut cmdline = wide(&format!("\"{}\"", clean.display()));
        let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let dir_str = worker_dir.to_string_lossy();
        let cwd = wide_path(worker_dir);
        // Case-insensitively sorted double-NUL Unicode environment block matching
        // `probe_component_windows.py` without exposing any real user profile path.
        let env_block = wide(&format!(
            "APPDATA={dir_str}\0HOME={dir_str}\0LOCALAPPDATA={dir_str}\0SystemRoot={sysroot}\0TEMP={dir_str}\0TMP={dir_str}\0TMPDIR={dir_str}\0USERPROFILE={dir_str}\0WINDIR={sysroot}\0"
        ));
        let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let flags = CREATE_SUSPENDED
            | CREATE_UNICODE_ENVIRONMENT
            | EXTENDED_STARTUPINFO_PRESENT
            | CREATE_NO_WINDOW;
        // SAFETY: all pointers and attribute buffers remain live during CreateProcessW.
        let ok = unsafe {
            CreateProcessW(
                app.as_ptr(),
                cmdline.as_mut_ptr(),
                null(),
                null(),
                1,
                flags,
                env_block.as_ptr().cast(),
                cwd.as_ptr(),
                &startup.StartupInfo,
                &mut info,
            )
        };
        if ok == 0 {
            return Err(("CreateProcessW", io::Error::last_os_error()));
        }
        Ok(info)
    }

    pub(super) fn launch(worker: &Path, channel: WorkerEndpoint) -> io::Result<WorkerProcess> {
        let mut profile = AcProfile::create()?;
        // SAFETY: create anonymous Job Object with 384 MiB cap, 1 process max, kill on close.
        let job_raw = unsafe { CreateJobObjectW(null(), null()) };
        if job_raw.is_null() {
            return Err(last_err("CreateJobObjectW"));
        }
        let job = OwnedHandle(job_raw);
        let limits = JobObjectExtendedLimitInfo {
            basic: JobObjectBasicLimitInfo {
                limit_flags: JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                    | JOB_OBJECT_LIMIT_PROCESS_MEMORY
                    | JOB_OBJECT_LIMIT_JOB_MEMORY
                    | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                active_process_limit: 1,
                ..Default::default()
            },
            process_memory_limit: MEMORY as usize,
            job_memory_limit: MEMORY as usize,
            ..Default::default()
        };
        // SAFETY: struct matches JOBOBJECT_EXTENDED_LIMIT_INFORMATION.
        if unsafe {
            SetInformationJobObject(
                job.raw(),
                JOB_OBJECT_EXTENDED_LIMIT_INFO_CLASS,
                (&limits as *const JobObjectExtendedLimitInfo).cast(),
                std::mem::size_of::<JobObjectExtendedLimitInfo>() as u32,
            )
        } == 0
        {
            return Err(last_err("SetInformationJobObject"));
        }

        let nul_name = wide("NUL");
        // SAFETY: open NUL device for worker stderr.
        let nul_raw = unsafe {
            CreateFileW(
                nul_name.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if nul_raw == INVALID_HANDLE_VALUE || nul_raw.is_null() {
            return Err(last_err("CreateFileW(NUL)"));
        }
        let nul = OwnedHandle(nul_raw);

        let mut handles = [
            channel.stdin_read.raw(),
            channel.stdout_write.raw(),
            nul.raw(),
        ];
        for &h in &handles {
            // SAFETY: mark ONLY the 3 HANDLE_LIST handles inheritable.
            if unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
                return Err(last_err("SetHandleInformation"));
            }
        }

        const ERROR_DIRECTORY: i32 = 267;
        let info = match spawn_once(worker, &mut handles, job.raw(), profile.sid) {
            Ok(info) => info,
            Err(("CreateProcessW", err))
                if matches!(
                    err.raw_os_error(),
                    Some(code) if code == ERROR_ACCESS_DENIED as i32 || code == ERROR_DIRECTORY
                ) =>
            {
                grant_worker_rx_only(worker, &mut profile)?;
                spawn_once(worker, &mut handles, job.raw(), profile.sid)
                    .map_err(|(step, e)| step_err(step, e))?
            }
            Err((step, err)) => return Err(step_err(step, err)),
        };
        // Drop parent copies of child endpoint handles immediately.
        drop(channel);
        drop(nul);

        let process = OwnedHandle(info.hProcess);
        let thread = OwnedHandle(info.hThread);
        if let Err(err) = verify_suspended(process.raw(), job.raw(), profile.sid) {
            // SAFETY: terminate suspended unverified process and wait before profile cleanup.
            unsafe {
                TerminateProcess(process.raw(), 1067);
                WaitForSingleObject(process.raw(), 3000);
            }
            drop(thread);
            drop(process);
            drop(job);
            return Err(err);
        }
        // SAFETY: resume the verified suspended main thread.
        if unsafe { ResumeThread(thread.raw()) } != 1 {
            unsafe {
                TerminateProcess(process.raw(), 1067);
                WaitForSingleObject(process.raw(), 3000);
            }
            drop(thread);
            drop(process);
            drop(job);
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        drop(thread);
        Ok(WorkerProcess::from_handles(
            process,
            Some(job),
            Some(Box::new(profile)),
            info.dwProcessId,
        ))
    }
}

#[cfg(test)]
pub(crate) fn allow_missing_system_pdf_backend_in_tests() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("IRIS_REQUIRE_PDF_WORKER").is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage_dir(worker_bytes: &[u8], manifest: Option<&str>) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let exe = root.join(if cfg!(windows) { "iris.exe" } else { "iris" });
        fs::write(&exe, b"fake-host").unwrap();
        let worker = root.join(WORKER_NAME);
        fs::write(&worker, worker_bytes).unwrap();
        if let Some(text) = manifest {
            fs::write(root.join(DIGEST_NAME), text).unwrap();
        }
        (dir, exe)
    }

    #[test]
    fn sibling_verification_fails_closed_on_missing_tampered_or_symlinked_worker() {
        let payload = b"sample-worker-binary";
        let digest = hex_encode(&content_sha256(payload));

        // Missing manifest -> None.
        let (_d, exe) = stage_dir(payload, None);
        assert!(verify_sibling(&exe).is_none());

        // Mismatched digest -> None.
        let bad = "0".repeat(64);
        let (_d, exe) = stage_dir(payload, Some(&bad));
        assert!(verify_sibling(&exe).is_none());

        // Valid digest -> verified host, but post-startup tamper fails launch check.
        let (_d, exe) = stage_dir(payload, Some(&format!("{digest}  {WORKER_NAME}\n")));
        let host = verify_sibling(&exe).unwrap();
        assert!(!host.revocation().is_cancelled());
        fs::write(
            exe.parent().unwrap().join(WORKER_NAME),
            b"tampered-worker-bin!",
        )
        .unwrap();
        assert!(FileStamp::verify(&host.worker_path, Some(&host.stamp)).is_err());

        // Symlinked worker or manifest -> refused.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let real = root.join("real-worker");
            fs::write(&real, payload).unwrap();
            let exe = root.join("iris");
            fs::write(&exe, b"host").unwrap();
            symlink(&real, root.join(WORKER_NAME)).unwrap();
            fs::write(root.join(DIGEST_NAME), format!("{digest}\n")).unwrap();
            assert!(verify_sibling(&exe).is_none());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_app_bundle_requires_sealed_resources_digest_not_macos_dir_digest() {
        let payload = b"sample-bundle-worker";
        let digest = hex_encode(&content_sha256(payload));
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().canonicalize().unwrap().join("Iris.app");
        let contents = app.join("Contents");
        let macos = contents.join("MacOS");
        let resources = contents.join("Resources");
        fs::create_dir_all(&macos).unwrap();
        fs::create_dir_all(&resources).unwrap();
        fs::write(contents.join("Info.plist"), b"<plist/>").unwrap();
        let exe = macos.join("iris");
        fs::write(&exe, b"fake-host").unwrap();
        fs::write(macos.join(WORKER_NAME), payload).unwrap();

        // Digest inside Contents/MacOS/ must NOT be accepted for a .app bundle.
        fs::write(macos.join(DIGEST_NAME), format!("{digest}\n")).unwrap();
        assert!(verify_sibling(&exe).is_none());
        fs::remove_file(macos.join(DIGEST_NAME)).unwrap();

        // Matching digest inside Contents/Resources/ is verified.
        fs::write(resources.join(DIGEST_NAME), format!("{digest}\n")).unwrap();
        assert!(verify_sibling(&exe).is_some());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_appcontainer_worker_handshake_and_render_smoke() {
        use crate::platform::pdf::{channel::WorkerChannel, fixture, record};
        use std::time::{Duration, Instant};

        let worker_bin = std::env::var_os("IRIS_PDF_WORKER_BIN")
            .map(PathBuf::from)
            .or_else(|| {
                let exe = std::env::current_exe().ok()?;
                let mut cur = exe.parent()?;
                for _ in 0..5 {
                    let candidate = cur.join(WORKER_NAME);
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                    cur = cur.parent()?;
                }
                None
            });
        let Some(worker_bin) = worker_bin.filter(|p| p.is_file()) else {
            assert!(
                std::env::var_os("IRIS_REQUIRE_PDF_WORKER").is_none(),
                "IRIS_REQUIRE_PDF_WORKER set but iris-pdf-worker.exe missing"
            );
            return;
        };

        let stage = tempfile::tempdir().unwrap();
        let root = stage.path().canonicalize().unwrap();
        let fake_exe = root.join("iris.exe");
        let staged = root.join(WORKER_NAME);
        fs::write(&fake_exe, b"host").unwrap();
        fs::copy(&worker_bin, &staged).unwrap();
        let digest = hex_encode(&content_sha256(&fs::read(&staged).unwrap()));
        fs::write(root.join(DIGEST_NAME), format!("{digest}\n")).unwrap();
        let host = verify_sibling(&fake_exe).expect("verify_sibling failed");
        let before_dir_aces = win_sandbox::dacl_ace_count(&root).expect("dacl_ace_count(root)");
        let before_worker_aces =
            win_sandbox::dacl_ace_count(&staged).expect("dacl_ace_count(staged)");

        let (mut chan, endpoint) =
            WorkerChannel::pair(Duration::from_millis(15)).expect("WorkerChannel::pair failed");
        let deadline = Deadline::after(Duration::from_secs(12));
        let mut child = host
            .launch(endpoint, deadline)
            .expect("host.launch (AppContainer) failed");

        let mut ready = [0u8; 8];
        let mut got = 0;
        let start = Instant::now();
        while got < ready.len() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timed out waiting for READY (got={got}, exit={:?})",
                child.try_wait()
            );
            match chan.read(&mut ready[got..]) {
                Ok(0) => panic!(
                    "worker closed stdout before READY (got={got}, exit={:?})",
                    child.try_wait()
                ),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => panic!("read READY failed: {e:?} (exit={:?})", child.try_wait()),
            }
        }
        assert_eq!(ready, record::READY);

        let pdf = fixture::sample(2);
        let mut req = Vec::with_capacity(8 + pdf.len());
        req.extend_from_slice(&(pdf.len() as u32).to_le_bytes());
        req.extend_from_slice(&1u32.to_le_bytes());
        req.extend_from_slice(&pdf);
        let mut sent = 0;
        while sent < req.len() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timed out writing PDF request"
            );
            match chan.write(&req[sent..]) {
                Ok(0) => panic!("write returned 0 (exit={:?})", child.try_wait()),
                Ok(n) => sent += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => panic!("write request failed: {e:?} (exit={:?})", child.try_wait()),
            }
        }
        chan.shutdown_write().expect("shutdown_write failed");

        let mut reply = Vec::new();
        let mut chunk = [0u8; 65536];
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(12),
                "timed out reading reply (bytes={}, exit={:?})",
                reply.len(),
                child.try_wait()
            );
            match chan.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => reply.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => panic!("read reply failed: {e:?} (exit={:?})", child.try_wait()),
            }
        }
        let code = loop {
            if let Some(code) = child.try_wait().expect("try_wait failed") {
                break code;
            }
            assert!(
                start.elapsed() < Duration::from_secs(12),
                "worker did not exit after EOF"
            );
        };
        assert_eq!(
            code,
            0,
            "worker exited with code {code} (reply_len={})",
            reply.len()
        );
        assert!(reply.len() >= 20, "short reply: {}", reply.len());
        drop(chan);
        drop(child);
        assert_eq!(
            win_sandbox::dacl_ace_count(&staged).expect("dacl_ace_count(staged) after"),
            before_worker_aces,
            "worker executable leaked temporary AppContainer ACE"
        );
        assert_eq!(
            win_sandbox::dacl_ace_count(&root).expect("dacl_ace_count(root) after"),
            before_dir_aces,
            "worker parent directory leaked temporary AppContainer ACE"
        );
    }
}
