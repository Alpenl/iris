//! Deterministic in-memory [`Host`] test harness and event constructors for
//! native (`cfg(not(target_arch = "wasm32"))`) plugin unit tests.

use crate::client::Host;
use iris_api::v2::{
    ErrorCode, Generation, HostCommand, HostEvent, Id, Role, enhance::SubtitleFormat, task::Task,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Portable in-memory [`Host`] double recording submitted tasks, blobs, and
/// closed handles for deterministic guest state-machine tests.
#[derive(Default)]
pub struct MockHost {
    pub next: u64,
    pub tasks: VecDeque<(Id, Task)>,
    pub closed: Vec<Id>,
    pub taken_blobs: Vec<Id>,
    pub blobs: BTreeMap<Id, Vec<u8>>,
    pub random_fill: u8,
    pub clock_ms: u64,
}

impl MockHost {
    pub fn with_random_fill(fill: u8) -> Self {
        Self {
            random_fill: fill,
            ..Self::default()
        }
    }

    /// Pop the next queued task, panicking with a clear message if none was submitted.
    pub fn pop(&mut self) -> (Id, Task) {
        self.tasks.pop_front().expect("expected asynchronous task")
    }

    pub fn pop_task(&mut self) -> Option<(Id, Task)> {
        self.tasks.pop_front()
    }

    pub fn insert_blob(&mut self, id: Id, bytes: impl Into<Vec<u8>>) {
        self.blobs.insert(id, bytes.into());
    }

    pub fn take_all_tasks(&mut self) -> Vec<(Id, Task)> {
        self.tasks.drain(..).collect()
    }

    /// Simulates the host detaching all Blob handles referenced by `HostCommand::blobs()`.
    pub fn detach_command_blobs(
        &mut self,
        commands: &[HostCommand],
    ) -> Result<Vec<(Id, Vec<u8>)>, ErrorCode> {
        let mut out = Vec::new();
        for cmd in commands {
            for blob_id in cmd.blobs() {
                let bytes = self.take_blob(blob_id)?;
                out.push((blob_id, bytes));
            }
        }
        Ok(out)
    }
}

impl Host for MockHost {
    fn submit(&mut self, task: &Task) -> Result<Id, ErrorCode> {
        self.next += 1;
        let id = Id(self.next);
        self.tasks.push_back((id, task.clone()));
        Ok(id)
    }

    fn blob(&mut self, bytes: &[u8]) -> Result<Id, ErrorCode> {
        self.next += 1;
        let id = Id(self.next);
        self.blobs.insert(id, bytes.to_vec());
        Ok(id)
    }

    fn take_blob(&mut self, id: Id) -> Result<Vec<u8>, ErrorCode> {
        self.taken_blobs.push(id);
        self.blobs.remove(&id).ok_or(ErrorCode::StaleHandle)
    }

    fn close(&mut self, id: Id) {
        self.closed.push(id);
        self.blobs.remove(&id);
    }

    fn random(&mut self, bytes: &mut [u8]) -> Result<(), ErrorCode> {
        bytes.fill(self.random_fill);
        Ok(())
    }

    fn clock(&mut self, _monotonic: bool) -> Result<Id, ErrorCode> {
        Ok(Id(self.clock_ms))
    }
}

/// Wrap `body` in a [`HostEvent::Window`] envelope for `window` and `generation`.
pub fn scoped_event(
    window: u64,
    generation: Generation,
    body: HostEvent<Value>,
) -> HostEvent<Value> {
    HostEvent::Window {
        window: Id(window),
        generation,
        body: Box::new(body),
    }
}

/// Construct a successful [`HostEvent::Completed`] event carrying `{"ok": ok}`.
pub fn completed_ok(operation_id: Id, ok: Value) -> HostEvent<Value> {
    HostEvent::Completed {
        operation_id,
        generation: Generation::default(),
        result: json!({ "ok": ok }),
    }
}

/// Construct a failed [`HostEvent::Completed`] event carrying `{"error": ...}`.
pub fn completed_err(operation_id: Id, code: ErrorCode, message: Option<&str>) -> HostEvent<Value> {
    HostEvent::Completed {
        operation_id,
        generation: Generation::default(),
        result: json!({
            "error": {
                "code": code as i32,
                "message": message,
            }
        }),
    }
}

/// Construct a minimal [`HostEvent::Init`] event for tests.
pub fn init_event(role: Role) -> HostEvent<Value> {
    HostEvent::Init {
        protocol: iris_api::PROTOCOL_VERSION,
        abi: iris_api::v2::ABI_VERSION,
        api_version: iris_api::PLUGIN_API_VERSION.into(),
        host_version: "0.0.43".into(),
        role,
        generation: Generation::default(),
        capabilities: BTreeSet::new(),
        snapshot: None,
    }
}

/// Construct a [`HostEvent::WorkbenchRegionRequest`] event for declarative workbench region tests.
pub fn workbench_region_request(
    region_id: impl Into<String>,
    width: f32,
    height: f32,
    generation: Generation,
    position: f64,
    duration: f64,
    paused: bool,
) -> HostEvent<Value> {
    HostEvent::WorkbenchRegionRequest {
        region_id: region_id.into(),
        width,
        height,
        generation,
        position,
        duration,
        paused,
    }
}

/// Allocates `source_text` as a readable blob on `host` and constructs a `LocalOnly`
/// [`HostEvent::SubtitleTranslateRequest`].
#[allow(clippy::too_many_arguments)]
pub fn subtitle_translate_request(
    host: &mut MockHost,
    request_id: Id,
    media: Id,
    generation: Generation,
    track_id: i64,
    source_lang: Option<String>,
    target_lang: impl Into<String>,
    format: SubtitleFormat,
    source_text: &str,
) -> HostEvent<Value> {
    let source_blob = host
        .blob(source_text.as_bytes())
        .expect("MockHost::blob is infallible");
    HostEvent::SubtitleTranslateRequest {
        request_id,
        media,
        generation,
        track_id,
        source_lang,
        target_lang: target_lang.into(),
        format,
        source_blob,
        endpoint_index: None,
    }
}

/// Allocates an opaque transfer reference `Id` on `host` WITHOUT inserting a readable blob into
/// `host.blobs`, matching the real host's `SubtitleTransferMode::HostMediated` contract (calling
/// `host.take_blob(source_blob)` fails with [`ErrorCode::StaleHandle`]).
#[allow(clippy::too_many_arguments)]
pub fn subtitle_translate_request_host_mediated(
    host: &mut MockHost,
    request_id: Id,
    media: Id,
    generation: Generation,
    track_id: i64,
    source_lang: Option<String>,
    target_lang: impl Into<String>,
    format: SubtitleFormat,
) -> HostEvent<Value> {
    host.next += 1;
    let source_blob = Id(host.next);
    HostEvent::SubtitleTranslateRequest {
        request_id,
        media,
        generation,
        track_id,
        source_lang,
        target_lang: target_lang.into(),
        format,
        source_blob,
        endpoint_index: Some(0),
    }
}

/// Allocates `response_body` as a blob on `host` and constructs a successful
/// [`HostEvent::SubtitleTransferCompleted`] event.
pub fn subtitle_transfer_completed_ok(
    host: &mut MockHost,
    request_id: Id,
    transfer_id: Id,
    status: u16,
    response_body: &[u8],
) -> HostEvent<Value> {
    let response_blob = host
        .blob(response_body)
        .expect("MockHost::blob is infallible");
    HostEvent::SubtitleTransferCompleted {
        request_id,
        transfer_id,
        status: Some(status),
        response_blob: Some(response_blob),
        error_code: None,
        error_message: None,
    }
}

/// Constructs a failed or denied [`HostEvent::SubtitleTransferCompleted`] event.
pub fn subtitle_transfer_completed_err(
    request_id: Id,
    transfer_id: Id,
    code: ErrorCode,
    message: Option<&str>,
) -> HostEvent<Value> {
    HostEvent::SubtitleTransferCompleted {
        request_id,
        transfer_id,
        status: None,
        response_blob: None,
        error_code: Some(code as i32),
        error_message: message.map(str::to_owned),
    }
}
