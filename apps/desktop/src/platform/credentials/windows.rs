//! Windows Credential Manager backend via explicit System32 `advapi32.dll`
//! loading (`LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)`).
//! Uses `CRED_TYPE_GENERIC` + `CRED_PERSIST_LOCAL_MACHINE` (per-user DPAPI, non-roaming).

use super::{
    WINDOWS_ERROR_INVALID_PARAMETER, WINDOWS_MAX_ENVELOPE_BYTES, ZeroizingBytes,
    compare_and_delete_raw, map_windows_write_error, validate_windows_blob_len,
};
use iris_app::account::{Id, VaultError};
use iris_base::rt::CancelToken;
use std::{ffi::c_void, ptr, slice};

const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
const CRED_TYPE_GENERIC: u32 = 1;
const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;

const ERROR_NOT_FOUND: u32 = 1168;

#[repr(C)]
struct FileTime {
    low_date_time: u32,
    high_date_time: u32,
}

#[repr(C)]
struct CredentialW {
    flags: u32,
    type_: u32,
    target_name: *mut u16,
    comment: *mut u16,
    last_written: FileTime,
    credential_blob_size: u32,
    credential_blob: *mut u8,
    persist: u32,
    attribute_count: u32,
    attributes: *mut c_void,
    target_alias: *mut u16,
    user_name: *mut u16,
}

type CredWriteWFn = unsafe extern "system" fn(*const CredentialW, u32) -> i32;
type CredReadWFn = unsafe extern "system" fn(*const u16, u32, u32, *mut *mut CredentialW) -> i32;
type CredDeleteWFn = unsafe extern "system" fn(*const u16, u32, u32) -> i32;
type CredFreeFn = unsafe extern "system" fn(*const c_void);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *const c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
    fn GetLastError() -> u32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn target_name(namespace: &str, key: &str) -> Vec<u16> {
    wide(&format!("{namespace}:{key}"))
}

struct Advapi {
    module: *mut c_void,
    cred_write: CredWriteWFn,
    cred_read: CredReadWFn,
    cred_delete: CredDeleteWFn,
    cred_free: CredFreeFn,
}

impl Advapi {
    fn load() -> Result<Self, VaultError> {
        let dll = wide("advapi32.dll");
        // SAFETY: LOAD_LIBRARY_SEARCH_SYSTEM32 restricts loading strictly to System32.
        let module =
            unsafe { LoadLibraryExW(dll.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return Err(VaultError::Unavailable);
        }
        let lookup = |symbol: &std::ffi::CStr| -> Result<*const c_void, VaultError> {
            // SAFETY: `module` is a live HMODULE and `symbol` is a NUL-terminated ASCII name.
            let proc = unsafe { GetProcAddress(module, symbol.as_ptr().cast()) };
            if proc.is_null() {
                Err(VaultError::Unavailable)
            } else {
                Ok(proc)
            }
        };
        let resolved = (|| {
            let w = lookup(c"CredWriteW")?;
            let r = lookup(c"CredReadW")?;
            let d = lookup(c"CredDeleteW")?;
            let f = lookup(c"CredFree")?;
            // SAFETY: Symbol names match the documented Win32 `wincred.h` ABIs.
            unsafe {
                Ok(Self {
                    module,
                    cred_write: std::mem::transmute::<*const c_void, CredWriteWFn>(w),
                    cred_read: std::mem::transmute::<*const c_void, CredReadWFn>(r),
                    cred_delete: std::mem::transmute::<*const c_void, CredDeleteWFn>(d),
                    cred_free: std::mem::transmute::<*const c_void, CredFreeFn>(f),
                })
            }
        })();
        if resolved.is_err() {
            // SAFETY: `module` was loaded above and not wrapped in `Advapi`.
            unsafe {
                FreeLibrary(module);
            }
        }
        resolved
    }
}

impl Drop for Advapi {
    fn drop(&mut self) {
        if !self.module.is_null() {
            // SAFETY: `self.module` was returned by `LoadLibraryExW` in `Advapi::load`.
            unsafe {
                FreeLibrary(self.module);
            }
        }
    }
}

struct CredGuard<'a> {
    api: &'a Advapi,
    ptr: *mut CredentialW,
}

impl Drop for CredGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was allocated by `CredReadW` and belongs solely
            // to this guard until `CredFree`. Wipe the plaintext blob in place
            // before releasing the Win32 allocation.
            unsafe {
                let cred = &*self.ptr;
                let len = cred.credential_blob_size as usize;
                if !cred.credential_blob.is_null() && len > 0 {
                    iris_base::text::zeroize_bytes(slice::from_raw_parts_mut(
                        cred.credential_blob,
                        len,
                    ));
                }
                (self.api.cred_free)(self.ptr.cast());
            }
        }
    }
}

fn map_error(code: u32) -> VaultError {
    if code == WINDOWS_ERROR_INVALID_PARAMETER {
        VaultError::ChangedOrUnreadable
    } else {
        VaultError::Unavailable
    }
}

pub(super) fn write_raw_cancellable(
    namespace: &str,
    key: &str,
    payload: &[u8],
    cancel: Option<&CancelToken>,
) -> Result<(), VaultError> {
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(VaultError::Unavailable);
    }
    validate_windows_blob_len(payload.len())?;
    let api = Advapi::load()?;
    let mut target = target_name(namespace, key);
    let mut blob = ZeroizingBytes::new(payload.to_vec());
    let blob_len = blob.len();
    let blob_size = u32::try_from(blob_len).map_err(|_| VaultError::SecretTooLong)?;
    // SAFETY: `CredentialW` is a plain `#[repr(C)]` FFI struct; unused pointer/integer fields zero.
    let mut cred: CredentialW = unsafe { std::mem::zeroed() };
    cred.type_ = CRED_TYPE_GENERIC;
    cred.target_name = target.as_mut_ptr();
    cred.credential_blob_size = blob_size;
    cred.credential_blob = blob.as_mut_ptr();
    cred.persist = CRED_PERSIST_LOCAL_MACHINE;
    // SAFETY: `cred` and its pointed-to buffers stay alive for the duration of `CredWriteW`.
    let ok = unsafe { (api.cred_write)(&raw const cred, 0) };
    let code = if ok != 0 {
        0
    } else {
        // SAFETY: `GetLastError` reads the calling thread's last Win32 error code.
        unsafe { GetLastError() }
    };
    drop(blob);
    if ok != 0 {
        Ok(())
    } else {
        Err(map_windows_write_error(code, blob_len))
    }
}

#[cfg(test)]
pub(super) fn write_raw(namespace: &str, key: &str, payload: &[u8]) -> Result<(), VaultError> {
    write_raw_cancellable(namespace, key, payload, None)
}

pub(super) fn read_raw(namespace: &str, key: &str) -> Result<Option<Vec<u8>>, VaultError> {
    let api = Advapi::load()?;
    let target = target_name(namespace, key);
    let mut cred_ptr: *mut CredentialW = ptr::null_mut();
    // SAFETY: `target` is NUL-terminated UTF-16; `cred_ptr` receives an allocated `CREDENTIALW`.
    let ok = unsafe { (api.cred_read)(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
    if ok == 0 {
        // SAFETY: `GetLastError` reads the calling thread's last Win32 error code.
        let code = unsafe { GetLastError() };
        return if code == ERROR_NOT_FOUND {
            Ok(None)
        } else {
            Err(map_error(code))
        };
    }
    let guard = CredGuard {
        api: &api,
        ptr: cred_ptr,
    };
    if guard.ptr.is_null() {
        return Err(VaultError::ChangedOrUnreadable);
    }
    // SAFETY: `guard.ptr` is non-null and owned until `guard` drops.
    let cred = unsafe { &*guard.ptr };
    let len = cred.credential_blob_size as usize;
    if len == 0 || len > WINDOWS_MAX_ENVELOPE_BYTES || cred.credential_blob.is_null() {
        return Err(VaultError::ChangedOrUnreadable);
    }
    // SAFETY: `credential_blob` is non-null and valid for `len` bytes until `CredFree`.
    let bytes = unsafe { slice::from_raw_parts(cred.credential_blob, len) }.to_vec();
    Ok(Some(bytes))
}

pub(super) fn delete_raw(namespace: &str, key: &str) -> Result<bool, VaultError> {
    let api = Advapi::load()?;
    let target = target_name(namespace, key);
    // SAFETY: `target` is NUL-terminated UTF-16 for `CredDeleteW`.
    let ok = unsafe { (api.cred_delete)(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
    if ok != 0 {
        return Ok(true);
    }
    // SAFETY: `GetLastError` reads the calling thread's last Win32 error code.
    let code = unsafe { GetLastError() };
    if code == ERROR_NOT_FOUND {
        Ok(false)
    } else {
        Err(map_error(code))
    }
}

pub(super) fn remove_if_matches(
    namespace: &str,
    key: &str,
    expected: Id,
) -> Result<bool, VaultError> {
    compare_and_delete_raw(namespace, key, expected, read_raw, delete_raw)
}
