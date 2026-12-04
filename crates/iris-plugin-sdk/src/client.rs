//! Portable host adapter for deterministic guest state-machine tests. The Wasm
//! adapter imports only Iris capabilities; it has no filesystem or socket API.
use iris_api::v2::{ErrorCode, Id, crypto::CryptoSpec, task::Task};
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
    use super::Host;
    use crate::testing::MockHost;
    use iris_api::v2::{ErrorCode, Id, task::Task};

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
