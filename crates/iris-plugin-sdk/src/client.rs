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
