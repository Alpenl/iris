//! Linux Poppler-GLib + Cairo offline renderer sealed with mandatory Linux
//! Landlock LSM (fail-closed when unavailable), `PR_SET_NO_NEW_PRIVS`, strict
//! allowlist seccomp-bpf (with `x86_64` x32 ABI kill guard and W^X `PROT_EXEC`
//! denial), and `setrlimit` BEFORE emitting READY or reading untrusted PDF bytes.
use crate::protocol::SANDBOX_LANDLOCK_UNAVAILABLE;
#[cfg(target_os = "linux")]
use crate::protocol::{
    BACKEND_UNAVAILABLE, FAILED, Frame, MAX_CHUNK, MAX_INPUT_BYTES, PASSWORD,
    SANDBOX_LANDLOCK_RESTRICT, SANDBOX_LANDLOCK_RULESET, SANDBOX_NO_NEW_PRIVS, SANDBOX_RLIMIT_GET,
    SANDBOX_RLIMIT_SET, SANDBOX_SECCOMP_FAILED, SIZE, bgra_stride_and_len, check_page_bounds,
    scaled_dimensions, verify_sandbox_denials,
};
#[cfg(target_os = "linux")]
use std::{
    ffi::{CStr, c_char, c_double, c_int, c_void},
    ptr::null_mut,
};

// Landlock syscall numbers are identical on x86_64 and aarch64 Linux.
#[cfg(target_os = "linux")]
const SYS_LANDLOCK_CREATE_RULESET: u16 = 444;
#[cfg(target_os = "linux")]
const SYS_LANDLOCK_RESTRICT_SELF: u16 = 446;
#[cfg(target_os = "linux")]
const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;

// Linux `include/uapi/linux/landlock.h` access/scope bitmasks.
const LANDLOCK_ACCESS_FS_V1_ALL: u64 = 0x1fff;
const LANDLOCK_ACCESS_FS_REFER: u64 = 1 << 13;
const LANDLOCK_ACCESS_FS_TRUNCATE: u64 = 1 << 14;
const LANDLOCK_ACCESS_FS_IOCTL_DEV: u64 = 1 << 15;
const LANDLOCK_ACCESS_NET_BIND_TCP: u64 = 1 << 0;
const LANDLOCK_ACCESS_NET_CONNECT_TCP: u64 = 1 << 1;
const LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
const LANDLOCK_SCOPE_SIGNAL: u64 = 1 << 1;

// Linux `include/uapi/linux/filter.h` + `seccomp.h` cBPF constants.
const BPF_LD_W_ABS: u16 = 0x20;
const BPF_JMP_JEQ_K: u16 = 0x15;
const BPF_JMP_JGE_K: u16 = 0x35;
const BPF_JMP_JSET_K: u16 = 0x45;
const BPF_RET_K: u16 = 0x06;

const SECCOMP_DATA_NR_OFFSET: u32 = 0;
const SECCOMP_DATA_ARCH_OFFSET: u32 = 4;
// Little-endian low 32 bits of `seccomp_data.args[2]` (`prot` for `mmap`/`mprotect`).
const SECCOMP_DATA_ARG2_LO_OFFSET: u32 = 32;

const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
const SECCOMP_RET_ERRNO_EACCES: u32 = 0x0005_0000 | LINUX_EACCES;
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
const LINUX_EACCES: u32 = 13;
const LINUX_PROT_EXEC: u32 = 0x4;

const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;
const AUDIT_ARCH_AARCH64: u32 = 0xC000_00B7;
/// Linux `arch/x86/include/uapi/asm/unistd.h`: `__X32_SYSCALL_BIT`.
/// x32 ABI syscalls share `AUDIT_ARCH_X86_64` and set bit 30 in `seccomp_data.nr`.
const X32_SYSCALL_BIT: u32 = 0x4000_0000;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LandlockRulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

const _: () = assert!(std::mem::size_of::<LandlockRulesetAttr>() == 24);

/// Validates the raw return value from `landlock_create_ruleset(NULL, 0, VERSION)`.
/// Always fails closed when Landlock is absent, disabled, or blocked (`raw_abi < 1`,
/// including `ENOSYS` and `EOPNOTSUPP`) — never silently proceeds unisolated.
fn validate_landlock_abi(raw_abi: isize) -> Result<u32, u8> {
    if raw_abi < 1 {
        return Err(SANDBOX_LANDLOCK_UNAVAILABLE);
    }
    Ok(u32::try_from(raw_abi).unwrap_or(u32::MAX))
}

/// Builds an empty Landlock ruleset denying all filesystem operations (ABI v1+),
/// TCP bind/connect (ABI v4+), and external abstract UNIX socket / signal scoping
/// (ABI v6+), together with the exact UAPI struct size expected by that ABI.
fn landlock_ruleset_for_abi(abi: u32) -> Result<(LandlockRulesetAttr, usize), u8> {
    if abi < 1 {
        return Err(SANDBOX_LANDLOCK_UNAVAILABLE);
    }
    let mut handled_access_fs = LANDLOCK_ACCESS_FS_V1_ALL;
    if abi >= 2 {
        handled_access_fs |= LANDLOCK_ACCESS_FS_REFER;
    }
    if abi >= 3 {
        handled_access_fs |= LANDLOCK_ACCESS_FS_TRUNCATE;
    }
    if abi >= 5 {
        handled_access_fs |= LANDLOCK_ACCESS_FS_IOCTL_DEV;
    }
    let handled_access_net = if abi >= 4 {
        LANDLOCK_ACCESS_NET_BIND_TCP | LANDLOCK_ACCESS_NET_CONNECT_TCP
    } else {
        0
    };
    let scoped = if abi >= 6 {
        LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET | LANDLOCK_SCOPE_SIGNAL
    } else {
        0
    };
    let attr_size = if abi >= 6 {
        24
    } else if abi >= 4 {
        16
    } else {
        8
    };
    Ok((
        LandlockRulesetAttr {
            handled_access_fs,
            handled_access_net,
            scoped,
        },
        attr_size,
    ))
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SockFilter {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

const fn bpf(code: u16, jt: u8, jf: u8, k: u32) -> SockFilter {
    SockFilter { code, jt, jf, k }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinuxArch {
    X86_64,
    Aarch64,
}

/// Strict post-seal allowlist for `x86_64` Linux (Poppler-GLib + Cairo + glibc
/// single-threaded in-memory rendering over pre-opened stdio socketpairs).
/// Every syscall not listed here (and not in `X86_64_NO_EXEC_PROT`) is denied
/// with `EACCES`; wrong arch and x32 ABI (`nr >= 0x4000_0000`) kill the process.
const X86_64_ALLOWED: &[u32] = &[
    // Already-open fd I/O (stdin/stdout/stderr only; no path-taking syscalls).
    0,   // read
    1,   // write
    3,   // close
    5,   // fstat
    8,   // lseek
    17,  // pread64
    18,  // pwrite64
    19,  // readv
    20,  // writev
    72,  // fcntl
    221, // fadvise64
    // Memory management (`mmap`/`mprotect` are checked separately for !PROT_EXEC).
    11, // munmap
    12, // brk
    25, // mremap
    28, // madvise
    // Single-threaded runtime synchronization.
    24,  // sched_yield
    202, // futex
    204, // sched_getaffinity
    219, // restart_syscall
    273, // set_robust_list
    274, // get_robust_list
    324, // membarrier
    334, // rseq
    // Read-only process/system queries (cwd is `/`).
    39,  // getpid
    63,  // uname
    79,  // getcwd
    97,  // getrlimit
    99,  // sysinfo
    102, // getuid
    104, // getgid
    107, // geteuid
    108, // getegid
    110, // getppid
    186, // gettid
    // Time & CSPRNG.
    35,  // nanosleep
    96,  // gettimeofday
    201, // time
    228, // clock_gettime
    229, // clock_getres
    230, // clock_nanosleep
    318, // getrandom
    // Signal setup/return & clean process exit (no kill/tgkill).
    13,  // rt_sigaction
    14,  // rt_sigprocmask
    15,  // rt_sigreturn
    60,  // exit
    131, // sigaltstack
    231, // exit_group
];

/// `x86_64` memory syscalls permitted ONLY when `(args[2] & PROT_EXEC) == 0`.
const X86_64_NO_EXEC_PROT: &[u32] = &[
    9,  // mmap
    10, // mprotect
];

/// Strict post-seal allowlist for `aarch64` Linux.
const AARCH64_ALLOWED: &[u32] = &[
    // Already-open fd I/O.
    63,  // read
    64,  // write
    57,  // close
    80,  // fstat
    62,  // lseek
    67,  // pread64
    68,  // pwrite64
    65,  // readv
    66,  // writev
    25,  // fcntl
    223, // fadvise64
    // Memory management (`mmap`/`mprotect` are checked separately for !PROT_EXEC).
    215, // munmap
    214, // brk
    216, // mremap
    233, // madvise
    // Single-threaded runtime synchronization.
    124, // sched_yield
    98,  // futex
    123, // sched_getaffinity
    128, // restart_syscall
    99,  // set_robust_list
    100, // get_robust_list
    283, // membarrier
    293, // rseq
    // Read-only process/system queries (cwd is `/`).
    172, // getpid
    160, // uname
    17,  // getcwd
    179, // sysinfo
    174, // getuid
    176, // getgid
    175, // geteuid
    177, // getegid
    173, // getppid
    178, // gettid
    // Time & CSPRNG.
    101, // nanosleep
    169, // gettimeofday
    113, // clock_gettime
    114, // clock_getres
    115, // clock_nanosleep
    278, // getrandom
    // Signal setup/return & clean process exit (no kill/tgkill).
    134, // rt_sigaction
    135, // rt_sigprocmask
    139, // rt_sigreturn
    93,  // exit
    132, // sigaltstack
    94,  // exit_group
];

/// `aarch64` memory syscalls permitted ONLY when `(args[2] & PROT_EXEC) == 0`.
const AARCH64_NO_EXEC_PROT: &[u32] = &[
    222, // mmap
    226, // mprotect
];

impl LinuxArch {
    const fn audit_arch(self) -> u32 {
        match self {
            Self::X86_64 => AUDIT_ARCH_X86_64,
            Self::Aarch64 => AUDIT_ARCH_AARCH64,
        }
    }

    const fn allowed(self) -> &'static [u32] {
        match self {
            Self::X86_64 => X86_64_ALLOWED,
            Self::Aarch64 => AARCH64_ALLOWED,
        }
    }

    const fn no_exec_prot(self) -> &'static [u32] {
        match self {
            Self::X86_64 => X86_64_NO_EXEC_PROT,
            Self::Aarch64 => AARCH64_NO_EXEC_PROT,
        }
    }
}

const _: () = {
    assert!(X86_64_ALLOWED.len() + X86_64_NO_EXEC_PROT.len() + 2 <= u8::MAX as usize);
    assert!(AARCH64_ALLOWED.len() + AARCH64_NO_EXEC_PROT.len() + 2 <= u8::MAX as usize);
};

/// Builds a strict default-deny cBPF seccomp filter for `arch`:
/// 1. Kills the process on any `seccomp_data.arch` mismatch (`SECCOMP_RET_KILL_PROCESS`).
/// 2. On `x86_64`, kills the process on any x32 ABI / high-bit syscall (`nr >= 0x4000_0000`).
/// 3. Allows only explicitly allowlisted syscalls, enforcing `(args[2] & PROT_EXEC) == 0`
///    on `mmap`/`mprotect`.
/// 4. Denies every other syscall (including `io_uring_*`, network, FS, process/thread
///    creation, IPC, and future kernel syscalls) with `EACCES`.
fn build_seccomp_filter(arch: LinuxArch) -> Vec<SockFilter> {
    let allowed = arch.allowed();
    let no_exec = arch.no_exec_prot();
    let u = allowed.len();
    let p = no_exec.len();
    let x32_guard_len = usize::from(arch == LinuxArch::X86_64) * 2;
    let mut prog = Vec::with_capacity(4 + x32_guard_len + u + p + 5);

    // 1. Validate `seccomp_data.arch`, then load `seccomp_data.nr`.
    prog.extend_from_slice(&[
        bpf(BPF_LD_W_ABS, 0, 0, SECCOMP_DATA_ARCH_OFFSET),
        bpf(BPF_JMP_JEQ_K, 1, 0, arch.audit_arch()),
        bpf(BPF_RET_K, 0, 0, SECCOMP_RET_KILL_PROCESS),
        bpf(BPF_LD_W_ABS, 0, 0, SECCOMP_DATA_NR_OFFSET),
    ]);

    // 2. Block x86_64 x32 ABI (`nr >= __X32_SYSCALL_BIT`) immediately with KILL_PROCESS.
    if arch == LinuxArch::X86_64 {
        prog.extend_from_slice(&[
            bpf(BPF_JMP_JGE_K, 0, 1, X32_SYSCALL_BIT),
            bpf(BPF_RET_K, 0, 0, SECCOMP_RET_KILL_PROCESS),
        ]);
    }

    // 3. Unconditional allowlist -> jump to `ALLOW` (at `tail + 3`).
    for (idx, &nr) in allowed.iter().enumerate() {
        let jt = u8::try_from((u - idx) + p + 2).expect("seccomp jump offset fits u8");
        prog.push(bpf(BPF_JMP_JEQ_K, jt, 0, nr));
    }

    // 4. `mmap`/`mprotect` -> jump to `CHECK_PROT` (at `tail + 1`).
    for (j, &nr) in no_exec.iter().enumerate() {
        let jt = u8::try_from(p - j).expect("seccomp prot jump offset fits u8");
        prog.push(bpf(BPF_JMP_JEQ_K, jt, 0, nr));
    }

    // 5. Tail:
    //    [tail + 0] Default deny (`SECCOMP_RET_ERRNO_EACCES`)
    //    [tail + 1] CHECK_PROT: load low 32 bits of `seccomp_data.args[2]` (`prot`)
    //    [tail + 2] If `prot & PROT_EXEC != 0`, jump to [tail + 4] (DENY); else fall through
    //    [tail + 3] ALLOW (`SECCOMP_RET_ALLOW`)
    //    [tail + 4] DENY (`SECCOMP_RET_ERRNO_EACCES`)
    prog.extend_from_slice(&[
        bpf(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO_EACCES),
        bpf(BPF_LD_W_ABS, 0, 0, SECCOMP_DATA_ARG2_LO_OFFSET),
        bpf(BPF_JMP_JSET_K, 1, 0, LINUX_PROT_EXEC),
        bpf(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW),
        bpf(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO_EACCES),
    ]);

    prog
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const HOST_LINUX_ARCH: Option<LinuxArch> = Some(LinuxArch::X86_64);
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const HOST_LINUX_ARCH: Option<LinuxArch> = Some(LinuxArch::Aarch64);
#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
const HOST_LINUX_ARCH: Option<LinuxArch> = None;

// Compile-time verification on Linux that every syscall number & constant matches `libc`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const _: () = {
    const EXPECTED: &[u32] = &[
        libc::SYS_read as u32,
        libc::SYS_write as u32,
        libc::SYS_close as u32,
        libc::SYS_fstat as u32,
        libc::SYS_lseek as u32,
        libc::SYS_pread64 as u32,
        libc::SYS_pwrite64 as u32,
        libc::SYS_readv as u32,
        libc::SYS_writev as u32,
        libc::SYS_fcntl as u32,
        libc::SYS_fadvise64 as u32,
        libc::SYS_munmap as u32,
        libc::SYS_brk as u32,
        libc::SYS_mremap as u32,
        libc::SYS_madvise as u32,
        libc::SYS_sched_yield as u32,
        libc::SYS_futex as u32,
        libc::SYS_sched_getaffinity as u32,
        libc::SYS_restart_syscall as u32,
        libc::SYS_set_robust_list as u32,
        libc::SYS_get_robust_list as u32,
        libc::SYS_membarrier as u32,
        libc::SYS_rseq as u32,
        libc::SYS_getpid as u32,
        libc::SYS_uname as u32,
        libc::SYS_getcwd as u32,
        libc::SYS_getrlimit as u32,
        libc::SYS_sysinfo as u32,
        libc::SYS_getuid as u32,
        libc::SYS_getgid as u32,
        libc::SYS_geteuid as u32,
        libc::SYS_getegid as u32,
        libc::SYS_getppid as u32,
        libc::SYS_gettid as u32,
        libc::SYS_nanosleep as u32,
        libc::SYS_gettimeofday as u32,
        libc::SYS_time as u32,
        libc::SYS_clock_gettime as u32,
        libc::SYS_clock_getres as u32,
        libc::SYS_clock_nanosleep as u32,
        libc::SYS_getrandom as u32,
        libc::SYS_rt_sigaction as u32,
        libc::SYS_rt_sigprocmask as u32,
        libc::SYS_rt_sigreturn as u32,
        libc::SYS_exit as u32,
        libc::SYS_sigaltstack as u32,
        libc::SYS_exit_group as u32,
    ];
    assert!(EXPECTED.len() == X86_64_ALLOWED.len());
    let mut i = 0;
    while i < EXPECTED.len() {
        assert!(X86_64_ALLOWED[i] == EXPECTED[i]);
        i += 1;
    }
    assert!(X86_64_NO_EXEC_PROT[0] == libc::SYS_mmap as u32);
    assert!(X86_64_NO_EXEC_PROT[1] == libc::SYS_mprotect as u32);
    assert!(LINUX_EACCES == libc::EACCES as u32);
    assert!(LINUX_PROT_EXEC == libc::PROT_EXEC as u32);
    assert!(SYS_LANDLOCK_CREATE_RULESET as libc::c_long == libc::SYS_landlock_create_ruleset);
    assert!(SYS_LANDLOCK_RESTRICT_SELF as libc::c_long == libc::SYS_landlock_restrict_self);
};

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const _: () = {
    const EXPECTED: &[u32] = &[
        libc::SYS_read as u32,
        libc::SYS_write as u32,
        libc::SYS_close as u32,
        libc::SYS_fstat as u32,
        libc::SYS_lseek as u32,
        libc::SYS_pread64 as u32,
        libc::SYS_pwrite64 as u32,
        libc::SYS_readv as u32,
        libc::SYS_writev as u32,
        libc::SYS_fcntl as u32,
        libc::SYS_fadvise64 as u32,
        libc::SYS_munmap as u32,
        libc::SYS_brk as u32,
        libc::SYS_mremap as u32,
        libc::SYS_madvise as u32,
        libc::SYS_sched_yield as u32,
        libc::SYS_futex as u32,
        libc::SYS_sched_getaffinity as u32,
        libc::SYS_restart_syscall as u32,
        libc::SYS_set_robust_list as u32,
        libc::SYS_get_robust_list as u32,
        libc::SYS_membarrier as u32,
        libc::SYS_rseq as u32,
        libc::SYS_getpid as u32,
        libc::SYS_uname as u32,
        libc::SYS_getcwd as u32,
        libc::SYS_sysinfo as u32,
        libc::SYS_getuid as u32,
        libc::SYS_getgid as u32,
        libc::SYS_geteuid as u32,
        libc::SYS_getegid as u32,
        libc::SYS_getppid as u32,
        libc::SYS_gettid as u32,
        libc::SYS_nanosleep as u32,
        libc::SYS_gettimeofday as u32,
        libc::SYS_clock_gettime as u32,
        libc::SYS_clock_getres as u32,
        libc::SYS_clock_nanosleep as u32,
        libc::SYS_getrandom as u32,
        libc::SYS_rt_sigaction as u32,
        libc::SYS_rt_sigprocmask as u32,
        libc::SYS_rt_sigreturn as u32,
        libc::SYS_exit as u32,
        libc::SYS_sigaltstack as u32,
        libc::SYS_exit_group as u32,
    ];
    assert!(EXPECTED.len() == AARCH64_ALLOWED.len());
    let mut i = 0;
    while i < EXPECTED.len() {
        assert!(AARCH64_ALLOWED[i] == EXPECTED[i]);
        i += 1;
    }
    assert!(AARCH64_NO_EXEC_PROT[0] == libc::SYS_mmap as u32);
    assert!(AARCH64_NO_EXEC_PROT[1] == libc::SYS_mprotect as u32);
    assert!(LINUX_EACCES == libc::EACCES as u32);
    assert!(LINUX_PROT_EXEC == libc::PROT_EXEC as u32);
    assert!(SYS_LANDLOCK_CREATE_RULESET as libc::c_long == libc::SYS_landlock_create_ruleset);
    assert!(SYS_LANDLOCK_RESTRICT_SELF as libc::c_long == libc::SYS_landlock_restrict_self);
};

#[cfg(target_os = "linux")]
#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *mut c_char,
}

#[cfg(target_os = "linux")]
struct NativeSymbols {
    _poppler_lib: *mut c_void,
    _cairo_lib: *mut c_void,
    poppler_new_from_data:
        unsafe extern "C" fn(*const c_char, c_int, *const c_char, *mut *mut GError) -> *mut c_void,
    poppler_get_n_pages: unsafe extern "C" fn(*mut c_void) -> c_int,
    poppler_get_page: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    poppler_page_get_size: unsafe extern "C" fn(*mut c_void, *mut c_double, *mut c_double),
    poppler_page_render: unsafe extern "C" fn(*mut c_void, *mut c_void),
    poppler_page_get_text: unsafe extern "C" fn(*mut c_void) -> *mut c_char,
    g_object_unref: unsafe extern "C" fn(*mut c_void),
    g_free: unsafe extern "C" fn(*mut c_void),
    g_error_free: unsafe extern "C" fn(*mut GError),
    cairo_surface_for_data:
        unsafe extern "C" fn(*mut u8, c_int, c_int, c_int, c_int) -> *mut c_void,
    cairo_surface_create: unsafe extern "C" fn(c_int, c_int, c_int) -> *mut c_void,
    cairo_create: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    cairo_set_source_rgb: unsafe extern "C" fn(*mut c_void, c_double, c_double, c_double),
    cairo_paint: unsafe extern "C" fn(*mut c_void),
    cairo_scale: unsafe extern "C" fn(*mut c_void, c_double, c_double),
    cairo_destroy: unsafe extern "C" fn(*mut c_void),
    cairo_surface_flush: unsafe extern "C" fn(*mut c_void),
    cairo_surface_destroy: unsafe extern "C" fn(*mut c_void),
}

#[cfg(target_os = "linux")]
unsafe fn load_sym<T: Copy>(lib: *mut c_void, name: &CStr) -> Result<T, u8> {
    // SAFETY: `lib` is a valid dlopen handle and `name` is a NUL-terminated symbol name.
    let ptr = unsafe { libc::dlsym(lib, name.as_ptr()) };
    if ptr.is_null() {
        return Err(BACKEND_UNAVAILABLE);
    }
    // SAFETY: caller ensures `T` matches the C ABI function pointer signature.
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

#[cfg(target_os = "linux")]
impl NativeSymbols {
    fn load() -> Result<Self, u8> {
        let open = |name: &CStr| -> Result<*mut c_void, u8> {
            // SAFETY: static C strings passed to dlopen with RTLD_NOW | RTLD_LOCAL.
            let lib = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            (!lib.is_null()).then_some(lib).ok_or(BACKEND_UNAVAILABLE)
        };
        let poppler_lib = open(c"libpoppler-glib.so.8")?;
        let cairo_lib = open(c"libcairo.so.2")?;
        // SAFETY: symbol signatures match libpoppler-glib-8 / libcairo-2 C headers.
        let syms = unsafe {
            Self {
                _poppler_lib: poppler_lib,
                _cairo_lib: cairo_lib,
                poppler_new_from_data: load_sym(poppler_lib, c"poppler_document_new_from_data")?,
                poppler_get_n_pages: load_sym(poppler_lib, c"poppler_document_get_n_pages")?,
                poppler_get_page: load_sym(poppler_lib, c"poppler_document_get_page")?,
                poppler_page_get_size: load_sym(poppler_lib, c"poppler_page_get_size")?,
                poppler_page_render: load_sym(poppler_lib, c"poppler_page_render")?,
                poppler_page_get_text: load_sym(poppler_lib, c"poppler_page_get_text")?,
                g_object_unref: load_sym(poppler_lib, c"g_object_unref")?,
                g_free: load_sym(poppler_lib, c"g_free")?,
                g_error_free: load_sym(poppler_lib, c"g_error_free")?,
                cairo_surface_for_data: load_sym(
                    cairo_lib,
                    c"cairo_image_surface_create_for_data",
                )?,
                cairo_surface_create: load_sym(cairo_lib, c"cairo_image_surface_create")?,
                cairo_create: load_sym(cairo_lib, c"cairo_create")?,
                cairo_set_source_rgb: load_sym(cairo_lib, c"cairo_set_source_rgb")?,
                cairo_paint: load_sym(cairo_lib, c"cairo_paint")?,
                cairo_scale: load_sym(cairo_lib, c"cairo_scale")?,
                cairo_destroy: load_sym(cairo_lib, c"cairo_destroy")?,
                cairo_surface_flush: load_sym(cairo_lib, c"cairo_surface_flush")?,
                cairo_surface_destroy: load_sym(cairo_lib, c"cairo_surface_destroy")?,
            }
        };
        // Warm up Cairo/pixman one-time state before engaging Landlock + seccomp.
        unsafe {
            let s = (syms.cairo_surface_create)(0, 1, 1);
            if !s.is_null() {
                let cr = (syms.cairo_create)(s);
                if !cr.is_null() {
                    (syms.cairo_destroy)(cr);
                }
                (syms.cairo_surface_destroy)(s);
            }
        }
        Ok(syms)
    }
}

#[cfg(target_os = "linux")]
fn apply_rlimits() -> Result<(), u8> {
    for (resource, value) in [
        (libc::RLIMIT_CPU, 6u64),
        (libc::RLIMIT_FSIZE, 0),
        (libc::RLIMIT_CORE, 0),
        (libc::RLIMIT_NOFILE, 64),
    ] {
        let mut limits = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit initializes both fields on success.
        if unsafe { libc::getrlimit(resource, &mut limits) } != 0 {
            return Err(SANDBOX_RLIMIT_GET);
        }
        limits.rlim_cur = limits.rlim_cur.min(value);
        limits.rlim_max = limits.rlim_max.min(value);
        // SAFETY: setrlimit copies the struct before returning.
        if unsafe { libc::setrlimit(resource, &limits) } != 0 {
            return Err(SANDBOX_RLIMIT_SET);
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_landlock() -> Result<(), u8> {
    // SAFETY: querying ABI version takes null attr + size 0 + VERSION flag.
    let raw_abi = unsafe {
        libc::syscall(
            libc::c_long::from(SYS_LANDLOCK_CREATE_RULESET),
            null_mut::<c_void>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    let abi = validate_landlock_abi(raw_abi as isize)?;
    let (attr, attr_size) = landlock_ruleset_for_abi(abi)?;
    // SAFETY: `attr` is a repr(C) LandlockRulesetAttr whose leading `attr_size`
    // bytes (8, 16, or 24) match the queried Landlock ABI version.
    let fd = unsafe {
        libc::syscall(
            libc::c_long::from(SYS_LANDLOCK_CREATE_RULESET),
            (&raw const attr).cast::<c_void>(),
            attr_size,
            0u32,
        )
    };
    if fd < 0 {
        return Err(SANDBOX_LANDLOCK_RULESET);
    }
    // SAFETY: `fd` is a valid descriptor from landlock_create_ruleset; close unconditionally.
    let restricted = unsafe {
        libc::syscall(
            libc::c_long::from(SYS_LANDLOCK_RESTRICT_SELF),
            fd as c_int,
            0u32,
        )
    };
    unsafe { libc::close(fd as c_int) };
    if restricted != 0 {
        return Err(SANDBOX_LANDLOCK_RESTRICT);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_seccomp() -> Result<(), u8> {
    #[repr(C)]
    struct SockFprog {
        len: u16,
        filter: *const SockFilter,
    }
    const SECCOMP_SET_MODE_FILTER: libc::c_long = 1;

    let arch = HOST_LINUX_ARCH.ok_or(SANDBOX_SECCOMP_FAILED)?;
    let prog = build_seccomp_filter(arch);
    let len = u16::try_from(prog.len()).map_err(|_| SANDBOX_SECCOMP_FAILED)?;
    let fprog = SockFprog {
        len,
        filter: prog.as_ptr(),
    };
    // SAFETY: fprog points to a valid cBPF filter installed after NO_NEW_PRIVS.
    if unsafe { libc::syscall(libc::SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0u32, &fprog) } != 0 {
        return Err(SANDBOX_SECCOMP_FAILED);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub struct Backend {
    syms: NativeSymbols,
}

#[cfg(target_os = "linux")]
impl Backend {
    pub fn init_and_seal() -> Result<Self, u8> {
        let syms = NativeSymbols::load()?;
        apply_rlimits()?;
        // PR_SET_NO_NEW_PRIVS is mandatory before Landlock & unprivileged seccomp.
        // SAFETY: prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) has no pointer arguments.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return Err(SANDBOX_NO_NEW_PRIVS);
        }
        apply_landlock()?;
        apply_seccomp()?;
        verify_sandbox_denials()?;
        Ok(Self { syms })
    }

    pub fn render(&self, pdf: &[u8], number: u32) -> Result<Frame, u8> {
        if number == 0
            || (pdf.len() as u64) > MAX_INPUT_BYTES
            || c_int::try_from(pdf.len()).is_err()
        {
            return Err(SIZE);
        }
        // SAFETY: `pdf` stays alive across poppler_document_new_from_data and rendering.
        unsafe {
            let mut gerr: *mut GError = null_mut();
            let doc = (self.syms.poppler_new_from_data)(
                pdf.as_ptr().cast::<c_char>(),
                pdf.len() as c_int,
                null_mut(),
                &mut gerr,
            );
            if doc.is_null() {
                let code = if !gerr.is_null() {
                    let c = (*gerr).code;
                    (self.syms.g_error_free)(gerr);
                    // PopplerError::POPPLER_ERROR_ENCRYPTED == 1.
                    if c == 1 { PASSWORD } else { FAILED }
                } else {
                    FAILED
                };
                return Err(code);
            }
            let result = self.render_document(doc, number);
            (self.syms.g_object_unref)(doc);
            result
        }
    }

    unsafe fn render_document(&self, doc: *mut c_void, number: u32) -> Result<Frame, u8> {
        // SAFETY: `doc` is a valid non-null PopplerDocument owned by the caller.
        unsafe {
            let count = check_page_bounds(i64::from((self.syms.poppler_get_n_pages)(doc)), number)?;
            let page = (self.syms.poppler_get_page)(doc, (number - 1) as c_int);
            if page.is_null() {
                return Err(FAILED);
            }
            let rendered = self.render_page(page, count);
            (self.syms.g_object_unref)(page);
            rendered
        }
    }

    unsafe fn render_page(&self, page: *mut c_void, count: u32) -> Result<Frame, u8> {
        const CAIRO_FORMAT_ARGB32: c_int = 0;
        // SAFETY: `page` is a valid non-null PopplerPage owned by the caller.
        unsafe {
            let (mut w, mut h): (c_double, c_double) = (0.0, 0.0);
            (self.syms.poppler_page_get_size)(page, &mut w, &mut h);
            let (width, height) = scaled_dimensions(w, h).ok_or(FAILED)?;
            let (stride, len) = bgra_stride_and_len(width, height)?;
            // Zero-init avoids double-filling 16 MiB before Cairo paints opaque white.
            let mut bgra = vec![0u8; len];
            let surface = (self.syms.cairo_surface_for_data)(
                bgra.as_mut_ptr(),
                CAIRO_FORMAT_ARGB32,
                width as c_int,
                height as c_int,
                stride as c_int,
            );
            if surface.is_null() {
                return Err(FAILED);
            }
            let cr = (self.syms.cairo_create)(surface);
            if cr.is_null() {
                (self.syms.cairo_surface_destroy)(surface);
                return Err(FAILED);
            }
            (self.syms.cairo_set_source_rgb)(cr, 1.0, 1.0, 1.0);
            (self.syms.cairo_paint)(cr);
            (self.syms.cairo_scale)(cr, f64::from(width) / w, f64::from(height) / h);
            (self.syms.poppler_page_render)(page, cr);
            (self.syms.cairo_surface_flush)(surface);
            (self.syms.cairo_destroy)(cr);
            (self.syms.cairo_surface_destroy)(surface);

            let text_ptr = (self.syms.poppler_page_get_text)(page);
            let text = if !text_ptr.is_null() {
                let raw = CStr::from_ptr(text_ptr).to_bytes();
                let owned = (raw.len() <= MAX_CHUNK)
                    .then(|| std::str::from_utf8(raw).ok().map(str::trim))
                    .flatten()
                    .filter(|s| !s.is_empty())
                    .map(|s| s.as_bytes().to_vec())
                    .unwrap_or_default();
                (self.syms.g_free)(text_ptr.cast());
                owned
            } else {
                Vec::new()
            };
            Ok(Frame {
                count,
                width,
                height,
                bgra,
                text,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exact 64-byte little-endian layout of Linux `struct seccomp_data`.
    #[derive(Clone, Copy)]
    struct SeccompData {
        nr: u32,
        arch: u32,
        ip: u64,
        args: [u64; 6],
    }

    impl SeccompData {
        fn new(arch: u32, nr: u32) -> Self {
            Self {
                nr,
                arch,
                ip: 0,
                args: [0; 6],
            }
        }

        fn with_args(arch: u32, nr: u32, args: [u64; 6]) -> Self {
            Self {
                nr,
                arch,
                ip: 0,
                args,
            }
        }

        fn to_bytes(self) -> [u8; 64] {
            let mut out = [0u8; 64];
            out[0..4].copy_from_slice(&self.nr.to_le_bytes());
            out[4..8].copy_from_slice(&self.arch.to_le_bytes());
            out[8..16].copy_from_slice(&self.ip.to_le_bytes());
            for (idx, arg) in self.args.iter().enumerate() {
                let start = 16 + idx * 8;
                out[start..start + 8].copy_from_slice(&arg.to_le_bytes());
            }
            out
        }
    }

    /// Statically verifies Linux `seccomp_check_filter` invariants on `prog`:
    /// bounded length, allowed opcodes, aligned loads within 64-byte `seccomp_data`,
    /// forward-only in-bounds jumps, and terminal `BPF_RET_K`.
    fn verify_cbpf_program(prog: &[SockFilter]) {
        assert!(!prog.is_empty() && prog.len() <= 4096);
        assert_eq!(prog.last().unwrap().code, BPF_RET_K);
        let mut acc_init = false;
        for (pc, insn) in prog.iter().enumerate() {
            match insn.code {
                BPF_LD_W_ABS => {
                    assert!(
                        insn.k < 64 && insn.k % 4 == 0,
                        "pc {pc}: invalid seccomp_data offset {}",
                        insn.k
                    );
                    assert_eq!((insn.jt, insn.jf), (0, 0));
                    acc_init = true;
                }
                BPF_JMP_JEQ_K | BPF_JMP_JGE_K | BPF_JMP_JSET_K => {
                    assert!(acc_init, "pc {pc}: jump before accumulator load");
                    let t = pc + 1 + usize::from(insn.jt);
                    let f = pc + 1 + usize::from(insn.jf);
                    assert!(t < prog.len(), "pc {pc}: jt target {t} out of bounds");
                    assert!(f < prog.len(), "pc {pc}: jf target {f} out of bounds");
                }
                BPF_RET_K => {
                    assert_eq!((insn.jt, insn.jf), (0, 0));
                }
                other => panic!("pc {pc}: unexpected BPF opcode {other:#x}"),
            }
        }
    }

    /// Executes cBPF `prog` against `data` exactly as the Linux kernel does.
    fn eval_cbpf(prog: &[SockFilter], data: SeccompData) -> u32 {
        let bytes = data.to_bytes();
        let mut pc = 0usize;
        let mut acc = 0u32;
        for _ in 0..=prog.len() {
            let insn = prog[pc];
            match insn.code {
                BPF_LD_W_ABS => {
                    let off = insn.k as usize;
                    acc = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
                    pc += 1;
                }
                BPF_JMP_JEQ_K => {
                    pc += 1 + usize::from(if acc == insn.k { insn.jt } else { insn.jf });
                }
                BPF_JMP_JGE_K => {
                    pc += 1 + usize::from(if acc >= insn.k { insn.jt } else { insn.jf });
                }
                BPF_JMP_JSET_K => {
                    pc += 1 + usize::from(if (acc & insn.k) != 0 {
                        insn.jt
                    } else {
                        insn.jf
                    });
                }
                BPF_RET_K => return insn.k,
                other => panic!("unsupported opcode {other:#x}"),
            }
        }
        panic!("cBPF program failed to terminate");
    }

    #[test]
    fn seccomp_filter_has_valid_cbpf_structure_and_unique_allowlist() {
        for arch in [LinuxArch::X86_64, LinuxArch::Aarch64] {
            let prog = build_seccomp_filter(arch);
            verify_cbpf_program(&prog);
            let mut seen = std::collections::BTreeSet::new();
            for &nr in arch.allowed().iter().chain(arch.no_exec_prot()) {
                assert!(nr < X32_SYSCALL_BIT, "allowed nr {nr} has x32/high bit");
                assert!(
                    seen.insert(nr),
                    "duplicate allowed syscall {nr} on {arch:?}"
                );
            }
        }
    }

    #[test]
    fn seccomp_blocks_wrong_arch_and_x86_64_x32_abi_counterexamples() {
        const AUDIT_ARCH_I386: u32 = 0x4000_0003;

        let x86_prog = build_seccomp_filter(LinuxArch::X86_64);
        let arm_prog = build_seccomp_filter(LinuxArch::Aarch64);

        // Wrong architecture always kills the process.
        for bad_arch in [AUDIT_ARCH_I386, AUDIT_ARCH_AARCH64, 0, u32::MAX] {
            assert_eq!(
                eval_cbpf(&x86_prog, SeccompData::new(bad_arch, 0)),
                SECCOMP_RET_KILL_PROCESS,
                "x86_64 filter must kill arch {bad_arch:#x}"
            );
        }
        for bad_arch in [AUDIT_ARCH_I386, AUDIT_ARCH_X86_64, 0, u32::MAX] {
            assert_eq!(
                eval_cbpf(&arm_prog, SeccompData::new(bad_arch, 63)),
                SECCOMP_RET_KILL_PROCESS,
                "aarch64 filter must kill arch {bad_arch:#x}"
            );
        }

        // IR-002 counterexamples: x86_64 x32 ABI syscalls share AUDIT_ARCH_X86_64
        // with __X32_SYSCALL_BIT (0x4000_0000) set in nr. Every one MUST kill process.
        for x32_nr in [
            X32_SYSCALL_BIT,       // x32 read (0x4000_0000 | 0)
            X32_SYSCALL_BIT | 1,   // x32 write
            X32_SYSCALL_BIT | 41,  // x32 socket
            X32_SYSCALL_BIT | 42,  // x32 connect
            X32_SYSCALL_BIT | 257, // x32 openat
            X32_SYSCALL_BIT | 425, // x32 io_uring_setup
            X32_SYSCALL_BIT | 520, // x32 execve
            0x8000_0000,
            u32::MAX,
        ] {
            assert_eq!(
                eval_cbpf(&x86_prog, SeccompData::new(AUDIT_ARCH_X86_64, x32_nr)),
                SECCOMP_RET_KILL_PROCESS,
                "x86_64 filter must kill x32/high-bit syscall {x32_nr:#x}"
            );
        }
    }

    #[test]
    fn seccomp_blocks_io_uring_net_fs_exec_ipc_and_only_allows_pdf_allowlist() {
        // IR-002 counterexamples: io_uring (425..=427) + network + FS + exec/clone + escape surface.
        let x86_denied = [
            2,   // open
            41,  // socket
            42,  // connect
            49,  // bind
            56,  // clone
            57,  // fork
            58,  // vfork
            59,  // execve
            62,  // kill
            85,  // creat
            101, // ptrace
            157, // prctl
            165, // mount
            234, // tgkill
            257, // openat
            262, // newfstatat
            272, // unshare
            302, // prlimit64
            307, // sendmmsg
            317, // seccomp
            319, // memfd_create
            321, // bpf
            322, // execveat
            323, // userfaultfd
            332, // statx
            425, // io_uring_setup
            426, // io_uring_enter
            427, // io_uring_register
            435, // clone3
            437, // openat2
            438, // pidfd_getfd
        ];
        let arm_denied = [
            56,  // openat
            79,  // newfstatat
            117, // ptrace
            129, // kill
            131, // tgkill
            167, // prctl
            198, // socket
            200, // bind
            203, // connect
            220, // clone
            221, // execve
            261, // prlimit64
            269, // sendmmsg
            277, // seccomp
            279, // memfd_create
            280, // bpf
            281, // execveat
            282, // userfaultfd
            291, // statx
            425, // io_uring_setup
            426, // io_uring_enter
            427, // io_uring_register
            435, // clone3
            437, // openat2
            438, // pidfd_getfd
        ];

        for (arch, denied_samples) in [
            (LinuxArch::X86_64, x86_denied.as_slice()),
            (LinuxArch::Aarch64, arm_denied.as_slice()),
        ] {
            let prog = build_seccomp_filter(arch);
            for &nr in denied_samples {
                assert_eq!(
                    eval_cbpf(&prog, SeccompData::new(arch.audit_arch(), nr)),
                    SECCOMP_RET_ERRNO_EACCES,
                    "{arch:?} must deny syscall {nr}"
                );
            }

            // Exhaustive sweep over [0, 1024): default-deny allowlist guarantees
            // ONLY explicitly allowlisted syscalls pass.
            let expected_allowed: std::collections::BTreeSet<u32> = arch
                .allowed()
                .iter()
                .chain(arch.no_exec_prot())
                .copied()
                .collect();
            for nr in 0..1024u32 {
                let got = eval_cbpf(&prog, SeccompData::new(arch.audit_arch(), nr));
                let want = if expected_allowed.contains(&nr) {
                    SECCOMP_RET_ALLOW
                } else {
                    SECCOMP_RET_ERRNO_EACCES
                };
                assert_eq!(got, want, "{arch:?} unexpected decision for syscall {nr}");
            }
        }
    }

    #[test]
    fn seccomp_enforces_no_prot_exec_on_mmap_and_mprotect_while_allowing_rw() {
        const PROT_NONE: u64 = 0;
        const PROT_READ: u64 = 1;
        const PROT_WRITE: u64 = 2;
        const PROT_EXEC: u64 = 4;

        for arch in [LinuxArch::X86_64, LinuxArch::Aarch64] {
            let prog = build_seccomp_filter(arch);
            for &nr in arch.no_exec_prot() {
                for safe_prot in [PROT_NONE, PROT_READ, PROT_READ | PROT_WRITE] {
                    let data = SeccompData::with_args(
                        arch.audit_arch(),
                        nr,
                        [0, 4096, safe_prot, 0, 0, 0],
                    );
                    assert_eq!(
                        eval_cbpf(&prog, data),
                        SECCOMP_RET_ALLOW,
                        "{arch:?} nr {nr} with prot {safe_prot:#x} must be allowed"
                    );
                }
                for exec_prot in [
                    PROT_EXEC,
                    PROT_READ | PROT_EXEC,
                    PROT_READ | PROT_WRITE | PROT_EXEC,
                ] {
                    let data = SeccompData::with_args(
                        arch.audit_arch(),
                        nr,
                        [0, 4096, exec_prot, 0, 0, 0],
                    );
                    assert_eq!(
                        eval_cbpf(&prog, data),
                        SECCOMP_RET_ERRNO_EACCES,
                        "{arch:?} nr {nr} with PROT_EXEC ({exec_prot:#x}) must be denied"
                    );
                }
            }
        }
    }

    #[test]
    fn landlock_fails_closed_when_unavailable_and_scales_abi_v1_through_v6() {
        // Counterexamples: ENOSYS/EOPNOTSUPP/EPERM return -1 from syscall; ABI 0 is invalid.
        for bad in [-1isize, -38, -95, 0] {
            assert_eq!(
                validate_landlock_abi(bad),
                Err(SANDBOX_LANDLOCK_UNAVAILABLE)
            );
        }
        assert_eq!(
            landlock_ruleset_for_abi(0),
            Err(SANDBOX_LANDLOCK_UNAVAILABLE)
        );

        // Normal controls: ABI v1..v6+ produce exact empty-ruleset masks and UAPI struct sizes.
        assert_eq!(
            landlock_ruleset_for_abi(validate_landlock_abi(1).unwrap()),
            Ok((
                LandlockRulesetAttr {
                    handled_access_fs: 0x1fff,
                    handled_access_net: 0,
                    scoped: 0,
                },
                8
            ))
        );
        assert_eq!(
            landlock_ruleset_for_abi(validate_landlock_abi(2).unwrap()),
            Ok((
                LandlockRulesetAttr {
                    handled_access_fs: 0x3fff,
                    handled_access_net: 0,
                    scoped: 0,
                },
                8
            ))
        );
        assert_eq!(
            landlock_ruleset_for_abi(validate_landlock_abi(3).unwrap()),
            Ok((
                LandlockRulesetAttr {
                    handled_access_fs: 0x7fff,
                    handled_access_net: 0,
                    scoped: 0,
                },
                8
            ))
        );
        assert_eq!(
            landlock_ruleset_for_abi(validate_landlock_abi(4).unwrap()),
            Ok((
                LandlockRulesetAttr {
                    handled_access_fs: 0x7fff,
                    handled_access_net: 0x3,
                    scoped: 0,
                },
                16
            ))
        );
        assert_eq!(
            landlock_ruleset_for_abi(validate_landlock_abi(5).unwrap()),
            Ok((
                LandlockRulesetAttr {
                    handled_access_fs: 0xffff,
                    handled_access_net: 0x3,
                    scoped: 0,
                },
                16
            ))
        );
        for abi in [6isize, 7] {
            assert_eq!(
                landlock_ruleset_for_abi(validate_landlock_abi(abi).unwrap()),
                Ok((
                    LandlockRulesetAttr {
                        handled_access_fs: 0xffff,
                        handled_access_net: 0x3,
                        scoped: 0x3,
                    },
                    24
                ))
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_kernel_enforces_seccomp_io_uring_and_x32_denials_in_forked_child() {
        #[repr(C)]
        struct SockFprog {
            len: u16,
            filter: *const SockFilter,
        }
        const SECCOMP_SET_MODE_FILTER: libc::c_long = 1;

        let arch = HOST_LINUX_ARCH.expect("Linux CI target is x86_64 or aarch64");
        // Build the filter BEFORE fork so the child uses only async-signal-safe syscalls.
        let prog = build_seccomp_filter(arch);
        let fprog = SockFprog {
            len: u16::try_from(prog.len()).unwrap(),
            filter: prog.as_ptr(),
        };

        // 1. Verify io_uring_setup, socket, openat, and PROT_EXEC mmap return EACCES
        //    while RW mmap + munmap + getpid succeed.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            unsafe {
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    libc::_exit(20);
                }
                if libc::syscall(libc::SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0u32, &fprog) != 0 {
                    libc::_exit(25);
                }
                let mut params = [0u32; 30];
                let r = libc::syscall(libc::SYS_io_uring_setup, 1u32, params.as_mut_ptr());
                if r != -1 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EACCES) {
                    libc::_exit(31);
                }
                let sock = libc::syscall(libc::SYS_socket, libc::AF_INET, libc::SOCK_STREAM, 0);
                if sock != -1
                    || std::io::Error::last_os_error().raw_os_error() != Some(libc::EACCES)
                {
                    libc::_exit(32);
                }
                let rwx = libc::mmap(
                    null_mut(),
                    4096,
                    libc::PROT_READ | libc::PROT_EXEC,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                );
                if rwx != libc::MAP_FAILED
                    || std::io::Error::last_os_error().raw_os_error() != Some(libc::EACCES)
                {
                    libc::_exit(33);
                }
                let rw = libc::mmap(
                    null_mut(),
                    4096,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                );
                if rw == libc::MAP_FAILED {
                    libc::_exit(34);
                }
                if libc::munmap(rw, 4096) != 0 {
                    libc::_exit(35);
                }
                if libc::getpid() <= 0 {
                    libc::_exit(36);
                }
                libc::_exit(0);
            }
        }
        let mut status: c_int = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "seccomp enforcement child failed: raw status {status:#x}"
        );

        // 2. On x86_64, verify x32 ABI syscall (0x4000_0000 | SYS_socket) kills child with SIGSYS.
        #[cfg(target_arch = "x86_64")]
        {
            let x32_pid = unsafe { libc::fork() };
            assert!(x32_pid >= 0, "fork failed");
            if x32_pid == 0 {
                unsafe {
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                        libc::_exit(20);
                    }
                    if libc::syscall(libc::SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0u32, &fprog) != 0
                    {
                        libc::_exit(25);
                    }
                    let x32_socket =
                        libc::c_long::from(X32_SYSCALL_BIT | (libc::SYS_socket as u32));
                    let _ = libc::syscall(x32_socket, libc::AF_INET, libc::SOCK_STREAM, 0);
                    libc::_exit(99);
                }
            }
            let mut x32_status: c_int = 0;
            assert_eq!(
                unsafe { libc::waitpid(x32_pid, &mut x32_status, 0) },
                x32_pid
            );
            assert!(
                libc::WIFSIGNALED(x32_status) && libc::WTERMSIG(x32_status) == libc::SIGSYS,
                "x32 syscall must terminate child with SIGSYS, got status {x32_status:#x}"
            );
        }
    }
}
