//! Typed asynchronous task submission, O(log N) completion routing, and
//! scope-safe cancellation helpers for ABI v2 guests.

use crate::client::Host;
use iris_api::v2::{
    ErrorCode, Id,
    task::{CredentialBucket, Task},
    task_result::TaskError,
};
use serde::de::DeserializeOwned;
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
    /// Use this when the host has already revoked the previous `Generation` scope
    /// (calling `host.close` on handles from a revoked scope is invalid under ABI v2).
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

pub fn http_read(host: &mut impl Host, handle: Id, len: u32) -> Result<Id, ErrorCode> {
    host.submit(&Task::HttpRead { handle, len })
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
        let _ = secret_read(&mut host, CredentialBucket::Plugin, "s").unwrap();
        let _ = origin_lookup(&mut host, "https://example.com").unwrap();
        assert_eq!(host.tasks.len(), 4);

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
