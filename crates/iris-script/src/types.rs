//! Host bridge contract and semantic UI/viewer output types shared by host and CLI.
use crate::error::{CallbackId, HostError};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

/// Static AST summary of host capabilities referenced by literals and member calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StaticHostUsage {
    pub annotations_cmd: bool,
    pub playback_cmd: bool,
    pub notifications: bool,
    pub read_state: bool,
}

/// Recognized module entry exports supported by Iris script plugins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryExport {
    Activate,
    Run,
    Panel,
    Open,
    Browse,
}

impl EntryExport {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Activate => "activate",
            Self::Run => "run",
            Self::Panel => "panel",
            Self::Open => "open",
            Self::Browse => "browse",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "activate" => Some(Self::Activate),
            "run" => Some(Self::Run),
            "panel" => Some(Self::Panel),
            "open" => Some(Self::Open),
            "browse" => Some(Self::Browse),
            _ => None,
        }
    }
}

/// Action bound to a semantic control emitted by a script panel or viewer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "target", rename_all = "snake_case")]
pub enum ControlAction {
    None,
    Command(String),
    Callback(CallbackId),
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Unified semantic control descriptor produced by JSX/JS panel scripts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlDescriptor {
    pub id: String,
    pub label: String,
    pub role: String,
    pub action: ControlAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
}

/// Structured output returned by a script `panel(ui, context)` export.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layout: Vec<String>,
    #[serde(default)]
    pub controls: Vec<ControlDescriptor>,
}

/// Text/content block rendered by a script viewer `open(view)` export.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerBlock {
    pub kind: String,
    pub text: String,
}

/// Structured output returned by a script `open(view)` viewer export.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<ViewerBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub controls: Vec<ControlDescriptor>,
}

/// Controlled host capability bridge injected into sandboxed script invocations.
///
/// The host enforces all permissions, scopes, grants, and cancellation checks behind this trait.
pub trait HostBridge {
    /// Execute a host command such as `"bookmark.add"`.
    fn run_command(&mut self, id: &str) -> Result<(), HostError>;

    /// Read a per-(window, media-load) temporary state value.
    fn media_get(&mut self, key: &str) -> Result<Option<JsonValue>, HostError>;

    /// Write a per-(window, media-load) temporary state value.
    fn media_set(&mut self, key: &str, value: JsonValue) -> Result<(), HostError>;

    /// Display a short host toast notification.
    fn toast(&mut self, text: &str) -> Result<(), HostError>;

    /// Read authorized UTF-8 text from the selected viewer resource up to `max_bytes`.
    fn read_text(&mut self, max_bytes: usize) -> Result<String, HostError>;

    /// Polled periodically (at least every 256 VM steps) and before every host call.
    fn check_cancelled(&self) -> Result<(), HostError>;
}
