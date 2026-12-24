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

    /// Reads a persisted summary record without mutating the source file.
    /// Parse and validation failures stay errors so callers that would write
    /// back cannot silently replace the user's original data.
    fn read_record(
        &self,
        installation_id: &str,
    ) -> Result<Option<PersistedSourceSummaries>, ErrorCode> {
        let path = self.path_for(installation_id)?;
        let file = match fs_util::retry_sharing_violation(|| std::fs::File::open(&path)) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(ErrorCode::IoError),
        };
        let mut bytes = Vec::new();
        file.take(MESSAGE_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ErrorCode::IoError)?;
        let record = bounded_json::decode::<PersistedSourceSummaries>(&bytes, MESSAGE_LIMIT)
            .map_err(json_error)?;
        if record.schema != SUMMARY_SCHEMA_VERSION
            || record.installation_id != installation_id
            || record.by_source.len() > MAX_SUMMARY_SOURCES
        {
            return Err(ErrorCode::InvalidArgument);
        }
        for (source_id, entries) in &record.by_source {
            if !iris_api::is_valid_id(source_id)
                || SourceEntrySummary::validate_all(entries).is_err()
            {
                return Err(ErrorCode::InvalidArgument);
            }
        }
        Ok(Some(record))
    }

    /// Loads persisted summaries strictly matching `(installation_id, content_digest)`.
    /// A stale digest is an intentional invalidation. Malformed or semantically
    /// invalid data is preserved and treated as unavailable, never deleted.
    pub(crate) fn load_for_version(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
    ) -> BTreeMap<String, Vec<SourceEntrySummary>> {
        let Ok(path) = self.path_for(installation_id) else {
            return BTreeMap::new();
        };
        let Ok(Some(record)) = self.read_record(installation_id) else {
            return BTreeMap::new();
        };
        if record.content_digest != content_digest {
            let _ = std::fs::remove_file(path);
            return BTreeMap::new();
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
        let mut by_source = match self.read_record(installation_id)? {
            None => BTreeMap::new(),
            Some(record) if record.content_digest == content_digest => record.by_source,
            Some(_) => {
                // A different installed version owns this file. Its summaries
                // are intentionally discarded before writing the new version.
                let _ = std::fs::remove_file(&path);
                BTreeMap::new()
            }
        };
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

#[cfg(test)]
mod tests {
    use super::SourceSummaryStore;
    use crate::instance::next_id;
    use iris_api::v2::{ErrorCode, SourceEntrySummary};
    use std::fs;

    #[test]
    fn malformed_summary_is_preserved_and_save_is_blocked() {
        let root = std::env::temp_dir().join(format!(
            "iris-source-summary-fail-closed-{}",
            next_id().unwrap()
        ));
        fs::create_dir_all(&root).unwrap();
        let installation = "0123456789abcdef0123456789abcdef";
        let path = root.join(format!("{installation}.summaries.json"));
        let original = br#"{"schema":1,"installation_id":"broken"}"#;
        fs::write(&path, original).unwrap();

        let store = SourceSummaryStore::new(root.clone());
        let result = store.save_source(
            installation,
            [7; 32],
            "nas",
            vec![SourceEntrySummary {
                entry_id: "episode-1".into(),
                display_name: "Episode 1".into(),
                icon: None,
            }],
        );
        assert!(matches!(
            result,
            Err(ErrorCode::InvalidArgument | ErrorCode::IoError)
        ));
        assert_eq!(fs::read(&path).unwrap(), original);
        let _ = fs::remove_dir_all(root);
    }
}
