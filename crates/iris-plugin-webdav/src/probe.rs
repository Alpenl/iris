//! Bounded WebDAV connection probe run before saving or on "Test Connection".
use super::{
    browse::{self, PropfindOp, PropfindStep},
    modal::ValidatedServer,
    protocol::{WebDavAuth, WebDavConnection},
};
use iris_plugin_sdk::{
    api::v2::{ErrorCode, HostCommand, Id},
    client::Host,
};
use serde_json::Value;

/// High-bit tag so probe origin consent requests never collide with host-allocated
/// sequential `SourceBrowse` / `SourceResolve` request IDs (`1, 2, 3, ...`),
/// while staying strictly within `1..=i64::MAX`.
const PROBE_ORIGIN_ID_BASE: u64 = 1 << 48;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProbeReceipt {
    pub conn: WebDavConnection,
    pub secret: Option<String>,
    pub item_count: usize,
}

pub(super) enum Progress {
    Pending {
        commands: Vec<HostCommand>,
        next_op: Option<Id>,
    },
    Ready {
        item_count: usize,
    },
    Failed(String),
}

pub(super) struct ProbeJob {
    pub seq: u64,
    pub origin_request_id: Id,
    pub modal_id: String,
    pub save_after: bool,
    pub validated: ValidatedServer,
    op: PropfindOp,
}

impl ProbeJob {
    pub fn start(
        seq: u64,
        modal_id: String,
        save_after: bool,
        validated: ValidatedServer,
        host: &mut impl Host,
    ) -> Result<(Self, Id), ErrorCode> {
        let (op, id) = PropfindOp::start(&validated.conn, "/", 15_000, host)?;
        Ok((
            Self {
                seq,
                origin_request_id: Id(PROBE_ORIGIN_ID_BASE | (seq & 0xFFFF_FFFF)),
                modal_id,
                save_after,
                validated,
                op,
            },
            id,
        ))
    }

    pub fn waiting_origin(&self) -> bool {
        self.op.waiting_origin()
    }

    pub fn cancel(self, host: &mut impl Host) {
        self.op.cancel(host);
    }

    pub fn authorized(
        &mut self,
        origin: String,
        grant: Option<Id>,
        insecure: bool,
        host: &mut impl Host,
    ) -> Result<Id, ErrorCode> {
        match self.op.authorized(
            &self.validated.conn,
            &origin,
            grant,
            insecure,
            self.validated.secret.as_deref(),
            false,
            host,
        )? {
            PropfindStep::Pending {
                next_op: Some(op), ..
            } => Ok(op),
            _ => Err(ErrorCode::BadState),
        }
    }

    pub fn complete(&mut self, value: Value, host: &mut impl Host) -> Result<Progress, ErrorCode> {
        match self.op.complete(
            &self.validated.conn,
            self.origin_request_id,
            value,
            self.validated.secret.as_deref(),
            false,
            host,
        )? {
            PropfindStep::Pending { commands, next_op } => {
                Ok(Progress::Pending { commands, next_op })
            }
            PropfindStep::Listing(listing) => Ok(Progress::Ready {
                item_count: listing.subfolders.len() + listing.entries.len(),
            }),
            PropfindStep::HttpError(err) => Ok(Progress::Failed(err.message.into())),
            PropfindStep::CachedReady => Err(ErrorCode::BadState),
        }
    }
}

pub(super) fn error_message(code: ErrorCode, auth: Option<&WebDavAuth>) -> &'static str {
    browse::failure_message_for_auth(code, auth)
}
