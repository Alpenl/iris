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

pub(crate) const DEFAULT_NAMESPACE: &str = "org.iris.next.credentials";
pub(crate) const MAX_SECRET_BYTES: usize = 4 * 1024;
const ENVELOPE_HEADER_BYTES: usize = 16;
pub(crate) const MAX_ENVELOPE_BYTES: usize = ENVELOPE_HEADER_BYTES + MAX_SECRET_BYTES;
const ENVELOPE_MAGIC: &[u8; 4] = b"IRV1";
const MAX_NAMESPACE_BYTES: usize = 128;

/// Abstraction boundary between the account adapter and the OS credential vault
/// so deterministic tests can substitute an in-memory or unavailable vault
/// without probing the host keychain or mutating process environment variables.
pub(crate) trait CredentialVault {
    fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError>;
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
        let key = slot_key(slot);
        let payload = encode_envelope(slot.credential, secret)?;
        backend::write_raw(&self.namespace, &key, &payload)
    }

    pub(crate) fn load(&self, slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
        let key = slot_key(slot);
        let Some(raw) = backend::read_raw(&self.namespace, &key)? else {
            return Ok(None);
        };
        decode_envelope(&raw).map(Some)
    }

    /// Compare the persisted credential revision against `slot.credential`
    /// before removing so a delayed logout or revocation cannot erase a newer
    /// login stored in the same slot.
    pub(crate) fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError> {
        let key = slot_key(slot);
        let Some(raw) = backend::read_raw(&self.namespace, &key)? else {
            return Ok(false);
        };
        let (stored_credential, _) = decode_envelope(&raw)?;
        if stored_credential != slot.credential {
            return Err(VaultError::ChangedOrUnreadable);
        }
        backend::delete_raw(&self.namespace, &key)
    }
}

impl CredentialVault for SystemVault {
    fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError> {
        Self::store(self, slot, secret)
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
    let l = slot.local;
    match slot.authority {
        Authority::Iris(space) => format!(
            "v1:c{}:p{}:d{}:iris:{}:{}:{}",
            l.channel, l.profile, l.device, space.service, space.account, space.space
        ),
        Authority::External(External::PrivateRepository {
            installation,
            account,
            repository,
        }) => format!(
            "v1:c{}:p{}:d{}:repo:{}:{}:{}",
            l.channel, l.profile, l.device, installation, account, repository
        ),
        Authority::External(External::Source {
            installation,
            service,
            account,
            endpoint,
        }) => format!(
            "v1:c{}:p{}:d{}:src:{}:{}:{}:{}",
            l.channel, l.profile, l.device, installation, service, account, endpoint
        ),
    }
}

pub(crate) fn encode_envelope(credential: Id, secret: &[u8]) -> Result<Vec<u8>, VaultError> {
    if secret.is_empty() || secret.len() > MAX_SECRET_BYTES {
        return Err(VaultError::ChangedOrUnreadable);
    }
    let mut out = Vec::with_capacity(ENVELOPE_HEADER_BYTES + secret.len());
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.extend_from_slice(&credential.get().to_be_bytes());
    out.extend_from_slice(&(secret.len() as u32).to_be_bytes());
    out.extend_from_slice(secret);
    Ok(out)
}

pub(crate) fn decode_envelope(bytes: &[u8]) -> Result<(Id, Vec<u8>), VaultError> {
    if bytes.len() <= ENVELOPE_HEADER_BYTES || bytes.len() > MAX_ENVELOPE_BYTES {
        return Err(VaultError::ChangedOrUnreadable);
    }
    if &bytes[..4] != ENVELOPE_MAGIC {
        return Err(VaultError::ChangedOrUnreadable);
    }
    let cred_raw = u64::from_be_bytes(
        bytes[4..12]
            .try_into()
            .map_err(|_| VaultError::ChangedOrUnreadable)?,
    );
    let credential = Id::new(cred_raw).ok_or(VaultError::ChangedOrUnreadable)?;
    let declared_len = u32::from_be_bytes(
        bytes[12..16]
            .try_into()
            .map_err(|_| VaultError::ChangedOrUnreadable)?,
    ) as usize;
    if declared_len == 0
        || declared_len > MAX_SECRET_BYTES
        || bytes.len() != ENVELOPE_HEADER_BYTES + declared_len
    {
        return Err(VaultError::ChangedOrUnreadable);
    }
    Ok((credential, bytes[ENVELOPE_HEADER_BYTES..].to_vec()))
}
