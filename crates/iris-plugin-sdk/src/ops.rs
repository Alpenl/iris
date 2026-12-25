//! Typed asynchronous task submission, O(log N) completion routing, and
//! scope-safe cancellation helpers for ABI v2 guests.

use crate::client::Host;
use iris_api::v2::{
    CHUNK_LIMIT, ErrorCode, Id, WireU64,
    task::{ArtifactFormat, CredentialBucket, FileHash, Task},
    task_result::TaskError,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::BTreeMap;

/// Default maximum in-flight operations tracked per table (matches host
/// per-plugin `Resource::Task` quota of 32).
pub const MAX_PENDING_OPS: usize = 32;

/// Bounded operation-ID -> tag routing table with explicit revocation vs.
/// active cancellation semantics.
pub struct PendingOps<T> {
    ops: BTreeMap<Id, T>,
    limit: usize,
}

impl<T> Default for PendingOps<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> PendingOps<T> {
    pub fn new() -> Self {
        Self::with_limit(MAX_PENDING_OPS)
    }

    pub fn with_limit(limit: usize) -> Self {
        Self {
            ops: BTreeMap::new(),
            limit: limit.clamp(1, MAX_PENDING_OPS),
        }
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn contains(&self, id: Id) -> bool {
        self.ops.contains_key(&id)
    }

    pub fn get(&self, id: Id) -> Option<&T> {
        self.ops.get(&id)
    }

    pub fn get_mut(&mut self, id: Id) -> Option<&mut T> {
        self.ops.get_mut(&id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (Id, &T)> {
        self.ops.iter().map(|(&id, tag)| (id, tag))
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.ops.values()
    }

    /// Submit `task` to the host and register `tag` under the returned operation [`Id`].
    pub fn submit(&mut self, host: &mut impl Host, task: &Task, tag: T) -> Result<Id, ErrorCode> {
        if self.ops.len() >= self.limit {
            return Err(ErrorCode::Backpressure);
        }
        let id = host.submit(task)?;
        self.ops.insert(id, tag);
        Ok(id)
    }

    /// Track an operation ID already submitted to `host` (e.g. via [`crate::client::ScopedBlob`]).
    pub fn track(&mut self, id: Id, tag: T) -> Result<(), ErrorCode> {
        if self.ops.len() >= self.limit && !self.ops.contains_key(&id) {
            return Err(ErrorCode::Backpressure);
        }
        self.ops.insert(id, tag);
        Ok(())
    }

    /// Remove and return the tag for a completed `operation_id`.
    pub fn take(&mut self, operation_id: Id) -> Option<T> {
        self.ops.remove(&operation_id)
    }

    /// Cancel a live in-flight operation and call `host.close(operation_id)`.
    pub fn cancel(&mut self, host: &mut impl Host, operation_id: Id) -> Option<T> {
        let tag = self.ops.remove(&operation_id)?;
        host.close(operation_id);
        Some(tag)
    }

    /// Cancel every in-flight operation matching `pred`, closing each handle on `host`.
    pub fn cancel_where(
        &mut self,
        host: &mut impl Host,
        mut pred: impl FnMut(&T) -> bool,
    ) -> Vec<T> {
        let matching: Vec<Id> = self
            .ops
            .iter()
            .filter_map(|(&id, tag)| pred(tag).then_some(id))
            .collect();
        let mut removed = Vec::with_capacity(matching.len());
        for id in matching {
            if let Some(tag) = self.ops.remove(&id) {
                host.close(id);
                removed.push(tag);
            }
        }
        removed
    }

    /// Cancel and close every live operation tracked in this table.
    pub fn cancel_all(&mut self, host: &mut impl Host) -> Vec<T> {
        let ops = std::mem::take(&mut self.ops);
        let mut removed = Vec::with_capacity(ops.len());
        for (id, tag) in ops {
            host.close(id);
            removed.push(tag);
        }
        removed
    }

    /// Clear all entries WITHOUT calling `host.close`.
    ///
    /// Use this ONLY when the host has already revoked the previous scope (for `Role::Control`,
    /// when `generation.context` advances; media/seek-only advances preserve Control-plane HTTP,
    /// storage, and auth tasks/handles). Calling `host.close` on handles from a revoked scope
    /// is invalid under ABI v2.
    pub fn clear_revoked(&mut self) -> Vec<T> {
        std::mem::take(&mut self.ops).into_values().collect()
    }
}

pub fn state_read(host: &mut impl Host, key: impl Into<String>) -> Result<Id, ErrorCode> {
    host.submit(&Task::StateRead { key: key.into() })
}

pub fn state_write(
    host: &mut impl Host,
    key: impl Into<String>,
    value: Option<String>,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::StateWrite {
        key: key.into(),
        value,
    })
}

pub fn state_list(host: &mut impl Host, prefix: Option<String>) -> Result<Id, ErrorCode> {
    host.submit(&Task::StateList { prefix })
}

pub fn secret_read(
    host: &mut impl Host,
    bucket: CredentialBucket,
    key: impl Into<String>,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::SecretRead {
        bucket,
        key: key.into(),
    })
}

pub fn secret_write(
    host: &mut impl Host,
    bucket: CredentialBucket,
    key: impl Into<String>,
    value: Option<String>,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::SecretWrite {
        bucket,
        key: key.into(),
        value,
    })
}

pub fn origin_lookup(host: &mut impl Host, origin: impl Into<String>) -> Result<Id, ErrorCode> {
    host.submit(&Task::OriginLookup {
        origin: origin.into(),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn http_start(
    host: &mut impl Host,
    method: impl Into<String>,
    url: impl Into<String>,
    headers: Vec<(String, String)>,
    body_handle: Option<Id>,
    stream_body: bool,
    follow_redirects: bool,
    timeout_ms: Option<u32>,
    origin_grant: Option<Id>,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::HttpStart {
        method: method.into(),
        url: url.into(),
        headers,
        body_handle,
        stream_body,
        follow_redirects,
        timeout_ms,
        origin_grant,
    })
}

pub fn http_get(
    host: &mut impl Host,
    url: impl Into<String>,
    headers: Vec<(String, String)>,
    origin_grant: Option<Id>,
) -> Result<Id, ErrorCode> {
    http_start(
        host,
        "GET",
        url,
        headers,
        None,
        false,
        true,
        None,
        origin_grant,
    )
}

pub fn http_post_json<T: Serialize>(
    host: &mut impl Host,
    url: impl Into<String>,
    mut headers: Vec<(String, String)>,
    body: &T,
    origin_grant: Option<Id>,
) -> Result<Id, ErrorCode> {
    let encoded = crate::json::encode(body, CHUNK_LIMIT)?;
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        headers.push(("Content-Type".into(), "application/json".into()));
    }
    let mut scoped = host.scoped_blob(&encoded)?;
    let blob_id = scoped.id();
    http_start(
        scoped.host(),
        "POST",
        url,
        headers,
        Some(blob_id),
        false,
        true,
        None,
        origin_grant,
    )
}

pub fn http_read(host: &mut impl Host, handle: Id, len: u32) -> Result<Id, ErrorCode> {
    host.submit(&Task::HttpRead { handle, len })
}

pub fn http_write(
    host: &mut impl Host,
    handle: Id,
    blob: Id,
    finish: bool,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::HttpWrite {
        handle,
        blob,
        finish,
    })
}

pub fn http_write_selection(
    host: &mut impl Host,
    handle: Id,
    selection: Id,
    invocation_id: Id,
    finish: bool,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::HttpWriteSelection {
        handle,
        selection,
        invocation_id,
        finish,
    })
}

pub fn ws_connect(
    host: &mut impl Host,
    url: impl Into<String>,
    headers: Vec<(String, String)>,
    origin_grant: Option<Id>,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::WsConnect {
        url: url.into(),
        headers,
        origin_grant,
    })
}

pub fn ws_read(host: &mut impl Host, handle: Id) -> Result<Id, ErrorCode> {
    host.submit(&Task::WsRead { handle })
}

pub fn ws_write(host: &mut impl Host, handle: Id, blob: Id, text: bool) -> Result<Id, ErrorCode> {
    host.submit(&Task::WsWrite { handle, blob, text })
}

pub fn tcp_connect(
    host: &mut impl Host,
    host_name: impl Into<String>,
    port: u16,
    tls: bool,
    origin_grant: Option<Id>,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::TcpConnect {
        host: host_name.into(),
        port,
        tls,
        origin_grant,
    })
}

pub fn tcp_read(host: &mut impl Host, handle: Id, len: u32) -> Result<Id, ErrorCode> {
    host.submit(&Task::TcpRead { handle, len })
}

pub fn tcp_write(host: &mut impl Host, handle: Id, blob: Id) -> Result<Id, ErrorCode> {
    host.submit(&Task::TcpWrite { handle, blob })
}

pub fn auth_begin(
    host: &mut impl Host,
    callback_path: impl Into<String>,
    issuer: Option<String>,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::BeginAuth {
        callback_path: callback_path.into(),
        issuer,
    })
}

pub fn auth_open(
    host: &mut impl Host,
    transaction: Id,
    url: impl Into<String>,
    origin_grant: Option<Id>,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::OpenAuth {
        transaction,
        url: url.into(),
        origin_grant,
    })
}

pub fn artifact_begin(host: &mut impl Host, format: ArtifactFormat) -> Result<Id, ErrorCode> {
    host.submit(&Task::ArtifactBegin { format })
}

pub fn artifact_write(
    host: &mut impl Host,
    handle: Id,
    blob: Id,
    finish: bool,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::ArtifactWrite {
        handle,
        blob,
        finish,
    })
}

pub fn artifact_read(
    host: &mut impl Host,
    handle: Id,
    offset: u64,
    len: u32,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::ArtifactRead {
        handle,
        offset: WireU64(offset),
        len,
    })
}

pub fn hash_current_media(
    host: &mut impl Host,
    media: Id,
    algorithm: FileHash,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::HashCurrentMedia { media, algorithm })
}

/// Reads up to [`iris_api::v2::task::MEDIA_AUDIO_MAX_MS`] of the current local file as
/// 16 kHz mono s16le PCM. Completes with [`iris_api::v2::task_result::ReadResult`].
pub fn read_media_audio(
    host: &mut impl Host,
    media: Id,
    track: i64,
    start_ms: u64,
    duration_ms: u32,
) -> Result<Id, ErrorCode> {
    host.submit(&Task::ReadMediaAudio {
        media,
        track,
        start_ms: WireU64(start_ms),
        duration_ms,
    })
}

/// Reads one file listed in the manifest's `local_files`, for example another tool's
/// sign-in. Completes with [`iris_api::v2::task_result::ReadResult`].
pub fn read_local_file(host: &mut impl Host, path: impl Into<String>) -> Result<Id, ErrorCode> {
    host.submit(&Task::ReadLocalFile { path: path.into() })
}

/// Like [`crate::client::completed`], but preserves any host-supplied diagnostic
/// message from [`TaskError`].
pub fn completed_with_message<T: DeserializeOwned>(
    value: Value,
) -> Result<T, (ErrorCode, Option<String>)> {
    if value.as_object().is_none_or(|v| v.len() != 1) {
        return Err((ErrorCode::InvalidArgument, None));
    }
    if let Some(error) = value.get("error") {
        let error: TaskError = serde_json::from_value(error.clone())
            .map_err(|_| (ErrorCode::InvalidArgument, None))?;
        let code = ErrorCode::from_i32(error.code).unwrap_or(ErrorCode::Internal);
        return Err((code, error.message));
    }
    let ok = value.get("ok").ok_or((ErrorCode::InvalidArgument, None))?;
    serde_json::from_value(ok.clone()).map_err(|_| (ErrorCode::InvalidArgument, None))
}

#[cfg(test)]
mod tests {
    use super::{
        PendingOps, completed_with_message, origin_lookup, secret_read, state_read, state_write,
    };
    use crate::testing::MockHost;
    use iris_api::v2::{ErrorCode, Id, task::CredentialBucket, task_result::StoreRead};
    use serde_json::json;

    #[test]
    fn pending_ops_submits_cancels_and_clears_revoked_without_closing() {
        let mut host = MockHost::default();
        let mut ops: PendingOps<&'static str> = PendingOps::with_limit(2);

        let a = ops
            .submit(
                &mut host,
                &iris_api::v2::task::Task::StateRead { key: "a".into() },
                "first",
            )
            .unwrap();
        let b = ops
            .submit(
                &mut host,
                &iris_api::v2::task::Task::StateRead { key: "b".into() },
                "second",
            )
            .unwrap();
        assert_eq!(
            ops.submit(
                &mut host,
                &iris_api::v2::task::Task::StateRead { key: "c".into() },
                "overflow",
            ),
            Err(ErrorCode::Backpressure)
        );
        assert_eq!(ops.cancel(&mut host, a), Some("first"));
        assert_eq!(host.closed, vec![a]);

        let revoked = ops.clear_revoked();
        assert_eq!(revoked, vec!["second"]);
        assert_eq!(host.closed, vec![a], "clear_revoked must not call close");
        assert!(ops.is_empty());
        assert_eq!(ops.take(b), None);
    }

    #[test]
    fn typed_task_helpers_and_completed_with_message_work() {
        let mut host = MockHost::default();
        let _ = state_read(&mut host, "k").unwrap();
        let _ = state_write(&mut host, "k", Some("v".into())).unwrap();
        let _ = super::state_list(&mut host, Some("pref.".into())).unwrap();
        let _ = secret_read(&mut host, CredentialBucket::Plugin, "s").unwrap();
        let _ = origin_lookup(&mut host, "https://example.com").unwrap();
        let _ = super::http_get(&mut host, "https://example.com/a", Vec::new(), None).unwrap();
        let _ = super::http_post_json(
            &mut host,
            "https://example.com/b",
            Vec::new(),
            &json!({"ok": true}),
            None,
        )
        .unwrap();
        let _ = super::ws_connect(&mut host, "wss://example.com/ws", Vec::new(), None).unwrap();
        let _ = super::ws_read(&mut host, Id(1)).unwrap();
        let _ = super::ws_write(&mut host, Id(1), Id(2), true).unwrap();
        let _ = super::tcp_connect(&mut host, "example.com", 443, true, None).unwrap();
        let _ = super::tcp_read(&mut host, Id(3), 1024).unwrap();
        let _ = super::tcp_write(&mut host, Id(3), Id(4)).unwrap();
        let _ = super::auth_begin(&mut host, "/cb", None).unwrap();
        let _ = super::auth_open(&mut host, Id(5), "https://auth.example/go", None).unwrap();
        let _ =
            super::artifact_begin(&mut host, iris_api::v2::task::ArtifactFormat::SubRip).unwrap();
        let _ = super::artifact_write(&mut host, Id(6), Id(7), true).unwrap();
        let _ = super::artifact_read(&mut host, Id(6), 0, 512).unwrap();
        let _ =
            super::hash_current_media(&mut host, Id(8), iris_api::v2::task::FileHash::FullSha256)
                .unwrap();
        let _ = super::read_media_audio(&mut host, Id(8), 1, 0, 15_000).unwrap();
        let _ = super::read_local_file(&mut host, "~/.demo/auth.json").unwrap();
        assert_eq!(host.tasks.len(), 21);
        assert!(
            host.blobs.is_empty(),
            "http_post_json must close its temporary body blob"
        );

        let ok: StoreRead =
            completed_with_message(json!({"ok":{"store_value":"hi","revision":"1"}})).unwrap();
        assert_eq!(ok.store_value.as_deref(), Some("hi"));
        assert_eq!(ok.revision, Some(Id(1)));

        let err = completed_with_message::<StoreRead>(
            json!({"error":{"code":-2,"message":"origin denied"}}),
        )
        .unwrap_err();
        assert_eq!(err, (ErrorCode::Denied, Some("origin denied".into())));
    }
}
