//! Portable host adapter for deterministic guest state-machine tests. The Wasm
//! adapter imports only Iris capabilities; it has no filesystem or socket API.
use iris_api::v2::{Capability, ErrorCode, HostEvent, Id, crypto::CryptoSpec, task::Task};
use std::collections::BTreeSet;

/// Parsed host initialization metadata from [`HostEvent::Init`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Init {
    pub protocol: u32,
    pub abi: u32,
    pub api_version: String,
    pub host_version: String,
    pub capabilities: BTreeSet<Capability>,
}

impl Init {
    /// Extracts host metadata when `event` is [`HostEvent::Init`].
    pub fn from_event<T>(event: &HostEvent<T>) -> Option<Self> {
        match event {
            HostEvent::Init {
                protocol,
                abi,
                api_version,
                host_version,
                capabilities,
                ..
            } => Some(Self {
                protocol: *protocol,
                abi: *abi,
                api_version: api_version.clone(),
                host_version: host_version.clone(),
                capabilities: capabilities.clone(),
            }),
            _ => None,
        }
    }

    /// Negotiate an optional operation declared by its first API and permission.
    /// This never requests additional grants. Use the base path if unavailable.
    pub fn supports(&self, since: &str, capability: Capability) -> bool {
        self.protocol == iris_api::PROTOCOL_VERSION
            && self.abi == iris_api::v2::ABI_VERSION
            && iris_api::check_api_compatibility(Some(since), &self.api_version).is_compatible()
            && self.has_capability(capability)
    }

    /// Returns `true` if the host granted `capability` during `Init`.
    pub fn has_capability(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
}

/// Convenience wrappers over [`Host::crypto`] (host-executed, bounded, zero guest crypto bloat).
pub mod crypto {
    use super::Host;
    use iris_api::v2::{
        ErrorCode,
        crypto::{Cipher, CryptoSpec, Hash},
    };

    pub fn hash(host: &mut impl Host, algorithm: Hash, input: &[u8]) -> Result<Vec<u8>, ErrorCode> {
        let out_cap = match algorithm {
            Hash::Md5 => 16,
            Hash::Sha1 => 20,
            Hash::Sha256 | Hash::Blake3 => 32,
        };
        host.crypto(&CryptoSpec::Hash { algorithm }, input, out_cap)
    }

    pub fn sha256(host: &mut impl Host, input: &[u8]) -> Result<Vec<u8>, ErrorCode> {
        hash(host, Hash::Sha256, input)
    }

    pub fn hmac_sha256(
        host: &mut impl Host,
        key: &[u8],
        input: &[u8],
    ) -> Result<Vec<u8>, ErrorCode> {
        let key_id = host.blob(key)?;
        let res = host.crypto(&CryptoSpec::HmacSha256 { key: key_id }, input, 32);
        host.close(key_id);
        res
    }

    pub fn aes_gcm_encrypt(
        host: &mut impl Host,
        key: &[u8],
        nonce: &[u8],
        aad: Option<&[u8]>,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, ErrorCode> {
        let out_cap = plaintext
            .len()
            .checked_add(16)
            .ok_or(ErrorCode::QuotaExceeded)?;
        run_aead(host, true, key, nonce, aad, plaintext, out_cap)
    }

    pub fn aes_gcm_decrypt(
        host: &mut impl Host,
        key: &[u8],
        nonce: &[u8],
        aad: Option<&[u8]>,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, ErrorCode> {
        run_aead(host, false, key, nonce, aad, ciphertext, ciphertext.len())
    }

    fn run_aead(
        host: &mut impl Host,
        encrypt: bool,
        key: &[u8],
        nonce: &[u8],
        aad: Option<&[u8]>,
        input: &[u8],
        out_cap: usize,
    ) -> Result<Vec<u8>, ErrorCode> {
        let key_id = host.blob(key)?;
        let nonce_id = match host.blob(nonce) {
            Ok(id) => id,
            Err(err) => {
                host.close(key_id);
                return Err(err);
            }
        };
        let aad_id = match aad {
            Some(bytes) => match host.blob(bytes) {
                Ok(id) => Some(id),
                Err(err) => {
                    host.close(nonce_id);
                    host.close(key_id);
                    return Err(err);
                }
            },
            None => None,
        };
        let spec = if encrypt {
            CryptoSpec::Encrypt {
                algorithm: Cipher::Aes256Gcm,
                key: key_id,
                nonce: nonce_id,
                aad: aad_id,
            }
        } else {
            CryptoSpec::Decrypt {
                algorithm: Cipher::Aes256Gcm,
                key: key_id,
                nonce: nonce_id,
                aad: aad_id,
            }
        };
        let res = host.crypto(&spec, input, out_cap);
        if let Some(id) = aad_id {
            host.close(id);
        }
        host.close(nonce_id);
        host.close(key_id);
        res
    }
}
pub trait Host {
    fn submit(&mut self, task: &Task) -> Result<Id, ErrorCode>;
    fn blob(&mut self, bytes: &[u8]) -> Result<Id, ErrorCode>;
    /// Consume an owned completion blob, copying its bytes and closing it.
    fn take_blob(&mut self, id: Id) -> Result<Vec<u8>, ErrorCode>;
    fn close(&mut self, id: Id);
    fn random(&mut self, _bytes: &mut [u8]) -> Result<(), ErrorCode> {
        Err(ErrorCode::Unsupported)
    }
    fn clock(&mut self, _monotonic: bool) -> Result<Id, ErrorCode> {
        Err(ErrorCode::Unsupported)
    }
    fn reply_stream(
        &mut self,
        _request: Id,
        _bytes: &[u8],
        _eof: bool,
    ) -> Result<usize, ErrorCode> {
        Err(ErrorCode::Unsupported)
    }
    fn fail_stream(&mut self, _request: Id, _error: ErrorCode) -> Result<(), ErrorCode> {
        Err(ErrorCode::Unsupported)
    }
    fn crypto(
        &mut self,
        _spec: &CryptoSpec,
        _input: &[u8],
        _out_cap: usize,
    ) -> Result<Vec<u8>, ErrorCode> {
        Err(ErrorCode::Unsupported)
    }
    /// Allocate a host blob wrapped in an RAII [`ScopedBlob`] guard that closes
    /// the handle on drop unless transferred into a returned `HostCommand`.
    fn scoped_blob(&mut self, bytes: &[u8]) -> Result<ScopedBlob<'_, Self>, ErrorCode> {
        ScopedBlob::new(self, bytes)
    }
}

/// Portable RAII blob guard that closes its handle on drop unless transferred.
/// Works identically on `wasm32` (`WasmHost`) and native test hosts (`MockHost`).
pub struct ScopedBlob<'a, H: Host + ?Sized> {
    host: &'a mut H,
    id: Option<Id>,
}

impl<'a, H: Host + ?Sized> ScopedBlob<'a, H> {
    pub fn new(host: &'a mut H, bytes: &[u8]) -> Result<Self, ErrorCode> {
        let id = host.blob(bytes)?;
        Ok(Self { host, id: Some(id) })
    }

    pub fn id(&self) -> Id {
        self.id.unwrap_or(Id(0))
    }

    pub fn host(&mut self) -> &mut H {
        self.host
    }

    /// Disarm RAII close and transfer ownership into a returned `HostCommand`.
    pub fn transfer(mut self) -> Id {
        self.id.take().unwrap_or(Id(0))
    }
}

impl<H: Host + ?Sized> Drop for ScopedBlob<'_, H> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.host.close(id);
        }
    }
}
#[cfg(target_arch = "wasm32")]
pub struct WasmHost;
#[cfg(target_arch = "wasm32")]
impl Host for WasmHost {
    fn submit(&mut self, task: &Task) -> Result<Id, ErrorCode> {
        crate::guest::submit(task)
    }
    fn blob(&mut self, bytes: &[u8]) -> Result<Id, ErrorCode> {
        Ok(crate::guest::Blob::new(bytes)?.transfer())
    }
    fn take_blob(&mut self, id: Id) -> Result<Vec<u8>, ErrorCode> {
        crate::guest::Blob::from_completion(id)?.read()
    }
    fn close(&mut self, id: Id) {
        let _ = crate::guest::close(id);
    }
    fn random(&mut self, bytes: &mut [u8]) -> Result<(), ErrorCode> {
        crate::guest::random(bytes)
    }
    fn clock(&mut self, monotonic: bool) -> Result<Id, ErrorCode> {
        crate::guest::clock(monotonic)
    }
    fn reply_stream(&mut self, request: Id, bytes: &[u8], eof: bool) -> Result<usize, ErrorCode> {
        crate::guest::Blob::new(bytes)?.reply(request, eof)
    }
    fn fail_stream(&mut self, request: Id, error: ErrorCode) -> Result<(), ErrorCode> {
        crate::guest::fail_stream(request, error)
    }
    fn crypto(
        &mut self,
        spec: &CryptoSpec,
        input: &[u8],
        out_cap: usize,
    ) -> Result<Vec<u8>, ErrorCode> {
        crate::guest::crypto(spec, input, out_cap)
    }
}
/// Decode only the expected task result shape. A malformed completion cannot be
/// reinterpreted as a different successful operation.
pub fn completed<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> Result<T, ErrorCode> {
    if value.as_object().is_none_or(|v| v.len() != 1) {
        return Err(ErrorCode::InvalidArgument);
    }
    if let Some(error) = value.get("error") {
        let error: iris_api::v2::task_result::TaskError =
            serde_json::from_value(error.clone()).map_err(|_| ErrorCode::InvalidArgument)?;
        return Err(ErrorCode::from_i32(error.code).unwrap_or(ErrorCode::Internal));
    }
    let value = value.get("ok").ok_or(ErrorCode::InvalidArgument)?;
    serde_json::from_value(value.clone()).map_err(|_| ErrorCode::InvalidArgument)
}

#[cfg(test)]
mod tests {
    use super::{Host, Init, crypto};
    use crate::testing::{MockHost, init_event};
    use iris_api::v2::{
        Capability, ErrorCode, HostEvent, Id, Role, crypto::CryptoSpec, task::Task,
    };

    struct CryptoMockHost {
        inner: MockHost,
        seen: Vec<String>,
    }

    impl CryptoMockHost {
        fn new() -> Self {
            Self {
                inner: MockHost::default(),
                seen: Vec::new(),
            }
        }
    }

    impl Host for CryptoMockHost {
        fn submit(&mut self, task: &Task) -> Result<Id, ErrorCode> {
            self.inner.submit(task)
        }
        fn blob(&mut self, bytes: &[u8]) -> Result<Id, ErrorCode> {
            self.inner.blob(bytes)
        }
        fn take_blob(&mut self, id: Id) -> Result<Vec<u8>, ErrorCode> {
            self.inner.take_blob(id)
        }
        fn close(&mut self, id: Id) {
            self.inner.close(id)
        }
        fn crypto(
            &mut self,
            spec: &CryptoSpec,
            input: &[u8],
            out_cap: usize,
        ) -> Result<Vec<u8>, ErrorCode> {
            self.seen.push(format!("{spec:?}"));
            Ok(input.iter().copied().take(out_cap).collect())
        }
    }

    #[test]
    fn init_parses_capabilities_and_api_version() {
        let mut ev = init_event(Role::Control);
        if let HostEvent::Init { capabilities, .. } = &mut ev {
            capabilities.insert(Capability::ControlPlayback);
        }
        let init = Init::from_event(&ev).expect("Init event");
        assert_eq!(init.api_version, iris_api::PLUGIN_API_VERSION);
        assert!(init.has_capability(Capability::ControlPlayback));
        assert!(init.supports("0.1.0", Capability::ControlPlayback));
        assert!(!init.supports("0.1.0", Capability::NetHttp));
        assert!(!init.supports("0.2.0", Capability::ControlPlayback));
        assert!(!init.supports("invalid", Capability::ControlPlayback));
        assert!(!init.has_capability(Capability::NetHttp));
        assert!(Init::from_event(&HostEvent::<serde_json::Value>::Shutdown).is_none());
    }

    #[test]
    fn crypto_helpers_clean_up_temporary_blobs() {
        let mut host = CryptoMockHost::new();
        assert_eq!(crypto::sha256(&mut host, b"abc").unwrap(), b"abc");
        assert_eq!(
            crypto::hmac_sha256(&mut host, b"secret", b"msg").unwrap(),
            b"msg"
        );
        assert_eq!(
            crypto::aes_gcm_encrypt(&mut host, &[1u8; 32], &[2u8; 12], Some(b"aad"), b"hi")
                .unwrap(),
            b"hi"
        );
        assert_eq!(
            crypto::aes_gcm_decrypt(&mut host, &[1u8; 32], &[2u8; 12], None, b"ct").unwrap(),
            b"ct"
        );
        assert!(
            host.inner.blobs.is_empty(),
            "all temporary crypto blobs must be closed"
        );
        assert_eq!(host.seen.len(), 4);
    }

    #[test]
    fn scoped_blob_closes_on_drop_and_early_error_but_not_after_transfer() {
        let mut host = MockHost::default();
        let auto_closed = {
            let mut blob = host.scoped_blob(b"propfind").unwrap();
            let id = blob.id();
            blob.host()
                .submit(&Task::StateRead { key: "k".into() })
                .unwrap();
            id
        };
        assert_eq!(host.closed, vec![auto_closed]);
        assert!(!host.blobs.contains_key(&auto_closed));

        let err_closed = (|| -> Result<Id, ErrorCode> {
            let blob = host.scoped_blob(b"temp")?;
            let _id = blob.id();
            Err(ErrorCode::Backpressure)
        })();
        assert_eq!(err_closed, Err(ErrorCode::Backpressure));
        assert_eq!(host.closed.len(), 2);

        let transferred = {
            let blob = host.scoped_blob(b"ctx").unwrap();
            blob.transfer()
        };
        assert!(!host.closed.contains(&transferred));
        assert_eq!(
            host.blobs.get(&transferred).map(Vec::as_slice),
            Some(&b"ctx"[..])
        );
    }
}
