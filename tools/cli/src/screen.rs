//! Unified semantic UI projection and permission policy shared by declarative
//! previews and real sandboxed script sessions.
use crate::{
    Diagnostic, MANIFEST,
    input::Template,
    package::{Display, SCRIPT_ENTRY},
    reference::Landing,
    samples,
};
use iris_api::v2::Capability;
use iris_script::{ControlAction, ControlDescriptor, PanelOutput, ViewerOutput};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Control {
    pub id: String,
    pub role: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Screen {
    pub title: String,
    pub focus: Option<String>,
    pub controls: Vec<Control>,
    pub sample_window: u64,
    pub sample_position_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_seek_target_seconds: Option<f64>,
    #[serde(skip)]
    identity: String,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub permissions: BTreeSet<String>,
}

fn blocked(field: &str) -> Diagnostic {
    let (reason, hint) = match field {
        "id" => (
            "the plugin ID changed during preview",
            "Preview a different plugin in a new session.",
        ),
        "permissions" => (
            "a requested permission is outside the offline preview",
            "Use check to inspect the requested permissions. Preview grants no access.",
        ),
        "network" | "url_patterns" => (
            "the offline preview cannot use network declarations",
            "Use check to inspect the package without contacting a service.",
        ),
        "local_files" => (
            "the offline preview cannot open declared local files",
            "Use check to inspect the package without reading those files.",
        ),
        _ => (
            "the offline preview cannot resolve another plugin or a delivery contract",
            "Use check to inspect the declared dependencies and contracts.",
        ),
    };
    Diagnostic::new(MANIFEST, field, "IRIS-PLUGIN-001", reason, hint)
}

/// Keep the archive's explanation and the live dev/preview on the same policy.
pub(super) fn preview_permissions(wire: &Value) -> Result<BTreeSet<String>, Diagnostic> {
    let is_script = match wire["entry"].as_str() {
        None => false,
        Some(SCRIPT_ENTRY) => true,
        Some(_) => return Err(crate::package::preview_entry()),
    };
    if wire["network"].as_object().is_some_and(|o| {
        o.values()
            .any(|v| v.as_array().is_none_or(|a| !a.is_empty()))
    }) {
        return Err(blocked("network"));
    }
    for field in [
        "local_files",
        "url_patterns",
        "dependencies",
        "delivery_contracts",
    ] {
        if wire[field].as_array().is_some_and(|a| !a.is_empty()) {
            return Err(blocked(field));
        }
    }
    let mut requested = BTreeSet::new();
    for value in wire["permissions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let allowed = samples::parse_capability(value).is_some_and(|cap| {
            if is_script {
                samples::is_allowed_script_capability(cap)
            } else {
                matches!(
                    cap,
                    Capability::ReadState
                        | Capability::ControlPlayback
                        | Capability::UiTheme
                        | Capability::UiStatus
                        | Capability::UiSidebar
                        | Capability::UiModal
                        | Capability::UiOverlay
                )
            }
        });
        if !allowed {
            return Err(blocked("permissions"));
        }
        requested.insert(value.into());
    }
    Ok(requested)
}

fn ensure_ui(
    ok: bool,
    file: &str,
    field: &str,
    code: &'static str,
    reason: &'static str,
    hint: &'static str,
) -> Result<(), Diagnostic> {
    if ok {
        Ok(())
    } else {
        Err(Diagnostic::new(file, field, code, reason, hint))
    }
}

const MAX_CONTROL_ID_CHARS: usize = 80;
const MAX_CONTROL_LABEL_CHARS: usize = 120;
const MAX_CONTROL_TEXT_CHARS: usize = 256;

pub(crate) fn has_unsafe_line_char(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_control() || iris_api::is_bidi_control(c) || matches!(c, '\u{2028}' | '\u{2029}')
    })
}

pub(crate) fn is_valid_single_line(s: &str, max_chars: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= max_chars && !has_unsafe_line_char(s)
}

pub(crate) fn is_valid_token_str(s: &str) -> bool {
    s.trim().len() == s.len() && is_valid_single_line(s, MAX_CONTROL_ID_CHARS)
}

fn is_valid_optional_text(s: &str) -> bool {
    s.chars().count() <= MAX_CONTROL_TEXT_CHARS && !has_unsafe_line_char(s)
}

/// Unified semantic control gate matching `iris-plugin-host` and desktop `SemanticControlSet`.
pub(crate) fn validate_control_descriptor(
    file: &str,
    c: &ControlDescriptor,
) -> Result<(), Diagnostic> {
    ensure_ui(
        is_valid_token_str(&c.id),
        file,
        "controls.id",
        "IRIS-UI-003",
        "control missing valid identifier",
        "Provide a distinct, trimmed single-line control ID within 80 characters.",
    )?;
    ensure_ui(
        matches!(c.role.as_str(), "button" | "text" | "toggle"),
        file,
        "controls.role",
        "IRIS-UI-003",
        "invalid semantic control role",
        "Use a supported script panel role: button, text or toggle.",
    )?;
    ensure_ui(
        is_valid_single_line(&c.label, MAX_CONTROL_LABEL_CHARS),
        file,
        "button.label",
        "IRIS-UI-002",
        "missing or invalid accessible name",
        "Give every emitted control a non-empty single-line accessible label within 120 characters.",
    )?;
    if let Some(desc) = &c.description {
        ensure_ui(
            is_valid_optional_text(desc),
            file,
            "controls.description",
            "IRIS-UI-002",
            "invalid control description",
            "Keep control descriptions single-line within 256 characters and free of control/bidi characters.",
        )?;
    }
    if let Some(val) = &c.value {
        ensure_ui(
            is_valid_optional_text(val),
            file,
            "controls.value",
            "IRIS-UI-002",
            "invalid control value",
            "Keep control values single-line within 256 characters and free of control/bidi characters.",
        )?;
    }
    if let ControlAction::Command(cmd) = &c.action {
        ensure_ui(
            is_valid_token_str(cmd) && samples::ALLOWED_HOST_COMMANDS.contains(&cmd.as_str()),
            file,
            "button.command",
            "IRIS-UI-003",
            "invalid control command target",
            "Specify a supported host command identifier.",
        )?;
    }
    Ok(())
}

pub(crate) fn validate_control_set(
    file: &str,
    controls: &[ControlDescriptor],
) -> Result<(), Diagnostic> {
    let mut ids = BTreeSet::new();
    for control in controls {
        validate_control_descriptor(file, control)?;
        ensure_ui(
            ids.insert(control.id.as_str()),
            file,
            "controls.id",
            "IRIS-UI-003",
            "duplicate control identifier in panel output",
            "Assign each emitted control a unique id.",
        )?;
    }
    Ok(())
}

fn validate_optional_title(file: &str, field: &str, title: Option<&str>) -> Result<(), Diagnostic> {
    ensure_ui(
        title.is_none_or(|t| is_valid_single_line(t, MAX_CONTROL_LABEL_CHARS)),
        file,
        field,
        "IRIS-UI-002",
        "invalid output title",
        "Use a non-empty single-line title within 120 characters free of control or bidi characters.",
    )
}

pub(crate) fn validate_panel_output(file: &str, panel: &PanelOutput) -> Result<(), Diagnostic> {
    validate_optional_title(file, "panel.title", panel.title.as_deref())?;
    let mut slots = BTreeSet::new();
    for slot in &panel.layout {
        ensure_ui(
            is_valid_token_str(slot) && slots.insert(slot.as_str()),
            file,
            "controls.layout",
            "IRIS-UI-003",
            "invalid or duplicate panel layout slot",
            "Use unique trimmed single-line slot identifiers within 80 characters.",
        )?;
    }
    validate_control_set(file, &panel.controls)
}

pub(crate) fn sanitize_text(value: &str) -> String {
    value
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !iris_api::is_bidi_control(c)
                && !matches!(c, '\u{2028}' | '\u{2029}')
        })
        .collect()
}

impl Screen {
    fn empty(identity: &str, title: &str, permissions: BTreeSet<String>, sample: Landing) -> Self {
        Self {
            identity: identity.into(),
            title: sanitize_text(title),
            focus: None,
            controls: Vec::new(),
            permissions,
            sample_window: sample.window,
            sample_position_seconds: sample.seconds,
            sample_seek_target_seconds: None,
        }
    }

    fn add(&mut self, id: &str, role: &str, label: &str) {
        self.controls.push(Control {
            id: sanitize_text(id),
            role: sanitize_text(role),
            label: sanitize_text(label),
            action: None,
            description: None,
            disabled: false,
        });
    }

    fn add_descriptor(&mut self, desc: &ControlDescriptor) {
        let action = match &desc.action {
            ControlAction::None => None,
            ControlAction::Command(cmd) => Some(format!("command:{cmd}")),
            ControlAction::Callback(id) => Some(format!("callback:{id}")),
        };
        self.controls.push(Control {
            id: sanitize_text(&desc.id),
            role: sanitize_text(&desc.role),
            label: sanitize_text(&desc.label),
            action,
            description: desc.description.as_deref().map(sanitize_text),
            disabled: desc.disabled,
        });
    }

    fn add_manifest_commands(&mut self, wire: &Value) {
        for cmd in wire["commands"].as_array().into_iter().flatten() {
            self.add(
                cmd["id"].as_str().unwrap_or_default(),
                "command",
                cmd["title"].as_str().unwrap_or_default(),
            );
        }
    }

    fn view(&mut self, node: &Value, display: &Display) {
        let role = node["kind"].as_str().unwrap_or_default();
        let label = if node["label"].is_object() {
            &node["label"]
        } else {
            node
        };
        let id = node["id"].as_str().unwrap_or_default();
        if matches!(role, "text" | "button" | "range") {
            let value = label["message_key"]
                .as_str()
                .and_then(|key| display.messages.get(key).cloned())
                .or_else(|| label["value"].as_str().map(str::to_owned))
                .or_else(|| {
                    label["bind"].as_str().map(|key| match key {
                        "playback.position" => format!("{} s", self.sample_position_seconds),
                        "playback.duration" => "180 s".into(),
                        "playback.paused" => "Paused".into(),
                        _ => format!("[{key}]"),
                    })
                })
                .or_else(|| node["action"].as_str().map(str::to_owned))
                .unwrap_or_else(|| id.to_owned());
            self.add(id, role, &value);
        }
        for child in node["children"].as_array().into_iter().flatten() {
            if role != "pages" || node["start"] == child["id"] {
                self.view(child, display);
            }
        }
    }

    fn pick_initial_focus(&mut self) {
        if self.focus.is_none() {
            self.focus = self
                .controls
                .iter()
                .find(|c| {
                    !c.id.is_empty()
                        && !c.disabled
                        && matches!(
                            c.role.as_str(),
                            "command" | "button" | "toggle" | "range" | "viewer"
                        )
                })
                .map(|c| c.id.clone());
        }
    }

    pub fn build(
        kind: Template,
        wire: &Value,
        display: &Display,
        sample: Landing,
    ) -> Result<Self, Diagnostic> {
        let id = wire["id"].as_str().unwrap_or_default();
        let perms = if kind == Template::Config {
            preview_permissions(wire)?
        } else {
            BTreeSet::new()
        };
        let mut screen = Self::empty(id, wire["name"].as_str().unwrap_or(id), perms, sample);
        if kind == Template::Config {
            if let Some(preset) = wire["preset"]["name"].as_str() {
                screen.add("preset", "preset", preset);
            }
            if let Some(step) = wire["preset"]["playback"]["seek_step"].as_f64() {
                let target = (sample.seconds + step).min(180.0);
                screen.sample_seek_target_seconds = Some(target);
                screen.add("seek_step", "button", &format!("+{step} s → {target} s"));
            }
            if let Some(main) = &display.main {
                screen.view(main, display);
            }
        }
        screen.add_manifest_commands(wire);
        screen.pick_initial_focus();
        Ok(screen)
    }

    pub fn from_script(
        wire: &Value,
        permissions: BTreeSet<String>,
        panel: Option<&PanelOutput>,
        viewer: Option<&ViewerOutput>,
        sample: Landing,
    ) -> Self {
        let id = wire["id"].as_str().unwrap_or_default();
        let title = panel
            .and_then(|p| p.title.as_deref())
            .or_else(|| viewer.and_then(|v| v.title.as_deref()))
            .or_else(|| wire["name"].as_str())
            .unwrap_or(id);
        let mut screen = Self::empty(id, title, permissions, sample);
        if let Some(panel) = panel {
            if !panel.layout.is_empty() {
                for slot in &panel.layout {
                    match slot.as_str() {
                        "restore" => screen.add("restore", "button", "Restore"),
                        "close" => screen.add("close", "button", "Close"),
                        other => {
                            if let Some(desc) = panel.controls.iter().find(|c| c.id == other) {
                                screen.focus.get_or_insert_with(|| desc.id.clone());
                                screen.add_descriptor(desc);
                            }
                        }
                    }
                }
            } else {
                panel.controls.iter().for_each(|d| screen.add_descriptor(d));
            }
        } else if let Some(viewer) = viewer {
            for (idx, block) in viewer.blocks.iter().enumerate() {
                // validate_page has already applied the public multiline text rules.
                screen.controls.push(Control {
                    id: format!("block-{idx}"),
                    role: "text".into(),
                    label: block.text.clone(),
                    action: None,
                    description: None,
                    disabled: false,
                });
            }
        } else {
            screen.add_manifest_commands(wire);
        }
        screen.pick_initial_focus();
        screen
    }

    pub fn inherit(&mut self, last: &Screen) -> Result<(), Diagnostic> {
        if self.identity != last.identity {
            return Err(blocked("id"));
        }
        ensure_ui(
            self.permissions.is_subset(&last.permissions),
            MANIFEST,
            "permissions",
            "IRIS-PLUGIN-001",
            "the new revision requests additional permissions",
            "The previous preview is still active. Review the added permissions before starting a new session.",
        )?;
        if let Some(id) = &last.focus
            && let Some(prev) = last.controls.iter().find(|c| &c.id == id)
            && self
                .controls
                .iter()
                .any(|c| &c.id == id && c.role == prev.role)
        {
            self.focus = Some(id.clone());
        }
        Ok(())
    }
}
