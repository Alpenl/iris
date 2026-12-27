//! Reads the few user files that the installed manifest names.
use crate::{
    actor::{IoOutcome, Operation, TaskContext},
    files::identity::{PinnedFile, path_without_links},
    instance::Blob,
    ledger::{Activity, Resource},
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
            let safe_path = path_without_links(&file)?;
            if std::fs::symlink_metadata(&safe_path)
                .map_err(|_| ErrorCode::IoError)?
                .is_dir()
            {
                return Err(ErrorCode::Unsupported);
            }
            let pinned = PinnedFile::open(&safe_path)?;
            if pinned.initial.size > LOCAL_FILE_MAX_BYTES as u64 {
                return Err(ErrorCode::QuotaExceeded);
            }
            let mut bytes = vec![0u8; pinned.initial.size as usize];
            let mut offset = 0usize;
            while offset < bytes.len() {
                let n = pinned.read_at(offset as u64, &mut bytes[offset..], &context.cancel)?;
                if n == 0 {
                    return Err(ErrorCode::IoError);
                }
                offset += n;
            }
            pinned.unchanged()?;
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
