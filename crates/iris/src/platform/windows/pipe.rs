//! Same-user named pipes for the debug control channel and the
//! single-instance file handoff.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
#[cfg(any(debug_assertions, feature = "devtools"))]
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

// Conversion APIs allocate with LocalAlloc, not Rust's allocator.
struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: `self.0` was allocated by a Win32 `LocalAlloc`-backed security conversion API.
        unsafe {
            LocalFree(self.0);
        }
    }
}

/// The current process token's user SID in string form (`S-1-5-...`).
pub(crate) fn current_user_sid() -> io::Result<String> {
    // SAFETY: Opens the current process token into an `OwnedHandle`, allocates an aligned
    // `usize` buffer large enough for `TOKEN_USER`, and frees the `LocalAlloc` SID string via RAII.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut needed = 0;
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut info = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            info.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let user = &*info.as_ptr().cast::<TOKEN_USER>();
        let mut sid = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid) == 0 {
            return Err(io::Error::last_os_error());
        }
        let _sid_owner = LocalAllocation(sid.cast());
        let mut length = 0;
        while *sid.add(length) != 0 {
            length += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(sid, length))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

/// Creates the first and only instance of an inbound, local-only byte pipe
/// whose protected DACL grants access to the current token's user alone.
/// `name` is NUL-terminated UTF-16.
#[cfg(any(debug_assertions, feature = "devtools"))]
pub(crate) fn create_inbound(name: &[u16], in_buffer: u32) -> io::Result<File> {
    create(name, PIPE_ACCESS_INBOUND, 0, in_buffer)
}

pub(crate) fn create_duplex(name: &[u16], in_buffer: u32) -> io::Result<File> {
    create(name, PIPE_ACCESS_DUPLEX, 4096, in_buffer)
}

fn create(name: &[u16], access: u32, out_buffer: u32, in_buffer: u32) -> io::Result<File> {
    debug_assert_eq!(name.last(), Some(&0));
    let sid = current_user_sid()?;
    let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: `sddl` and `name` are NUL-terminated UTF-16 slices; `descriptor` is freed via
    // `LocalAllocation` after `CreateNamedPipeW` completes, and non-invalid `pipe` is wrapped in `File`.
    unsafe {
        let mut descriptor = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let _descriptor_owner = LocalAllocation(descriptor);
        let security = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let pipe = CreateNamedPipeW(
            name.as_ptr(),
            access | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            out_buffer,
            in_buffer,
            0,
            &security,
        );
        if pipe == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(pipe))
    }
}
