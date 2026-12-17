//! Persistent lightweight `SourceEntrySummary` store per installation
//! (`<state_dir>/<installation_id>.summaries.json`).
//!
//! Stores strictly opaque `entry_id`, `display_name`, and optional `icon` —
//! never URLs, tokens, or credentials. Invalidated on uninstall, content digest
//! change, or `Capability::MediaSource` revocation.
use super::valid_identity;
use crate::json_error;
use iris_api::v2::{ErrorCode, MESSAGE_LIMIT, SourceEntrySummary};
use iris_core::{bounded_json, fs_util};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

const SUMMARY_SCHEMA_VERSION: u32 = 1;
const MAX_SUMMARY_SOURCES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedSourceSummaries {
    schema: u32,
    installation_id: String,
    content_digest: [u8; 32],
    by_source: BTreeMap<String, Vec<SourceEntrySummary>>,
}

#[derive(Clone)]
pub(crate) struct SourceSummaryStore {
    state_dir: PathBuf,
}

impl SourceSummaryStore {
    pub(crate) fn new(state_dir: PathBuf) -> Self {
        Self { state_dir }
    }

    fn path_for(&self, installation_id: &str) -> Result<PathBuf, ErrorCode> {
        if !valid_identity(installation_id) {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(self
            .state_dir
            .join(format!("{installation_id}.summaries.json")))
    }

    /// Loads persisted summaries strictly matching `(installation_id, content_digest)`.
    /// If the digest does not match or the file is stale/invalid, invalidates it
    /// and returns an empty map without waking Wasm.
    pub(crate) fn load_for_version(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
    ) -> BTreeMap<String, Vec<SourceEntrySummary>> {
        let Ok(path) = self.path_for(installation_id) else {
            return BTreeMap::new();
        };
        let file = match fs_util::retry_sharing_violation(|| std::fs::File::open(&path)) {
            Ok(file) => file,
            Err(_) => return BTreeMap::new(),
        };
        let mut bytes = Vec::new();
        if file
            .take(MESSAGE_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return BTreeMap::new();
        }
        let Ok(record) = bounded_json::decode::<PersistedSourceSummaries>(&bytes, MESSAGE_LIMIT)
        else {
            return BTreeMap::new();
        };
        if record.schema != SUMMARY_SCHEMA_VERSION
            || record.installation_id != installation_id
            || record.content_digest != content_digest
            || record.by_source.len() > MAX_SUMMARY_SOURCES
        {
            let _ = std::fs::remove_file(&path);
            return BTreeMap::new();
        }
        for (source_id, entries) in &record.by_source {
            if !iris_api::is_valid_id(source_id)
                || SourceEntrySummary::validate_all(entries).is_err()
            {
                let _ = std::fs::remove_file(&path);
                return BTreeMap::new();
            }
        }
        record.by_source
    }

    pub(crate) fn save_source(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
        source_id: &str,
        entries: Vec<SourceEntrySummary>,
    ) -> Result<BTreeMap<String, Vec<SourceEntrySummary>>, ErrorCode> {
        if !iris_api::is_valid_id(source_id) {
            return Err(ErrorCode::InvalidArgument);
        }
        SourceEntrySummary::validate_all(&entries).map_err(|_| ErrorCode::InvalidArgument)?;
        let path = self.path_for(installation_id)?;
        let mut by_source = self.load_for_version(installation_id, content_digest);
        if entries.is_empty() {
            by_source.remove(source_id);
        } else {
            if !by_source.contains_key(source_id) && by_source.len() >= MAX_SUMMARY_SOURCES {
                return Err(ErrorCode::QuotaExceeded);
            }
            by_source.insert(source_id.to_owned(), entries);
        }
        let record = PersistedSourceSummaries {
            schema: SUMMARY_SCHEMA_VERSION,
            installation_id: installation_id.to_owned(),
            content_digest,
            by_source: by_source.clone(),
        };
        let bytes = bounded_json::encode(&record, MESSAGE_LIMIT).map_err(json_error)?;
        fs_util::atomic_write_private(&path, bytes).map_err(|_| ErrorCode::IoError)?;
        Ok(by_source)
    }

    pub(crate) fn invalidate(state_dir: &Path, installation_id: &str) -> Result<(), ErrorCode> {
        if !valid_identity(installation_id) {
            return Err(ErrorCode::InvalidArgument);
        }
        let path = state_dir.join(format!("{installation_id}.summaries.json"));
        if let Err(err) = std::fs::remove_file(&path)
            && err.kind() != ErrorKind::NotFound
        {
            return Err(ErrorCode::IoError);
        }
        Ok(())
    }
}
