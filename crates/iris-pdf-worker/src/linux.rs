//! Linux Poppler-GLib + Cairo offline renderer sealed with Linux Landlock LSM,
//! `PR_SET_NO_NEW_PRIVS`, seccomp-bpf, and `setrlimit` BEFORE emitting READY
//! or reading any untrusted PDF bytes.
use crate::protocol::{
    FAILED, Frame, MAX_CHUNK, MAX_INPUT_BYTES, MAX_PAGES, PAGE_NUMBER, PASSWORD, SIZE,
    scaled_dimensions,
};
use std::{
    ffi::{CStr, c_char, c_double, c_int, c_void},
    fs::File,
    io,
    ptr::null_mut,
};

#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *mut c_char,
}

type PopplerNewFromData =
    unsafe extern "C" fn(*const c_char, c_int, *const c_char, *mut *mut GError) -> *mut c_void;
type PopplerGetNPages = unsafe extern "C" fn(*mut c_void) -> c_int;
type PopplerGetPage = unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void;
type PopplerPageGetSize = unsafe extern "C" fn(*mut c_void, *mut c_double, *mut c_double);
type PopplerPageRender = unsafe extern "C" fn(*mut c_void, *mut c_void);
type PopplerPageGetText = unsafe extern "C" fn(*mut c_void) -> *mut c_char;
type GObjectUnref = unsafe extern "C" fn(*mut c_void);
type GFree = unsafe extern "C" fn(*mut c_void);
type GErrorFree = unsafe extern "C" fn(*mut GError);

type CairoImageSurfaceCreateForData =
    unsafe extern "C" fn(*mut u8, c_int, c_int, c_int, c_int) -> *mut c_void;
type CairoImageSurfaceCreate = unsafe extern "C" fn(c_int, c_int, c_int) -> *mut c_void;
type CairoCreate = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type CairoSetSourceRgb = unsafe extern "C" fn(*mut c_void, c_double, c_double, c_double);
type CairoPaint = unsafe extern "C" fn(*mut c_void);
type CairoScale = unsafe extern "C" fn(*mut c_void, c_double, c_double);
type CairoDestroy = unsafe extern "C" fn(*mut c_void);
type CairoSurfaceFlush = unsafe extern "C" fn(*mut c_void);
type CairoSurfaceDestroy = unsafe extern "C" fn(*mut c_void);

struct NativeSymbols {
    _poppler_lib: *mut c_void,
    _cairo_lib: *mut c_void,
    poppler_new_from_data: PopplerNewFromData,
    poppler_get_n_pages: PopplerGetNPages,
    poppler_get_page: PopplerGetPage,
    poppler_page_get_size: PopplerPageGetSize,
    poppler_page_render: PopplerPageRender,
    poppler_page_get_text: PopplerPageGetText,
    g_object_unref: GObjectUnref,
    g_free: GFree,
    g_error_free: GErrorFree,
    cairo_surface_for_data: CairoImageSurfaceCreateForData,
    cairo_surface_create: CairoImageSurfaceCreate,
    cairo_create: CairoCreate,
    cairo_set_source_rgb: CairoSetSourceRgb,
    cairo_paint: CairoPaint,
    cairo_scale: CairoScale,
    cairo_destroy: CairoDestroy,
    cairo_surface_flush: CairoSurfaceFlush,
    cairo_surface_destroy: CairoSurfaceDestroy,
}

unsafe fn load_sym<T: Copy>(lib: *mut c_void, name: &CStr) -> Result<T, u8> {
    // SAFETY: `lib` is a valid dlopen handle and `name` is a NUL-terminated symbol name.
    let ptr = unsafe { libc::dlsym(lib, name.as_ptr()) };
    if ptr.is_null() {
        return Err(40);
    }
    // SAFETY: caller ensures `T` matches the C ABI function pointer signature.
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

impl NativeSymbols {
    fn load() -> Result<Self, u8> {
        // Pre-load Poppler + Cairo BEFORE sealing the process with Landlock/seccomp.
        // Fail closed with exit 40 if libpoppler-glib.so.8 or libcairo.so.2 is absent.
        // SAFETY: static C strings passed to dlopen with RTLD_NOW | RTLD_LOCAL.
        let poppler_lib = unsafe {
            libc::dlopen(
                c"libpoppler-glib.so.8".as_ptr(),
                libc::RTLD_NOW | libc::RTLD_LOCAL,
            )
        };
        if poppler_lib.is_null() {
            return Err(40);
        }
        // SAFETY: static C string passed to dlopen.
        let cairo_lib =
            unsafe { libc::dlopen(c"libcairo.so.2".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if cairo_lib.is_null() {
            return Err(40);
        }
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

fn apply_rlimits() -> Result<(), u8> {
    for (resource, value) in [
        (libc::RLIMIT_CPU, 6u64),
        (libc::RLIMIT_FSIZE, 0u64),
        (libc::RLIMIT_CORE, 0u64),
        (libc::RLIMIT_NOFILE, 64u64),
    ] {
        let mut limits = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit initializes both fields on success.
        if unsafe { libc::getrlimit(resource, &mut limits) } != 0 {
            return Err(30);
        }
        limits.rlim_cur = limits.rlim_cur.min(value);
        limits.rlim_max = limits.rlim_max.min(value);
        // SAFETY: setrlimit copies the struct before returning.
        if unsafe { libc::setrlimit(resource, &limits) } != 0 {
            return Err(21);
        }
    }
    Ok(())
}

fn apply_landlock() -> Result<(), u8> {
    // Landlock syscall numbers are identical on x86_64 and aarch64 Linux.
    const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
    const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;
    const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;

    #[repr(C)]
    struct LandlockRulesetAttr {
        handled_access_fs: u64,
    }

    // SAFETY: querying ABI version takes null attr + size 0 + VERSION flag.
    let abi = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            null_mut::<c_void>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if abi < 1 {
        let err = io::Error::last_os_error().raw_os_error().unwrap_or(0);
        // On kernels without Landlock (ENOSYS/EOPNOTSUPP), seccomp still blocks all fs/net.
        if err == libc::ENOSYS || err == libc::EOPNOTSUPP {
            return Ok(());
        }
        return Err(22);
    }

    // Empty ruleset handling all ABI v1 (+v2/v3 when available) filesystem ops = zero FS access.
    let mut handled: u64 = 0x1fff; // ABI v1: EXECUTE..MAKE_SYM
    if abi >= 2 {
        handled |= 1 << 13; // REFER
    }
    if abi >= 3 {
        handled |= 1 << 14; // TRUNCATE
    }
    let attr = LandlockRulesetAttr {
        handled_access_fs: handled,
    };
    // SAFETY: attr is a valid repr(C) struct of its exact size.
    let ruleset_fd = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            &attr as *const LandlockRulesetAttr,
            std::mem::size_of::<LandlockRulesetAttr>(),
            0u32,
        )
    };
    if ruleset_fd < 0 {
        return Err(23);
    }
    // SAFETY: ruleset_fd is a valid descriptor from landlock_create_ruleset.
    let restricted =
        unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset_fd as c_int, 0u32) };
    // SAFETY: close the ruleset fd unconditionally.
    unsafe { libc::close(ruleset_fd as c_int) };
    if restricted != 0 {
        return Err(24);
    }
    Ok(())
}

fn apply_seccomp() -> Result<(), u8> {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SockFilter {
        code: u16,
        jt: u8,
        jf: u8,
        k: u32,
    }
    #[repr(C)]
    struct SockFprog {
        len: u16,
        filter: *const SockFilter,
    }

    const BPF_LD: u16 = 0x00;
    const BPF_W: u16 = 0x00;
    const BPF_ABS: u16 = 0x20;
    const BPF_JMP: u16 = 0x05;
    const BPF_JEQ: u16 = 0x10;
    const BPF_K: u16 = 0x00;
    const BPF_RET: u16 = 0x06;

    const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
    const SECCOMP_RET_ERRNO_EACCES: u32 = 0x0005_0000 | (libc::EACCES as u32);
    const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_SET_MODE_FILTER: libc::c_long = 1;

    #[cfg(target_arch = "x86_64")]
    const AUDIT_ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const AUDIT_ARCH: u32 = 0xC000_00B7;

    #[cfg(target_arch = "x86_64")]
    const DENIED_SYSCALLS: &[u32] = &[
        libc::SYS_open as u32,
        libc::SYS_openat as u32,
        437, // openat2
        libc::SYS_creat as u32,
        libc::SYS_socket as u32,
        libc::SYS_connect as u32,
        libc::SYS_bind as u32,
        libc::SYS_listen as u32,
        libc::SYS_accept as u32,
        libc::SYS_accept4 as u32,
        libc::SYS_sendto as u32,
        libc::SYS_recvfrom as u32,
        libc::SYS_sendmsg as u32,
        libc::SYS_recvmsg as u32,
        libc::SYS_socketpair as u32,
        libc::SYS_execve as u32,
        libc::SYS_execveat as u32,
        libc::SYS_fork as u32,
        libc::SYS_vfork as u32,
        libc::SYS_clone as u32,
        435, // clone3
        libc::SYS_ptrace as u32,
        libc::SYS_unlink as u32,
        libc::SYS_unlinkat as u32,
        libc::SYS_rename as u32,
        libc::SYS_renameat as u32,
        libc::SYS_renameat2 as u32,
        libc::SYS_mkdir as u32,
        libc::SYS_mkdirat as u32,
    ];

    #[cfg(target_arch = "aarch64")]
    const DENIED_SYSCALLS: &[u32] = &[
        libc::SYS_openat as u32,
        437, // openat2
        libc::SYS_socket as u32,
        libc::SYS_connect as u32,
        libc::SYS_bind as u32,
        libc::SYS_listen as u32,
        libc::SYS_accept as u32,
        libc::SYS_accept4 as u32,
        libc::SYS_sendto as u32,
        libc::SYS_recvfrom as u32,
        libc::SYS_sendmsg as u32,
        libc::SYS_recvmsg as u32,
        libc::SYS_socketpair as u32,
        libc::SYS_execve as u32,
        libc::SYS_execveat as u32,
        libc::SYS_clone as u32,
        435, // clone3
        libc::SYS_ptrace as u32,
        libc::SYS_unlinkat as u32,
        libc::SYS_renameat as u32,
        libc::SYS_renameat2 as u32,
        libc::SYS_mkdirat as u32,
    ];

    let mut prog = Vec::with_capacity(DENIED_SYSCALLS.len() + 6);
    // Load seccomp_data.arch (offset 4) and kill on wrong arch.
    prog.push(SockFilter {
        code: BPF_LD | BPF_W | BPF_ABS,
        jt: 0,
        jf: 0,
        k: 4,
    });
    prog.push(SockFilter {
        code: BPF_JMP | BPF_JEQ | BPF_K,
        jt: 1,
        jf: 0,
        k: AUDIT_ARCH,
    });
    prog.push(SockFilter {
        code: BPF_RET | BPF_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_KILL_PROCESS,
    });
    // Load seccomp_data.nr (offset 0).
    prog.push(SockFilter {
        code: BPF_LD | BPF_W | BPF_ABS,
        jt: 0,
        jf: 0,
        k: 0,
    });
    let total = DENIED_SYSCALLS.len();
    for (idx, &nr) in DENIED_SYSCALLS.iter().enumerate() {
        // Jump to the trailing DENY instruction (after the ALLOW instruction).
        let skip_to_deny = (total - idx) as u8;
        prog.push(SockFilter {
            code: BPF_JMP | BPF_JEQ | BPF_K,
            jt: skip_to_deny,
            jf: 0,
            k: nr,
        });
    }
    prog.push(SockFilter {
        code: BPF_RET | BPF_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_ALLOW,
    });
    prog.push(SockFilter {
        code: BPF_RET | BPF_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_ERRNO_EACCES,
    });

    let fprog = SockFprog {
        len: prog.len() as u16,
        filter: prog.as_ptr(),
    };
    // SAFETY: fprog points to a valid BPF filter installed after NO_NEW_PRIVS.
    let rc = unsafe { libc::syscall(libc::SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0u32, &fprog) };
    if rc != 0 {
        return Err(25);
    }
    Ok(())
}

pub struct Backend {
    syms: NativeSymbols,
}

impl Backend {
    pub fn init_and_seal() -> Result<Self, u8> {
        let syms = NativeSymbols::load()?;
        apply_rlimits()?;
        // PR_SET_NO_NEW_PRIVS is mandatory before Landlock & unprivileged seccomp.
        // SAFETY: prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) has no pointer arguments.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return Err(20);
        }
        apply_landlock()?;
        apply_seccomp()?;

        // Self-verify isolation BEFORE emitting READY or accepting untrusted bytes.
        fn denied<T>(result: io::Result<T>) -> bool {
            result.is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
        }
        if !denied(File::open("/etc/hosts")) {
            return Err(10);
        }
        if !denied(File::create_new("denied")) {
            return Err(11);
        }
        if !denied(std::net::TcpListener::bind(("127.0.0.1", 0))) {
            return Err(12);
        }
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
            let count = (self.syms.poppler_get_n_pages)(doc);
            if !(1..=MAX_PAGES as c_int).contains(&count) {
                return Err(SIZE);
            }
            if number as c_int > count {
                return Err(PAGE_NUMBER);
            }
            let page = (self.syms.poppler_get_page)(doc, (number - 1) as c_int);
            if page.is_null() {
                return Err(FAILED);
            }
            let rendered = self.render_page(page, count as u32);
            (self.syms.g_object_unref)(page);
            rendered
        }
    }

    unsafe fn render_page(&self, page: *mut c_void, count: u32) -> Result<Frame, u8> {
        const CAIRO_FORMAT_ARGB32: c_int = 0;
        // SAFETY: `page` is a valid non-null PopplerPage owned by the caller.
        unsafe {
            let mut w: c_double = 0.0;
            let mut h: c_double = 0.0;
            (self.syms.poppler_page_get_size)(page, &mut w, &mut h);
            let (width, height) = scaled_dimensions(w, h).ok_or(FAILED)?;
            let stride = (width as usize).checked_mul(4).ok_or(FAILED)?;
            let len = stride.checked_mul(height as usize).ok_or(FAILED)?;
            let mut bgra = vec![255u8; len];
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
                let owned = if raw.len() <= MAX_CHUNK {
                    std::str::from_utf8(raw)
                        .ok()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.as_bytes().to_vec())
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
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
