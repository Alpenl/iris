//! macOS Keychain backend using direct Security.framework and CoreFoundation FFI.
//! Never spawns the `security` CLI subprocess (no secret in argv/env).

use super::{MAX_ENVELOPE_BYTES, compare_and_delete_raw};
use iris_app::account::{Id, VaultError};
use iris_base::rt::CancelToken;
use std::{ffi::c_void, ptr, slice};

type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFStringRef = *const c_void;
type CFDataRef = *const c_void;
type CFMutableDataRef = *mut c_void;
type CFDictionaryRef = *const c_void;
type CFMutableDictionaryRef = *mut c_void;
type CFBooleanRef = *const c_void;
type CFIndex = isize;
type OSStatus = i32;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

const ERR_SEC_SUCCESS: OSStatus = 0;
const ERR_SEC_PARAM: OSStatus = -50;
const ERR_SEC_AUTH_FAILED: OSStatus = -25293;
const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFAllocatorDefault: CFAllocatorRef;
    static kCFBooleanTrue: CFBooleanRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFRelease(cf: CFTypeRef);
    fn CFGetRetainCount(cf: CFTypeRef) -> CFIndex;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFDataGetTypeID() -> usize;
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;
    fn CFDataCreateMutable(alloc: CFAllocatorRef, capacity: CFIndex) -> CFMutableDataRef;
    fn CFDataAppendBytes(the_data: CFMutableDataRef, bytes: *const u8, length: CFIndex);
    fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
    fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
    fn CFDataGetMutableBytePtr(the_data: CFMutableDataRef) -> *mut u8;
    fn CFDictionaryCreateMutable(
        allocator: CFAllocatorRef,
        capacity: CFIndex,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFMutableDictionaryRef;
    fn CFDictionarySetValue(the_dict: CFMutableDictionaryRef, key: CFTypeRef, value: CFTypeRef);
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: CFStringRef;
    static kSecClassGenericPassword: CFStringRef;
    static kSecAttrService: CFStringRef;
    static kSecAttrAccount: CFStringRef;
    static kSecAttrAccessible: CFStringRef;
    static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: CFStringRef;
    static kSecValueData: CFStringRef;
    static kSecReturnData: CFStringRef;
    static kSecMatchLimit: CFStringRef;
    static kSecMatchLimitOne: CFStringRef;
    static kSecUseAuthenticationUI: CFStringRef;
    static kSecUseAuthenticationUIFail: CFStringRef;

    fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
    fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
    fn SecItemUpdate(query: CFDictionaryRef, attributes_to_update: CFDictionaryRef) -> OSStatus;
    fn SecItemDelete(query: CFDictionaryRef) -> OSStatus;
}

struct CfOwned(CFTypeRef);

impl CfOwned {
    fn from_raw(ptr: CFTypeRef) -> Result<Self, VaultError> {
        if ptr.is_null() {
            Err(VaultError::Unavailable)
        } else {
            Ok(Self(ptr))
        }
    }

    fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for CfOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned +1 CoreFoundation object created or copied by us.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn cf_string(text: &str) -> Result<CfOwned, VaultError> {
    let len = CFIndex::try_from(text.len()).map_err(|_| VaultError::ChangedOrUnreadable)?;
    // SAFETY: `text.as_ptr()` is valid UTF-8 for `len` bytes; CoreFoundation copies the bytes.
    let ptr = unsafe {
        CFStringCreateWithBytes(
            kCFAllocatorDefault,
            text.as_ptr(),
            len,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    CfOwned::from_raw(ptr)
}

/// Owned `CFMutableDataRef` holding plaintext secret bytes for Security.framework
/// writes. Wipes its backing buffer before `CFRelease` once this wrapper holds
/// the sole remaining reference (callers drop query dictionaries before dropping
/// `CfSecretData`).
struct CfSecretData(CFMutableDataRef);

impl CfSecretData {
    fn from_bytes(bytes: &[u8]) -> Result<Self, VaultError> {
        let len = CFIndex::try_from(bytes.len()).map_err(|_| VaultError::ChangedOrUnreadable)?;
        // SAFETY: `kCFAllocatorDefault` is valid; `len` is non-negative.
        let ptr = unsafe { CFDataCreateMutable(kCFAllocatorDefault, len) };
        if ptr.is_null() {
            return Err(VaultError::Unavailable);
        }
        if len > 0 {
            // SAFETY: `ptr` is a valid mutable CFDataRef and `bytes` has `len` readable bytes.
            unsafe { CFDataAppendBytes(ptr, bytes.as_ptr(), len) };
        }
        Ok(Self(ptr))
    }

    fn as_ptr(&self) -> CFTypeRef {
        self.0.cast_const()
    }
}

impl Drop for CfSecretData {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned +1 CFMutableDataRef created by `CFDataCreateMutable`.
            // Wipe the mutable byte buffer only when we hold the sole reference.
            unsafe {
                if CFGetRetainCount(self.0.cast_const()) == 1 {
                    let len = CFDataGetLength(self.0.cast_const());
                    let ptr = CFDataGetMutableBytePtr(self.0);
                    if !ptr.is_null()
                        && let Ok(len) = usize::try_from(len)
                        && len > 0
                    {
                        iris_base::text::zeroize_bytes(slice::from_raw_parts_mut(ptr, len));
                    }
                }
                CFRelease(self.0.cast_const());
            }
        }
    }
}

fn cf_data(bytes: &[u8]) -> Result<CfSecretData, VaultError> {
    CfSecretData::from_bytes(bytes)
}

fn cf_dict(capacity: CFIndex) -> Result<CfOwned, VaultError> {
    // SAFETY: Standard CoreFoundation retained key/value callbacks for CFType dictionaries.
    let ptr = unsafe {
        CFDictionaryCreateMutable(
            kCFAllocatorDefault,
            capacity,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        )
    };
    CfOwned::from_raw(ptr.cast_const())
}

fn dict_set(dict: &CfOwned, key: CFTypeRef, value: CFTypeRef) {
    // SAFETY: `dict` is a valid CFMutableDictionaryRef; key and value are valid CFTypeRefs.
    unsafe { CFDictionarySetValue(dict.as_ptr().cast_mut(), key, value) };
}

fn base_query(namespace: &str, key: &str, capacity: CFIndex) -> Result<CfOwned, VaultError> {
    let dict = cf_dict(capacity)?;
    let service = cf_string(namespace)?;
    let account = cf_string(key)?;
    // SAFETY: Linked Security framework constants are valid CFStringRefs.
    // `kSecUseAuthenticationUIFail` prevents Keychain from presenting a blocking
    // unlock/ACL modal and forces immediate `errSecInteractionNotAllowed` ->
    // `VaultError::Unavailable` for clean `SessionOnly` degradation.
    unsafe {
        dict_set(&dict, kSecClass, kSecClassGenericPassword);
        dict_set(&dict, kSecAttrService, service.as_ptr());
        dict_set(&dict, kSecAttrAccount, account.as_ptr());
        dict_set(&dict, kSecUseAuthenticationUI, kSecUseAuthenticationUIFail);
    }
    Ok(dict)
}

fn map_status(status: OSStatus) -> VaultError {
    match status {
        ERR_SEC_PARAM => VaultError::ChangedOrUnreadable,
        ERR_SEC_INTERACTION_NOT_ALLOWED | ERR_SEC_AUTH_FAILED => VaultError::Unavailable,
        _ => VaultError::Unavailable,
    }
}

fn set_secret_fields(dict: &CfOwned, data: &CfSecretData) {
    // SAFETY: Security framework constants are valid CFStringRefs; `data` is a valid CFDataRef.
    unsafe {
        dict_set(
            dict,
            kSecAttrAccessible,
            kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        );
        dict_set(dict, kSecValueData, data.as_ptr());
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
    write_raw(namespace, key, payload)
}

pub(super) fn write_raw(namespace: &str, key: &str, payload: &[u8]) -> Result<(), VaultError> {
    // Bind `data` before any dictionaries that retain it so `add_dict` and
    // `updates` drop first, leaving retain count 1 for `CfSecretData::drop`
    // to zeroize the buffer before `CFRelease`.
    let data = cf_data(payload)?;
    let add_dict = base_query(namespace, key, 6)?;
    set_secret_fields(&add_dict, &data);
    // SAFETY: `add_dict` is a valid CFDictionaryRef for SecItemAdd.
    let status = unsafe { SecItemAdd(add_dict.as_ptr(), ptr::null_mut()) };
    drop(add_dict);
    if status == ERR_SEC_SUCCESS {
        return Ok(());
    }
    if status != ERR_SEC_DUPLICATE_ITEM {
        return Err(map_status(status));
    }
    let query = base_query(namespace, key, 4)?;
    let updates = cf_dict(2)?;
    set_secret_fields(&updates, &data);
    // SAFETY: Both `query` and `updates` are valid CFDictionaryRefs.
    let update_status = unsafe { SecItemUpdate(query.as_ptr(), updates.as_ptr()) };
    drop(updates);
    drop(query);
    match update_status {
        ERR_SEC_SUCCESS => Ok(()),
        other => Err(map_status(other)),
    }
}

pub(super) fn read_raw(namespace: &str, key: &str) -> Result<Option<Vec<u8>>, VaultError> {
    let query = base_query(namespace, key, 6)?;
    // SAFETY: Linked CoreFoundation/Security constants are valid CFTypeRefs.
    unsafe {
        dict_set(&query, kSecReturnData, kCFBooleanTrue);
        dict_set(&query, kSecMatchLimit, kSecMatchLimitOne);
    }
    let mut raw: CFTypeRef = ptr::null();
    // SAFETY: `query` is a valid CFDictionaryRef; `raw` receives a +1 CFTypeRef on success.
    let status = unsafe { SecItemCopyMatching(query.as_ptr(), &mut raw) };
    if status == ERR_SEC_ITEM_NOT_FOUND {
        return Ok(None);
    }
    if status != ERR_SEC_SUCCESS {
        return Err(map_status(status));
    }
    let owned = CfOwned::from_raw(raw).map_err(|_| VaultError::ChangedOrUnreadable)?;
    // SAFETY: `owned` is a valid non-null CFTypeRef returned by SecItemCopyMatching.
    let is_data = unsafe { CFGetTypeID(owned.as_ptr()) == CFDataGetTypeID() };
    if !is_data {
        return Err(VaultError::ChangedOrUnreadable);
    }
    // SAFETY: Type verified to be CFDataRef above.
    let len = unsafe { CFDataGetLength(owned.as_ptr()) };
    let Ok(len) = usize::try_from(len) else {
        return Err(VaultError::ChangedOrUnreadable);
    };
    if len == 0 || len > MAX_ENVELOPE_BYTES {
        return Err(VaultError::ChangedOrUnreadable);
    }
    // SAFETY: Type verified to be CFDataRef and length is strictly positive.
    let ptr = unsafe { CFDataGetBytePtr(owned.as_ptr()) };
    if ptr.is_null() {
        return Err(VaultError::ChangedOrUnreadable);
    }
    // SAFETY: `ptr` points to `len` readable bytes owned by `owned` for the duration of this copy.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) }.to_vec();
    Ok(Some(bytes))
}

pub(super) fn delete_raw(namespace: &str, key: &str) -> Result<bool, VaultError> {
    let query = base_query(namespace, key, 4)?;
    // SAFETY: `query` is a valid CFDictionaryRef for SecItemDelete.
    let status = unsafe { SecItemDelete(query.as_ptr()) };
    match status {
        ERR_SEC_SUCCESS => Ok(true),
        ERR_SEC_ITEM_NOT_FOUND => Ok(false),
        other => Err(map_status(other)),
    }
}

pub(super) fn remove_if_matches(
    namespace: &str,
    key: &str,
    expected: Id,
) -> Result<bool, VaultError> {
    compare_and_delete_raw(namespace, key, expected, read_raw, delete_raw)
}

#[cfg(test)]
mod macos_tests {
    use super::*;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    }

    #[test]
    fn macos_query_disables_blocking_auth_ui_and_maps_interaction_not_allowed() {
        let query = base_query("org.iris.next.test", "v1:test", 6).unwrap();
        let value = unsafe { CFDictionaryGetValue(query.as_ptr(), kSecUseAuthenticationUI) };
        let expected = unsafe { kSecUseAuthenticationUIFail };
        assert_eq!(value, expected);
        assert_eq!(
            map_status(ERR_SEC_INTERACTION_NOT_ALLOWED),
            VaultError::Unavailable
        );
        assert_eq!(map_status(ERR_SEC_AUTH_FAILED), VaultError::Unavailable);
        assert_eq!(map_status(ERR_SEC_PARAM), VaultError::ChangedOrUnreadable);
    }

    #[test]
    fn macos_secret_cfdata_roundtrips_and_drops_with_sole_ref_after_dict() {
        let data = cf_data(b"sensitive-keychain-bytes").unwrap();
        let dict = cf_dict(2).unwrap();
        set_secret_fields(&dict, &data);
        unsafe {
            assert_eq!(CFGetRetainCount(data.as_ptr()), 2);
            let len = CFDataGetLength(data.as_ptr()) as usize;
            let bytes = slice::from_raw_parts(CFDataGetBytePtr(data.as_ptr()), len);
            assert_eq!(bytes, b"sensitive-keychain-bytes");
        }
        drop(dict);
        unsafe {
            assert_eq!(CFGetRetainCount(data.as_ptr()), 1);
        }
        drop(data);
    }
}
