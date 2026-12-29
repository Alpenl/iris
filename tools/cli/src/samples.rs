//! Only the lightweight author examples in docs/PLUGINS.md and
//! tests/probes/plugin_ui. These shapes are never deserialized as a V2 package.
use super::{Diagnostic, MANIFEST, Position, SCRIPT, input, json};
use iris_api::{is_reserved_official_id, is_valid_id, validate_single_line};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Workspace {
    layout: Vec<String>,
    button: Button,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Button {
    id: String,
    role: String,
    label: String,
    command: String,
}

pub(super) fn workspace(data: &[u8], wire: &serde_json::Value) -> Result<&'static str, Diagnostic> {
    let Workspace { layout, button } = json::typed(MANIFEST, "workspace", data, wire)?;
    if button.role != "button"
        || !is_valid_id(&button.id)
        || matches!(button.id.as_str(), "close" | "restore")
    {
        return Err(Diagnostic::new(
            MANIFEST,
            "button",
            "IRIS-UI-003",
            "invalid button role or identifier",
            "Give the button a distinct control ID and the button role.",
        ));
    }
    if button.label.trim().is_empty() || validate_single_line(&button.label, 256).is_err() {
        return Err(Diagnostic::new(
            MANIFEST,
            "button.label",
            "IRIS-UI-002",
            "invalid accessible name",
            "Supply a non-empty, single-line label within 256 bytes.",
        ));
    }
    if button.command != "bookmark.add" {
        return Err(Diagnostic::new(
            MANIFEST,
            "button.command",
            "IRIS-UI-003",
            "unknown sample action",
            "Use the bookmark.add action supported by this sample.",
        ));
    }
    let slots: BTreeSet<_> = layout.iter().map(String::as_str).collect();
    if layout.len() != 3 || slots != BTreeSet::from(["restore", "close", button.id.as_str()]) {
        return Err(Diagnostic::new(
            MANIFEST,
            "layout",
            "IRIS-UI-003",
            "missing or duplicate slot",
            "Place restore, close and the declared button exactly once each.",
        ));
    }
    Ok("workspace_sample")
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Header {
    id: String,
    contributes: Contribution,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Contribution {
    Commands(Vec<String>),
    Viewers(Vec<Viewer>),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Viewer {
    id: String,
    extensions: Vec<String>,
    intents: Vec<String>,
}

fn script_error(field: &str, reason: &'static str, hint: &'static str) -> Diagnostic {
    let mut issue = Diagnostic::new(SCRIPT, field, "IRIS-PLUGIN-001", reason, hint);
    if field != "$" {
        issue.position = Some(Position {
            line: if field == "entry" { 2 } else { 1 },
            column: 1,
        });
    }
    issue
}

pub(super) fn javascript(bytes: &[u8]) -> Result<&'static str, Diagnostic> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| script_error("$", "invalid UTF-8", "Save the script as UTF-8."))?;
    let (raw, body) = input::script(text).map_err(|reason| {
        script_error(
            "@iris",
            reason,
            "Use one // @iris JSON header on the first line.",
        )
    })?;
    if raw.len() + input::PREFIX.len() > 1024 {
        return Err(script_error(
            "@iris",
            "oversized sample header",
            "Keep the first line within 1024 bytes.",
        ));
    }
    let data = raw.as_bytes();
    let header: Header = json::parse(SCRIPT, data)
        .and_then(|wire| json::typed(SCRIPT, "@iris", data, &wire))
        .map_err(|mut issue| {
            if let Some(pos) = &mut issue.position {
                pos.column += input::PREFIX.len();
            }
            issue
        })?;
    if !is_valid_id(&header.id) || is_reserved_official_id(&header.id) {
        return Err(script_error(
            "id",
            "invalid or reserved script identifier",
            "Use a non-official plugin ID.",
        ));
    }
    let mut ids = BTreeSet::new();
    let entry = match &header.contributes {
        Contribution::Commands(list) => {
            if list.is_empty() || list.iter().any(|id| !is_valid_id(id) || !ids.insert(id)) {
                return Err(script_error(
                    "contributes.commands",
                    "invalid or duplicate command",
                    "Declare distinct command IDs.",
                ));
            }
            "activate"
        }
        Contribution::Viewers(list) => {
            if list.is_empty()
                || list.iter().any(|v| {
                    let mut extensions = BTreeSet::new();
                    !is_valid_id(&v.id)
                        || !ids.insert(&v.id)
                        || v.intents.as_slice() != ["view"]
                        || v.extensions.is_empty()
                        || v.extensions.iter().any(|ext| {
                            ext.is_empty()
                                || !ext.bytes().all(|b| b.is_ascii_alphanumeric())
                                || !extensions.insert(ext.to_ascii_lowercase())
                        })
                })
            {
                return Err(script_error(
                    "contributes.viewers",
                    "invalid or duplicate viewer declaration",
                    "Use distinct viewer IDs, local extensions and the view intent.",
                ));
            }
            "open"
        }
    };
    if !input::exports(body, entry) {
        return Err(script_error(
            "entry",
            "missing leading named export",
            "Start the script body with an exported activate function for commands or open for viewers.",
        ));
    }
    Ok("script_declaration")
}
