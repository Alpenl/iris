//! Reads the few user files that the installed manifest names.
use crate::{
    actor::{IoOutcome, Operation, TaskContext},
    instance::Blob,
    ledger::{Activity, Resource},
    package::{open_regular_nofollow, read_bounded},
};
use iris_api::v2::{Capability, ErrorCode, task::LOCAL_FILE_MAX_BYTES};
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

pub(crate) struct LocalFiles {
    /// Exact `~/…` paths approved at installation.
    approved: Vec<String>,
    home: Option<PathBuf>,
    activity: Activity,
}

impl LocalFiles {
    pub(crate) fn new(
        grants: &BTreeSet<Capability>,
        declared: Vec<String>,
        home: Option<PathBuf>,
    ) -> Self {
        let granted = grants.contains(&Capability::ReadLocalFiles);
        Self {
            approved: if granted { declared } else { Vec::new() },
            home,
            activity: Activity::default(),
        }
    }

    pub(crate) fn read(&self, path: &str, context: TaskContext) -> Result<Operation, ErrorCode> {
        if !self.approved.iter().any(|approved| approved == path) {
            return Err(ErrorCode::Denied);
        }
        let file = self
            .home
            .as_ref()
            .zip(path.strip_prefix("~/"))
            .map(|(home, rest)| home.join(rest))
            .ok_or(ErrorCode::IoError)?;
        let lease = context.ledger.reserve(
            &context.owner,
            &[(Resource::HostBytes, LOCAL_FILE_MAX_BYTES as u64)],
        )?;
        let activity = self.activity.start();
        Ok(Operation::blocking(move || {
            let _activity = activity;
            let _lease = lease;
            let bytes = read_bounded(open_regular_nofollow(&file)?, LOCAL_FILE_MAX_BYTES)?;
            if context.cancel.is_cancelled() {
                return Err(ErrorCode::Cancelled);
            }
            let blob = Arc::new(Blob::new(&context.ledger, &context.owner, bytes)?);
            Ok(IoOutcome::new(
                serde_json::json!({ "eof": true }),
                Some(blob),
            ))
        }))
    }

    pub(crate) fn is_quiescent(&self) -> bool {
        self.activity.is_idle()
    }
}
