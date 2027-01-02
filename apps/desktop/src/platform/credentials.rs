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
    let Some(mut raw) = read_raw(namespace, key)? else {
        return Ok(false);
    };
    let decoded = decode_envelope(&raw);
    iris_base::text::zeroize_bytes(&mut raw);
    let (stored_credential, mut secret) = decoded?;
    iris_base::text::zeroize_bytes(&mut secret);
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
        let mut payload = encode_envelope(slot.credential, secret)?;
        let result = backend::write_raw_cancellable(&self.namespace, &key, &payload, cancel);
        iris_base::text::zeroize_bytes(&mut payload);
        result
    }

    pub(crate) fn load(&self, slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
        let key = slot_key(slot);
        let Some(mut raw) = backend::read_raw(&self.namespace, &key)? else {
            return Ok(None);
        };
        let decoded = decode_envelope(&raw);
        iris_base::text::zeroize_bytes(&mut raw);
        decoded.map(Some)
    }

    /// Compare the persisted credential revision against `slot.credential`
    /// before removing so a delayed logout or revocation cannot erase a newer
    /// login stored in the same slot.
    pub(crate) fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError> {
        let key = slot_key(slot);
        backend::remove_if_matches(&self.namespace, &key, slot.credential)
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

pub(crate) fn decode_envelope(bytes: &[u8]) -> Result<(Id, Vec<u8>), VaultError> {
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
    Ok((credential, bytes[ENVELOPE_HEADER_BYTES..].to_vec()))
}
