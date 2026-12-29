//! Kernel pipe endpoint IDs, process handles and token information. No
//! identity, path or permission is accepted from a message.
use super::{disk, require};
use std::{
    ffi::OsString,
    fs::File,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, WAIT_TIMEOUT},
    Security::{
        ACL_REVISION, AddAccessAllowedAce, CopySid, GetTokenInformation, InitializeAcl,
        InitializeSecurityDescriptor, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
        SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, SetSecurityDescriptorDacl,
        TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_STATISTICS, TokenIntegrityLevel,
        TokenSessionId, TokenStatistics, TokenUser,
    },
    Storage::FileSystem::{
        FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, SYNCHRONIZE,
    },
    System::{
        Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
        SystemServices::SECURITY_DESCRIPTOR_REVISION,
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
        },
    },
};

// GENERIC_WRITE includes FILE_CREATE_PIPE_INSTANCE. A client needs only
// byte transfer and the ability to put its own handle in nonblocking mode.
pub(super) const ACCESS: u32 =
    FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE;

#[derive(PartialEq, Eq)]
struct Sid([u32; SECURITY_MAX_SID_SIZE as usize / 4]);

impl Sid {
    fn read(token: &OwnedHandle, kind: TOKEN_INFORMATION_CLASS) -> io::Result<Self> {
        require(kind == TokenUser || kind == TokenIntegrityLevel)?;
        // TOKEN_USER and TOKEN_MANDATORY_LABEL both begin with
        // SID_AND_ATTRIBUTES followed by the SID in the query buffer.
        let mut buffer = [0u64; 16];
        let mut len = 0;
        // SAFETY: the DWORD-aligned storage also meets pointer alignment.
        // The kernel writes at most the exact capacity provided here.
        let ok = unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                kind,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                &mut len,
            )
        };
        require(ok != 0 && len as usize >= size_of::<SID_AND_ATTRIBUTES>())?;
        let mut sid = Self([0; SECURITY_MAX_SID_SIZE as usize / 4]);
        // SAFETY: on success the SID points into the still-live buffer.
        // Copy the validated bytes so no token pointers escape the call.
        let ok = unsafe {
            let source = (*buffer.as_ptr().cast::<SID_AND_ATTRIBUTES>()).Sid;
            CopySid(SECURITY_MAX_SID_SIZE, sid.0.as_mut_ptr().cast(), source)
        };
        require(ok != 0)?;
        Ok(sid)
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Identity {
    user: Sid,
    integrity: Sid,
    pub(super) session: u32,
    pub(super) logon: u64,
    executable: (u64, u128),
}

impl Identity {
    pub(super) fn current() -> io::Result<Self> {
        // SAFETY: this pseudo-handle is borrowed, never closed or inherited.
        Self::read(unsafe { GetCurrentProcess() })
    }

    fn read(process: HANDLE) -> io::Result<Self> {
        let mut raw = null_mut();
        // SAFETY: process belongs to the caller for this whole operation.
        // A successful query creates a fresh, non-inheritable token handle.
        require(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) } != 0)?;
        // SAFETY: ownership of the successful OpenProcessToken result.
        let token = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut stats = TOKEN_STATISTICS::default();
        let mut session = 0u32;
        let mut len = 0;
        // SAFETY: the two token classes use exactly the indicated native
        // structures. Both output buffers remain live and exclusively held.
        let ok = unsafe {
            GetTokenInformation(
                raw,
                TokenStatistics,
                (&raw mut stats).cast(),
                size_of_val(&stats) as u32,
                &mut len,
            ) != 0
                && GetTokenInformation(
                    raw,
                    TokenSessionId,
                    (&raw mut session).cast(),
                    size_of_val(&session) as u32,
                    &mut len,
                ) != 0
        };
        require(ok)?;
        let login = stats.AuthenticationId;
        let mut path = vec![0u16; 32_768];
        let mut count = path.len() as u32;
        // SAFETY: count is the number of writable UTF-16 code units.
        let ok = unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut count) };
        require(ok != 0 && count > 0 && (count as usize) < path.len())?;
        let path = OsString::from_wide(&path[..count as usize]);
        Ok(Self {
            user: Sid::read(&token, TokenUser)?,
            integrity: Sid::read(&token, TokenIntegrityLevel)?,
            session,
            logon: (u64::from(login.HighPart as u32) << 32) | u64::from(login.LowPart),
            executable: disk::object(Path::new(&path), false)?,
        })
    }

    pub(super) fn peer(&self, pipe: &File, server: bool) -> io::Result<OwnedHandle> {
        let mut pid = 0;
        // SAFETY: a live connected pipe and a process ID output. The
        // direction follows which side of the pipe this process opened.
        let ok = unsafe {
            if server {
                GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid)
            } else {
                GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid)
            }
        };
        require(ok != 0 && pid != 0 && pid != std::process::id())?;
        // SAFETY: request query and liveness rights only; do not inherit.
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        require(!raw.is_null())?;
        // SAFETY: OpenProcess returned a fresh handle exclusively to us.
        let peer = unsafe { OwnedHandle::from_raw_handle(raw) };
        require(Self::read(raw)? == *self && alive(&peer))?;
        Ok(peer)
    }

    pub(super) fn with_acl<T>(
        &self,
        create: impl FnOnce(&SECURITY_ATTRIBUTES) -> io::Result<T>,
    ) -> io::Result<T> {
        // One user ACE including the longest possible SID fits in 128 bytes.
        let mut bytes = [0u32; 32];
        let acl = bytes.as_mut_ptr().cast();
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        let security = (&raw mut descriptor).cast();
        // SAFETY: the ACL and descriptor are aligned, initialized by the
        // native functions and retained until creation has returned. The
        // source SID is read only. No null/default DACL is ever accepted.
        let ok = unsafe {
            InitializeAcl(acl, size_of_val(&bytes) as u32, ACL_REVISION) != 0
                && AddAccessAllowedAce(
                    acl,
                    ACL_REVISION,
                    ACCESS,
                    self.user.0.as_ptr().cast_mut().cast(),
                ) != 0
                && InitializeSecurityDescriptor(security, SECURITY_DESCRIPTOR_REVISION) != 0
                && SetSecurityDescriptorDacl(security, 1, acl, 0) != 0
        };
        require(ok)?;
        create(&SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security,
            bInheritHandle: 0,
        })
    }
}

pub(super) fn alive(process: &OwnedHandle) -> bool {
    // SAFETY: the process handle remains open, zero is a nonblocking test.
    unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT }
}
