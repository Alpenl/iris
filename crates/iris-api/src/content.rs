//! Declarative content controls. Only the owning plugin knows what a target means.
mod collection;
mod text;
use crate::integer::{Id, WireU64};
pub use collection::*;
use serde::{Deserialize, Serialize};
pub use text::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubmitKeys {
    Enter,
    #[default]
    CommandEnter,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentScope {
    #[default]
    Media,
    Window,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContentTarget {
    Sidebar {
        id: String,
    },
    Modal {
        modal_id: String,
        id: String,
    },
    Row {
        mount_id: Id,
        key: String,
        revision: WireU64,
        widget_id: Option<String>,
    },
    Editor {
        id: String,
        draft_key: String,
        modal_id: Option<String>,
    },
}

/// A single-use reference. No path or file read interface crosses the boundary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub id: Id,
    pub name: String,
    pub bytes: WireU64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentInput {
    pub text: String,
    pub revision: WireU64,
    pub attachments: Vec<Selection>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentAction {
    pub invocation_id: Id,
    pub action_id: String,
    pub target: ContentTarget,
    pub input: Option<ContentInput>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentOutcome {
    Confirmed,
    Rejected,
    Unknown,
}
