//! Credentials are supplied by the local kernel, never by the request.
use std::{
    ffi::c_void,
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt, net::UnixStream},
    },
    path::Path,
};

unsafe extern "C" {
    fn geteuid() -> u32;
    fn getsockopt(fd: i32, level: i32, option: i32, value: *mut c_void, len: *mut u32) -> i32;
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    fn connect(fd: i32, address: *const c_void, len: u32) -> i32;
    #[cfg(target_os = "macos")]
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
}

pub(super) fn user() -> u32 {
    // SAFETY: geteuid takes no arguments and returns uid_t on both targets.
    unsafe { geteuid() }
}

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

#[cfg(target_os = "macos")]
fn image(stream: &UnixStream) -> io::Result<std::fs::Metadata> {
    unsafe extern "C" {
        fn getpeereid(fd: i32, uid: *mut u32, gid: *mut u32) -> i32;
        fn proc_pidpath_audittoken(token: *mut [u32; 8], buf: *mut c_void, len: u32) -> i32;
    }
    let fd = stream.as_raw_fd();
    let (mut uid, mut gid) = (u32::MAX, u32::MAX);
    // SAFETY: the connected descriptor is borrowed for this call. Both
    // outputs have the Darwin uid_t and gid_t representation.
    if unsafe { getpeereid(fd, &mut uid, &mut gid) } != 0 || uid != user() {
        return Err(denied());
    }
    // LOCAL_PEERTOKEN includes the process generation. Do not retry a
    // failed lookup using only a PID, which might already have been reused.
    let mut token = [0u32; 8];
    let mut len = size_of_val(&token) as u32;
    // SAFETY: SOL_LOCAL / LOCAL_PEERTOKEN writes one audit_token_t into
    // the aligned buffer, bounded by the supplied socklen_t.
    if unsafe { getsockopt(fd, 0, 6, (&raw mut token).cast(), &mut len) } != 0
        || len as usize != size_of_val(&token)
    {
        return Err(denied());
    }
    let mut path = [0u8; 4096];
    // SAFETY: the opaque token came from this peer and the writable byte
    // buffer is PROC_PIDPATHINFO_MAXSIZE bytes long.
    let count =
        unsafe { proc_pidpath_audittoken(&mut token, path.as_mut_ptr().cast(), path.len() as u32) };
    if count <= 0 || count as usize >= path.len() {
        return Err(denied());
    }
    let name = std::ffi::CStr::from_bytes_until_nul(&path).map_err(|_| denied())?;
    std::fs::metadata(std::ffi::OsStr::from_bytes(name.to_bytes()))
}

#[cfg(target_os = "linux")]
fn image(stream: &UnixStream) -> io::Result<std::fs::Metadata> {
    // Only the currently supported desktop ABIs use these socket constants.
    if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        return Err(denied());
    }
    #[repr(C)]
    #[derive(Default)]
    struct Credentials {
        pid: i32,
        uid: u32,
        gid: u32,
    }
    let mut peer = Credentials::default();
    let mut len = size_of::<Credentials>() as u32;
    // SAFETY: SOL_SOCKET / SO_PEERCRED fills one Linux struct ucred. The
    // descriptor and correctly sized buffer remain live for the entire call.
    if unsafe { getsockopt(stream.as_raw_fd(), 1, 17, (&raw mut peer).cast(), &mut len) } != 0
        || len as usize != size_of::<Credentials>()
        || peer.pid <= 0
        || peer.uid != user()
    {
        return Err(denied());
    }
    std::fs::metadata(format!("/proc/{}/exe", peer.pid))
}

pub(super) fn verify(stream: &UnixStream) -> io::Result<()> {
    let peer = image(stream)?;
    #[cfg(target_os = "linux")]
    let own = std::fs::metadata("/proc/self/exe")?;
    #[cfg(target_os = "macos")]
    let own = std::fs::metadata(std::env::current_exe()?)?;
    if !peer.is_file() || (peer.dev(), peer.ino()) != (own.dev(), own.ino()) {
        return Err(denied());
    }
    Ok(())
}

/// A full accept queue must not trap the second process in a blocking
/// connect. Refuse an incomplete connection before sending any paths.
pub(super) fn dial(path: &Path) -> io::Result<UnixStream> {
    let name = path.as_os_str().as_bytes();
    #[cfg(target_os = "macos")]
    let mut address = [0u8; 106];
    #[cfg(target_os = "linux")]
    let mut address = [0u8; 110];
    if name.contains(&0) || name.len() + 3 > address.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let len = name.len() + 3;
    // sockaddr_un starts with sun_len, sun_family on Darwin and sa_family_t
    // on Linux. AF_UNIX is 1 on both systems. Include the trailing NUL.
    #[cfg(target_os = "macos")]
    address[..2].copy_from_slice(&[len as u8, 1]);
    #[cfg(target_os = "linux")]
    address[..2].copy_from_slice(&1u16.to_ne_bytes());
    address[2..2 + name.len()].copy_from_slice(name);
    // SAFETY: AF_UNIX, SOCK_STREAM and default protocol. This function
    // takes exclusive ownership only after checking socket's return value.
    #[cfg(target_os = "macos")]
    let fd = unsafe { socket(1, 1, 0) };
    #[cfg(target_os = "linux")]
    let fd = unsafe { socket(1, 1 | 0o2000000, 0) }; // SOCK_CLOEXEC
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a fresh, uniquely owned local stream socket.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    #[cfg(target_os = "macos")]
    // SAFETY: F_SETFD takes a single int containing the FD_CLOEXEC bit.
    if unsafe { fcntl(fd, 2, 1i32) } != 0 {
        return Err(io::Error::last_os_error());
    }
    stream.set_nonblocking(true)?;
    // SAFETY: len includes only the initialized prefix of the native
    // sockaddr_un buffer. The descriptor remains owned by stream.
    if unsafe { connect(fd, address.as_ptr().cast(), len as u32) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stream)
}
