//! Cross-platform OS credential vault adapter (M4-1a).
//!
//! Stores opaque versioned secret envelopes keyed solely by `iris_app::account::Slot`.
//! Never includes emails, usernames, URLs, or secrets in target names, attributes,
//! or error values, and never falls back to plaintext files when the OS vault is
//! unavailable or locked.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(test)]
mod tests;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(target_os = "windows")]
use windows as backend;

use iris_app::account::{Authority, External, Id, Slot, VaultError};
use iris_base::rt::CancelToken;
use std::{
    collections::HashMap,
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex, OnceLock, Weak},
};

/// Heap byte buffer that wipes its contents via `iris_base::text::zeroize_bytes`
/// on drop, including on early error returns or unwind.
pub(super) struct ZeroizingBytes(Vec<u8>);

impl ZeroizingBytes {
    pub(super) fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn into_inner(mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }
}

impl Deref for ZeroizingBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for ZeroizingBytes {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        iris_base::text::zeroize_bytes(&mut self.0);
    }
}

type SlotEntries = HashMap<(String, String), Weak<Mutex<()>>>;

/// Process-wide per-`(namespace, key)` lock table serializing concurrent
/// `store`, `load`, and `remove_if_matches` operations on the same vault slot
/// so a delayed revocation cannot delete a newer credential written concurrently.
#[derive(Default)]
pub(super) struct SlotLocks {
    entries: Mutex<SlotEntries>,
}

impl SlotLocks {
    pub(super) fn with_lock<T>(&self, namespace: &str, key: &str, f: impl FnOnce() -> T) -> T {
        struct Release<'a> {
            table: &'a SlotLocks,
            key: (String, String),
            slot: Option<Arc<Mutex<()>>>,
        }

        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.slot.take();
                let mut map = self.table.entries.lock().unwrap_or_else(|e| e.into_inner());
                if map.get(&self.key).is_some_and(|w| w.strong_count() == 0) {
                    map.remove(&self.key);
                }
            }
        }

        let k = (namespace.to_owned(), key.to_owned());
        let slot = {
            let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(&k).and_then(Weak::upgrade) {
                existing
            } else {
                let fresh = Arc::new(Mutex::new(()));
                map.insert(k.clone(), Arc::downgrade(&fresh));
                fresh
            }
        };
        let release = Release {
            table: self,
            key: k,
            slot: Some(slot),
        };
        let _guard = release
            .slot
            .as_ref()
            .expect("slot owned until Release drops")
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        f()
    }
}

fn system_slot_locks() -> &'static SlotLocks {
    static LOCKS: OnceLock<SlotLocks> = OnceLock::new();
    LOCKS.get_or_init(SlotLocks::default)
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum LinuxRemovePlan<P> {
    Absent,
    Delete(Vec<P>),
    Mismatch,
}

/// Fail-closed selection for Linux Secret Service `read_raw`: require a single
/// unambiguous matching item so `read_raw` never reads an arbitrary first item
/// when duplicate `(application, slot)` items exist.
#[cfg(any(target_os = "linux", test))]
pub(super) fn select_unique_linux_item<P>(mut items: Vec<P>) -> Result<Option<P>, VaultError> {
    match items.len() {
        0 => Ok(None),
        1 => Ok(items.pop()),
        _ => Err(VaultError::ChangedOrUnreadable),
    }
}

/// Exact-handle deletion planner for Linux Secret Service `remove_if_matches`:
/// deletes ONLY verified `Item` paths whose envelope header matches `expected`,
/// leaving items with other credentials or corrupt envelopes untouched.
#[cfg(any(target_os = "linux", test))]
pub(super) fn plan_linux_remove<P>(
    items: impl IntoIterator<Item = (P, Result<Id, VaultError>)>,
    expected: Id,
) -> Result<LinuxRemovePlan<P>, VaultError> {
    let mut matching = Vec::new();
    let mut saw_other = false;
    for (path, outcome) in items {
        match outcome {
            Ok(id) if id == expected => matching.push(path),
            Ok(_) | Err(VaultError::ChangedOrUnreadable | VaultError::SecretTooLong) => {
                saw_other = true;
            }
            Err(VaultError::Unavailable) => return Err(VaultError::Unavailable),
        }
    }
    if !matching.is_empty() {
        Ok(LinuxRemovePlan::Delete(matching))
    } else if saw_other {
        Ok(LinuxRemovePlan::Mismatch)
    } else {
        Ok(LinuxRemovePlan::Absent)
    }
}

pub(crate) const DEFAULT_NAMESPACE: &str = "org.iris.next.credentials";
pub(crate) const MAX_SECRET_BYTES: usize = 4 * 1024;
const ENVELOPE_HEADER_BYTES: usize = 16;
pub(crate) const MAX_ENVELOPE_BYTES: usize = ENVELOPE_HEADER_BYTES + MAX_SECRET_BYTES;
/// Win32 `CRED_MAX_CREDENTIAL_BLOB_SIZE` (`5 * 512` bytes in `<wincred.h>`).
#[cfg(any(target_os = "windows", test))]
pub(crate) const WINDOWS_MAX_ENVELOPE_BYTES: usize = 5 * 512;
#[cfg(any(target_os = "windows", test))]
pub(crate) const WINDOWS_MAX_SECRET_BYTES: usize =
    WINDOWS_MAX_ENVELOPE_BYTES - ENVELOPE_HEADER_BYTES;
#[cfg(any(target_os = "windows", test))]
pub(crate) const WINDOWS_ERROR_INVALID_PARAMETER: u32 = 87;
const ENVELOPE_MAGIC: &[u8; 4] = b"IRV1";
const MAX_NAMESPACE_BYTES: usize = 128;

#[cfg(test)]
pub(crate) const fn platform_max_envelope_bytes() -> usize {
    #[cfg(target_os = "windows")]
    {
        WINDOWS_MAX_ENVELOPE_BYTES
    }
    #[cfg(not(target_os = "windows"))]
    {
        MAX_ENVELOPE_BYTES
    }
}

#[cfg(test)]
pub(crate) const fn platform_max_secret_bytes() -> usize {
    platform_max_envelope_bytes() - ENVELOPE_HEADER_BYTES
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn validate_windows_blob_len(blob_len: usize) -> Result<(), VaultError> {
    if blob_len == 0 {
        return Err(VaultError::ChangedOrUnreadable);
    }
    if blob_len > WINDOWS_MAX_ENVELOPE_BYTES {
        return Err(VaultError::SecretTooLong);
    }
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn map_windows_write_error(code: u32, blob_len: usize) -> VaultError {
    if code == WINDOWS_ERROR_INVALID_PARAMETER {
        if blob_len > WINDOWS_MAX_ENVELOPE_BYTES {
            VaultError::SecretTooLong
        } else {
            VaultError::ChangedOrUnreadable
        }
    } else {
        VaultError::Unavailable
    }
}

/// Drives an async vault operation on the calling thread within a single strict
/// wall-clock deadline and optional `CancelToken`. Drops the future immediately
/// on timeout or cancellation so a hung daemon can never stall shutdown.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn block_on_bounded<F: std::future::Future>(
    timeout: std::time::Duration,
    cancel: Option<&CancelToken>,
    future: F,
) -> Result<F::Output, VaultError> {
    use std::sync::{Arc, Condvar, Mutex};
    use std::task::{Context, Poll, Wake, Waker};
    use std::time::Instant;

    struct Signal {
        notified: Mutex<bool>,
        cv: Condvar,
    }

    impl Wake for Signal {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            *self.notified.lock().unwrap_or_else(|e| e.into_inner()) = true;
            self.cv.notify_one();
        }
    }

    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(VaultError::Unavailable);
    }
    let deadline = Instant::now() + timeout;
    let signal = Arc::new(Signal {
        notified: Mutex::new(false),
        cv: Condvar::new(),
    });
    let _cancel_reg = if let Some(token) = cancel {
        let wake_signal = Arc::clone(&signal);
        match token.register_callback(Arc::new(move || wake_signal.wake_by_ref())) {
            Ok(reg) => Some(reg),
            Err(_) => return Err(VaultError::Unavailable),
        }
    } else {
        None
    };

    let waker = Waker::from(Arc::clone(&signal));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);

    loop {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(VaultError::Unavailable);
        }
        *signal.notified.lock().unwrap_or_else(|e| e.into_inner()) = false;
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(output) => return Ok(output),
            Poll::Pending => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(VaultError::Unavailable);
                }
                let guard = signal.notified.lock().unwrap_or_else(|e| e.into_inner());
                if !*guard && !cancel.is_some_and(CancelToken::is_cancelled) {
                    let (guard, _) = signal
                        .cv
                        .wait_timeout(guard, remaining)
                        .unwrap_or_else(|e| e.into_inner());
                    if !*guard && Instant::now() >= deadline {
                        return Err(VaultError::Unavailable);
                    }
                }
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) type ReadRawFn = fn(&str, &str) -> Result<Option<Vec<u8>>, VaultError>;
#[cfg(not(target_os = "linux"))]
pub(super) type DeleteRawFn = fn(&str, &str) -> Result<bool, VaultError>;

#[cfg(not(target_os = "linux"))]
pub(super) fn compare_and_delete_raw(
    namespace: &str,
    key: &str,
    expected: Id,
    read_raw: ReadRawFn,
    delete_raw: DeleteRawFn,
) -> Result<bool, VaultError> {
    let Some(raw) = read_raw(namespace, key)? else {
        return Ok(false);
    };
    let raw = ZeroizingBytes::new(raw);
    let stored_credential = decode_envelope_credential(&raw)?;
    drop(raw);
    if stored_credential != expected {
        return Err(VaultError::ChangedOrUnreadable);
    }
    delete_raw(namespace, key)
}

/// Abstraction boundary between the account adapter and the OS credential vault
/// so deterministic tests can substitute an in-memory or unavailable vault
/// without probing the host keychain or mutating process environment variables.
pub(crate) trait CredentialVault {
    fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError>;
    fn store_cancellable(
        &self,
        slot: Slot,
        secret: &[u8],
        cancel: &CancelToken,
    ) -> Result<(), VaultError> {
        if cancel.is_cancelled() {
            return Err(VaultError::Unavailable);
        }
        self.store(slot, secret)
    }
    fn load(&self, slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError>;
    fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError>;
}

/// Real OS credential vault scoped to an explicit ASCII service namespace.
/// Constructing a `SystemVault` performs zero OS calls and zero probing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SystemVault {
    namespace: String,
}

impl Default for SystemVault {
    fn default() -> Self {
        Self {
            namespace: DEFAULT_NAMESPACE.to_owned(),
        }
    }
}

impl SystemVault {
    pub(crate) fn with_namespace(namespace: impl Into<String>) -> Result<Self, VaultError> {
        let namespace = namespace.into();
        if !valid_namespace(&namespace) {
            return Err(VaultError::ChangedOrUnreadable);
        }
        Ok(Self { namespace })
    }

    pub(crate) fn namespace(&self) -> &str {
        &self.namespace
    }

    pub(crate) fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError> {
        self.store_with_cancel(slot, secret, None)
    }

    fn store_with_cancel(
        &self,
        slot: Slot,
        secret: &[u8],
        cancel: Option<&CancelToken>,
    ) -> Result<(), VaultError> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(VaultError::Unavailable);
        }
        let key = slot_key(slot);
        let payload = ZeroizingBytes::new(encode_envelope(slot.credential, secret)?);
        system_slot_locks().with_lock(&self.namespace, &key, || {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(VaultError::Unavailable);
            }
            backend::write_raw_cancellable(&self.namespace, &key, &payload, cancel)
        })
    }

    pub(crate) fn load(&self, slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
        let key = slot_key(slot);
        system_slot_locks().with_lock(&self.namespace, &key, || {
            let Some(raw) = backend::read_raw(&self.namespace, &key)? else {
                return Ok(None);
            };
            let raw = ZeroizingBytes::new(raw);
            decode_envelope(&raw).map(Some)
        })
    }

    /// Compare the persisted credential revision against `slot.credential`
    /// before removing so a delayed logout or revocation cannot erase a newer
    /// login stored in the same slot.
    pub(crate) fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError> {
        let key = slot_key(slot);
        system_slot_locks().with_lock(&self.namespace, &key, || {
            backend::remove_if_matches(&self.namespace, &key, slot.credential)
        })
    }
}

impl CredentialVault for SystemVault {
    fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError> {
        Self::store(self, slot, secret)
    }

    fn store_cancellable(
        &self,
        slot: Slot,
        secret: &[u8],
        cancel: &CancelToken,
    ) -> Result<(), VaultError> {
        Self::store_with_cancel(self, slot, secret, Some(cancel))
    }

    fn load(&self, slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
        Self::load(self, slot)
    }

    fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError> {
        Self::remove_if_matches(self, slot)
    }
}

pub(crate) fn valid_namespace(namespace: &str) -> bool {
    !namespace.is_empty()
        && namespace.len() <= MAX_NAMESPACE_BYTES
        && namespace
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Deterministic, opaque ASCII key derived strictly from `iris_app::account::Slot`.
/// Intentionally excludes `slot.credential` so successive logins overwrite the
/// same slot while `remove_if_matches` guards against stale deletion.
pub(crate) fn slot_key(slot: Slot) -> String {
    let p = format!(
        "v1:c{}:p{}:d{}",
        slot.local.channel, slot.local.profile, slot.local.device
    );
    match slot.authority {
        Authority::Iris(s) => format!("{p}:iris:{}:{}:{}", s.service, s.account, s.space),
        Authority::External(External::PrivateRepository {
            installation,
            account,
            repository,
        }) => {
            format!("{p}:repo:{installation}:{account}:{repository}")
        }
        Authority::External(External::Source {
            installation,
            service,
            account,
            endpoint,
        }) => {
            format!("{p}:src:{installation}:{service}:{account}:{endpoint}")
        }
    }
}

pub(crate) fn encode_envelope(credential: Id, secret: &[u8]) -> Result<Vec<u8>, VaultError> {
    if secret.is_empty() {
        return Err(VaultError::ChangedOrUnreadable);
    }
    if secret.len() > MAX_SECRET_BYTES {
        return Err(VaultError::SecretTooLong);
    }
    let mut out = Vec::with_capacity(ENVELOPE_HEADER_BYTES + secret.len());
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.extend_from_slice(&credential.get().to_be_bytes());
    out.extend_from_slice(&(secret.len() as u32).to_be_bytes());
    out.extend_from_slice(secret);
    Ok(out)
}

/// Validates the full envelope header and payload length without allocating or
/// copying plaintext secret bytes (used by `remove_if_matches`).
pub(crate) fn decode_envelope_credential(bytes: &[u8]) -> Result<Id, VaultError> {
    if !(ENVELOPE_HEADER_BYTES + 1..=MAX_ENVELOPE_BYTES).contains(&bytes.len())
        || &bytes[..4] != ENVELOPE_MAGIC
    {
        return Err(VaultError::ChangedOrUnreadable);
    }
    let credential = Id::new(u64::from_be_bytes(bytes[4..12].try_into().unwrap()))
        .ok_or(VaultError::ChangedOrUnreadable)?;
    let declared_len = u32::from_be_bytes(bytes[12..16].try_into().unwrap()) as usize;
    if !(1..=MAX_SECRET_BYTES).contains(&declared_len)
        || bytes.len() != ENVELOPE_HEADER_BYTES + declared_len
    {
        return Err(VaultError::ChangedOrUnreadable);
    }
    Ok(credential)
}

pub(crate) fn decode_envelope(bytes: &[u8]) -> Result<(Id, Vec<u8>), VaultError> {
    let credential = decode_envelope_credential(bytes)?;
    Ok((credential, bytes[ENVELOPE_HEADER_BYTES..].to_vec()))
}
