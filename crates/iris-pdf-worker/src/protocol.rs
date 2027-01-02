//! Private, one-page wire protocol shared with `apps/desktop/src/platform/pdf/record.rs`.
//! Fixed little-endian 32-bit framing with bounded block transfers and EOF checks.
pub const MAX_INPUT_BYTES: u64 = 64 << 20;
pub const MAX_CHUNK: usize = 1 << 20;
pub const MAX_PAGES: u32 = 10_000;
pub const MAX_EDGE: u32 = 2048;
pub const READY: [u8; 8] = *b"IRISPDF1";
pub const FAILED: u8 = 1;
pub const PASSWORD: u8 = 3;
pub const PAGE_NUMBER: u8 = 4;
pub const SIZE: u8 = 5;

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub const SANDBOX_OPEN_ALLOWED: u8 = 10;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub const SANDBOX_CREATE_ALLOWED: u8 = 11;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub const SANDBOX_NET_ALLOWED: u8 = 12;
#[cfg(any(target_os = "linux", test))]
pub const SANDBOX_IO_URING_ALLOWED: u8 = 13;
#[cfg(any(target_os = "linux", test))]
pub const SANDBOX_NO_NEW_PRIVS: u8 = 20;
#[cfg(any(target_os = "linux", test))]
pub const SANDBOX_RLIMIT_SET: u8 = 21;
#[cfg(any(target_os = "linux", test))]
pub const SANDBOX_LANDLOCK_UNAVAILABLE: u8 = 22;
#[cfg(any(target_os = "linux", test))]
pub const SANDBOX_LANDLOCK_RULESET: u8 = 23;
#[cfg(any(target_os = "linux", test))]
pub const SANDBOX_LANDLOCK_RESTRICT: u8 = 24;
#[cfg(any(target_os = "linux", test))]
pub const SANDBOX_SECCOMP_FAILED: u8 = 25;
#[cfg(any(target_os = "linux", test))]
pub const SANDBOX_RLIMIT_GET: u8 = 30;
#[cfg(any(target_os = "linux", test))]
pub const BACKEND_UNAVAILABLE: u8 = 40;

pub struct Frame {
    pub count: u32,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub text: Vec<u8>,
}

pub fn encode<const N: usize>(values: [u32; N]) -> [[u8; 4]; N] {
    values.map(u32::to_le_bytes)
}

pub fn decode<const N: usize>(words: [[u8; 4]; N]) -> [u32; N] {
    words.map(u32::from_le_bytes)
}

pub fn scaled_dimensions(w: f64, h: f64) -> Option<(u32, u32)> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 || w > 1e7 || h > 1e7 {
        return None;
    }
    let longest = w.max(h);
    let edge = |v: f64| (v / longest * f64::from(MAX_EDGE)).round().max(1.0) as u32;
    let (width, height) = (edge(w), edge(h));
    ((1..=MAX_EDGE).contains(&width) && (1..=MAX_EDGE).contains(&height)).then_some((width, height))
}

pub fn check_page_bounds(count: i64, number: u32) -> Result<u32, u8> {
    if !(1..=i64::from(MAX_PAGES)).contains(&count) {
        return Err(SIZE);
    }
    if i64::from(number) > count {
        return Err(PAGE_NUMBER);
    }
    Ok(count as u32)
}

pub fn bgra_stride_and_len(width: u32, height: u32) -> Result<(usize, usize), u8> {
    let stride = (width as usize).checked_mul(4).ok_or(FAILED)?;
    let len = stride.checked_mul(height as usize).ok_or(FAILED)?;
    Ok((stride, len))
}

/// Self-verifies filesystem, network, and (on Linux) async I/O (`io_uring`)
/// isolation BEFORE emitting READY or reading untrusted bytes.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn verify_sandbox_denials() -> Result<(), u8> {
    use std::{fs::File, io, net::TcpListener};
    fn denied<T>(r: io::Result<T>) -> bool {
        r.is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
    }
    if !denied(File::open("/etc/hosts")) {
        return Err(SANDBOX_OPEN_ALLOWED);
    }
    if !denied(File::create_new("denied")) {
        return Err(SANDBOX_CREATE_ALLOWED);
    }
    if !denied(TcpListener::bind(("127.0.0.1", 0))) {
        return Err(SANDBOX_NET_ALLOWED);
    }
    #[cfg(target_os = "linux")]
    verify_linux_io_uring_denied()?;
    Ok(())
}

/// Validates the result of a live `io_uring_setup` self-probe: seccomp MUST
/// intercept before syscall dispatch and return `-EACCES` (`PermissionDenied`).
/// Succeeding (fd >= 0) or returning `ENOSYS`/`EINVAL` fails closed.
#[cfg(any(target_os = "linux", test))]
pub fn check_io_uring_denied(
    raw_ret: isize,
    err_kind: Option<std::io::ErrorKind>,
) -> Result<(), u8> {
    if raw_ret < 0 && err_kind == Some(std::io::ErrorKind::PermissionDenied) {
        Ok(())
    } else {
        Err(SANDBOX_IO_URING_ALLOWED)
    }
}

#[cfg(target_os = "linux")]
fn verify_linux_io_uring_denied() -> Result<(), u8> {
    // SYS_io_uring_setup is 425 on both x86_64 and aarch64 Linux.
    const SYS_IO_URING_SETUP: u16 = 425;
    const _: () = assert!(SYS_IO_URING_SETUP as libc::c_long == libc::SYS_io_uring_setup);
    // 120-byte 4-byte-aligned zeroed buffer matching `struct io_uring_params`.
    let mut params = [0u32; 30];
    // SAFETY: valid zeroed `io_uring_params` buffer; seccomp intercepts before dispatch.
    let ret = unsafe {
        libc::syscall(
            libc::c_long::from(SYS_IO_URING_SETUP),
            1u32,
            params.as_mut_ptr(),
        )
    };
    if ret >= 0 {
        // SAFETY: close leaked descriptor immediately on unexpected allow.
        unsafe { libc::close(ret as libc::c_int) };
        return Err(SANDBOX_IO_URING_ALLOWED);
    }
    check_io_uring_denied(ret as isize, Some(std::io::Error::last_os_error().kind()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    #[test]
    fn exit_codes_are_distinct_and_disjoint_from_document_errors() {
        let codes = [
            0u8,
            FAILED,
            PASSWORD,
            PAGE_NUMBER,
            SIZE,
            7, // unexpected CLI arguments in main.rs
            SANDBOX_OPEN_ALLOWED,
            SANDBOX_CREATE_ALLOWED,
            SANDBOX_NET_ALLOWED,
            SANDBOX_IO_URING_ALLOWED,
            SANDBOX_NO_NEW_PRIVS,
            SANDBOX_RLIMIT_SET,
            SANDBOX_LANDLOCK_UNAVAILABLE,
            SANDBOX_LANDLOCK_RULESET,
            SANDBOX_LANDLOCK_RESTRICT,
            SANDBOX_SECCOMP_FAILED,
            SANDBOX_RLIMIT_GET,
            BACKEND_UNAVAILABLE,
        ];
        for (i, &a) in codes.iter().enumerate() {
            for &b in &codes[i + 1..] {
                assert_ne!(a, b, "duplicate worker exit code {a}");
            }
        }
    }

    #[test]
    fn io_uring_probe_requires_permission_denied_and_rejects_allow_or_enosys() {
        assert_eq!(
            check_io_uring_denied(-1, Some(ErrorKind::PermissionDenied)),
            Ok(())
        );
        // Counterexamples: created fd, ENOSYS (Unsupported), EINVAL (InvalidInput), or missing errno.
        assert_eq!(
            check_io_uring_denied(3, None),
            Err(SANDBOX_IO_URING_ALLOWED)
        );
        assert_eq!(
            check_io_uring_denied(0, None),
            Err(SANDBOX_IO_URING_ALLOWED)
        );
        assert_eq!(
            check_io_uring_denied(-1, Some(ErrorKind::Unsupported)),
            Err(SANDBOX_IO_URING_ALLOWED)
        );
        assert_eq!(
            check_io_uring_denied(-1, Some(ErrorKind::InvalidInput)),
            Err(SANDBOX_IO_URING_ALLOWED)
        );
        assert_eq!(
            check_io_uring_denied(-1, None),
            Err(SANDBOX_IO_URING_ALLOWED)
        );
    }
}
