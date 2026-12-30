//! macOS Keychain backend using direct Security.framework and CoreFoundation FFI.
//! Never spawns the `security` CLI subprocess (no secret in argv/env).

use super::MAX_ENVELOPE_BYTES;
use iris_app::account::VaultError;
use std::{ffi::c_void, ptr, slice};

type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFStringRef = *const c_void;
type CFDataRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFMutableDictionaryRef = *mut c_void;
type CFBooleanRef = *const c_void;
type CFIndex = isize;
type OSStatus = i32;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

const ERR_SEC_SUCCESS: OSStatus = 0;
const ERR_SEC_PARAM: OSStatus = -50;
const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;
const ERR_SEC_NO_SUCH_KEYCHAIN: OSStatus = -25294;
const ERR_SEC_NOT_AVAILABLE: OSStatus = -25291;
const ERR_SEC_AUTH_FAILED: OSStatus = -25293;
const ERR_SEC_USER_CANCELED: OSStatus = -128;
const ERR_SEC_MISSING_ENTITLEMENT: OSStatus = -34018;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFAllocatorDefault: CFAllocatorRef;
    static kCFBooleanTrue: CFBooleanRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFDataGetTypeID() -> usize;
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;
    fn CFDataCreate(alloc: CFAllocatorRef, bytes: *const u8, length: CFIndex) -> CFDataRef;
    fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
    fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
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

fn cf_data(bytes: &[u8]) -> Result<CfOwned, VaultError> {
    let len = CFIndex::try_from(bytes.len()).map_err(|_| VaultError::ChangedOrUnreadable)?;
    // SAFETY: `bytes.as_ptr()` is valid for `len` bytes; CoreFoundation copies the payload.
    let ptr = unsafe { CFDataCreate(kCFAllocatorDefault, bytes.as_ptr(), len) };
    CfOwned::from_raw(ptr)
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
    unsafe {
        dict_set(&dict, kSecClass, kSecClassGenericPassword);
        dict_set(&dict, kSecAttrService, service.as_ptr());
        dict_set(&dict, kSecAttrAccount, account.as_ptr());
    }
    Ok(dict)
}

fn map_status(status: OSStatus) -> VaultError {
    match status {
        ERR_SEC_PARAM => VaultError::ChangedOrUnreadable,
        ERR_SEC_INTERACTION_NOT_ALLOWED
        | ERR_SEC_NO_SUCH_KEYCHAIN
        | ERR_SEC_NOT_AVAILABLE
        | ERR_SEC_AUTH_FAILED
        | ERR_SEC_USER_CANCELED
        | ERR_SEC_MISSING_ENTITLEMENT => VaultError::Unavailable,
        _ => VaultError::Unavailable,
    }
}

pub(super) fn write_raw(namespace: &str, key: &str, payload: &[u8]) -> Result<(), VaultError> {
    let add_dict = base_query(namespace, key, 5)?;
    let data = cf_data(payload)?;
    // SAFETY: Security framework constants are valid CFStringRefs; `data` is a valid CFDataRef.
    unsafe {
        dict_set(
            &add_dict,
            kSecAttrAccessible,
            kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        );
        dict_set(&add_dict, kSecValueData, data.as_ptr());
    }
    // SAFETY: `add_dict` is a valid CFDictionaryRef for SecItemAdd.
    let status = unsafe { SecItemAdd(add_dict.as_ptr(), ptr::null_mut()) };
    if status == ERR_SEC_SUCCESS {
        return Ok(());
    }
    if status != ERR_SEC_DUPLICATE_ITEM {
        return Err(map_status(status));
    }

    let query = base_query(namespace, key, 3)?;
    let updates = cf_dict(2)?;
    // SAFETY: Updating an existing generic password entry with new data and accessibility.
    unsafe {
        dict_set(
            &updates,
            kSecAttrAccessible,
            kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        );
        dict_set(&updates, kSecValueData, data.as_ptr());
    }
    // SAFETY: Both `query` and `updates` are valid CFDictionaryRefs.
    let update_status = unsafe { SecItemUpdate(query.as_ptr(), updates.as_ptr()) };
    if update_status == ERR_SEC_SUCCESS {
        Ok(())
    } else {
        Err(map_status(update_status))
    }
}

pub(super) fn read_raw(namespace: &str, key: &str) -> Result<Option<Vec<u8>>, VaultError> {
    let query = base_query(namespace, key, 5)?;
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
    let query = base_query(namespace, key, 3)?;
    // SAFETY: `query` is a valid CFDictionaryRef for SecItemDelete.
    let status = unsafe { SecItemDelete(query.as_ptr()) };
    match status {
        ERR_SEC_SUCCESS => Ok(true),
        ERR_SEC_ITEM_NOT_FOUND => Ok(false),
        other => Err(map_status(other)),
    }
}
