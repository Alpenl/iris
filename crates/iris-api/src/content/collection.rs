//! Window-scoped reads of a bounded sequence of variable-height rows.
//! A mount and every request are minted by the host. The guest owns ordering
//! and any remote cursors. Neither numeric row indices nor display text are IDs.

use crate::{
    Widget,
    integer::{Id, WireU64},
};
use serde::{Deserialize, Serialize};

/// Also subject to the encoded size of the complete guest response.
pub const COLLECTION_BATCH_ROWS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionReason {
    Initial,
    Before,
    After,
    /// Rebuild a bounded window around the anchor after a revision gap.
    Restore,
    Refresh,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionRead {
    pub mount_id: Id,
    pub request_id: Id,
    /// ID of the collection control in the active panel.
    pub id: String,
    pub data_key: String,
    pub base_revision: WireU64,
    /// Current edges after any eviction. Echo unchanged edges on a local edit.
    pub before: bool,
    pub after: bool,
    pub reason: CollectionReason,
    /// First retained key for Before, last for After, reading anchor otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    /// Byte limit for the entire encoded response including the reply envelope.
    pub byte_budget: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionRow {
    pub key: String,
    /// Positive, increasing when the visible content or available actions change.
    pub revision: WireU64,
    pub widgets: Vec<Widget>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CollectionChange {
    /// Replaces the resident range. Must be the sole change in a batch.
    Reset {
        rows: Vec<CollectionRow>,
    },
    /// Insert at the beginning when `after` is absent.
    Insert {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
        rows: Vec<CollectionRow>,
    },
    Replace {
        row: CollectionRow,
    },
    Remove {
        key: String,
    },
}

/// A single atomic update. Operations address keys in the result of the
/// preceding operation. A nonempty operation sequence or boundary change advances the revision
/// by one. An unchanged response retains the current revision.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionBatch {
    pub mount_id: Id,
    pub request_id: Id,
    pub base_revision: WireU64,
    pub revision: WireU64,
    pub changes: Vec<CollectionChange>,
    /// More rows can be fetched before or after the resulting range.
    pub before: bool,
    pub after: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_uses_decimal_handles_and_rejects_unrecognized_fields() {
        let request = CollectionRead {
            mount_id: Id(9_007_199_254_740_993),
            request_id: Id(1),
            id: "notes".into(),
            data_key: "page-a".into(),
            base_revision: WireU64(7),
            before: false,
            after: true,
            reason: CollectionReason::After,
            anchor: Some("last".into()),
            byte_budget: 65536,
        };
        let mut wire = serde_json::to_value(&request).unwrap();
        assert_eq!(wire["mount_id"], "9007199254740993");
        assert_eq!(wire["base_revision"], "7");
        assert_eq!(
            serde_json::from_value::<CollectionRead>(wire.clone()).unwrap(),
            request
        );
        wire["index"] = 1.into();
        assert!(serde_json::from_value::<CollectionRead>(wire).is_err());
        assert!(
            serde_json::from_str::<CollectionChange>(
                r#"{"kind":"remove","key":"id","extra":false}"#
            )
            .is_err()
        );
    }
}
