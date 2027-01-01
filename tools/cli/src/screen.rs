//! Unified semantic UI projection and permission policy shared by declarative
//! previews and real sandboxed script sessions.
use crate::{
    Diagnostic, MANIFEST,
    input::Template,
    package::{Display, SCRIPT_ENTRY},
    reference::Landing,
    samples,
};
use iris_api::{v2::Capability, validate_single_line};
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
    let mut requested = BTreeSet::new();
    let is_script = match wire["entry"].as_str() {
        None => false,
        Some(SCRIPT_ENTRY) => true,
        Some(_) => return Err(crate::package::preview_entry()),
    };
    if wire["network"].as_object().is_some_and(|obj| {
        obj.values()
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

fn ui_err(
    file: &str,
    field: &str,
    code: &'static str,
    reason: &'static str,
    hint: &'static str,
) -> Diagnostic {
    Diagnostic::new(file, field, code, reason, hint)
}

/// Unified semantic control gate enforcing non-empty accessible names and valid ARIA roles.
pub(crate) fn validate_control_descriptor(
    file: &str,
    control: &ControlDescriptor,
) -> Result<(), Diagnostic> {
    if control.id.trim().is_empty() || validate_single_line(&control.id, 128).is_err() {
        return Err(ui_err(
            file,
            "controls.id",
            "IRIS-UI-003",
            "control missing valid identifier",
            "Provide a distinct, single-line control ID within 128 bytes.",
        ));
    }
    if !matches!(
        control.role.as_str(),
        "button" | "text" | "toggle" | "range" | "command" | "viewer" | "preset"
    ) {
        return Err(ui_err(
            file,
            "controls.role",
            "IRIS-UI-003",
            "invalid semantic control role",
            "Use a supported semantic role such as button, text, toggle or range.",
        ));
    }
    if control.label.trim().is_empty() || validate_single_line(&control.label, 256).is_err() {
        return Err(ui_err(
            file,
            "button.label",
            "IRIS-UI-002",
            "missing or invalid accessible name",
            "Give every emitted control a non-empty single-line accessible label.",
        ));
    }
    if let Some(desc) = &control.description
        && validate_single_line(desc, 512).is_err()
    {
        return Err(ui_err(
            file,
            "controls.description",
            "IRIS-UI-002",
            "invalid control description",
            "Keep control descriptions single-line and free of control/bidi characters.",
        ));
    }
    if let ControlAction::Command(cmd) = &control.action
        && (cmd.trim().is_empty() || validate_single_line(cmd, 128).is_err())
    {
        return Err(ui_err(
            file,
            "button.command",
            "IRIS-UI-003",
            "invalid control command target",
            "Specify a valid command identifier.",
        ));
    }
    Ok(())
}

/// Validate a slice of script-emitted controls for unique IDs, semantic roles, and accessible names.
pub(crate) fn validate_control_set(
    file: &str,
    controls: &[ControlDescriptor],
) -> Result<(), Diagnostic> {
    let mut ids = BTreeSet::new();
    for control in controls {
        validate_control_descriptor(file, control)?;
        if !ids.insert(control.id.as_str()) {
            return Err(ui_err(
                file,
                "controls.id",
                "IRIS-UI-003",
                "duplicate control identifier in panel output",
                "Assign each emitted control a unique id.",
            ));
        }
    }
    Ok(())
}

fn validate_optional_title(file: &str, field: &str, title: Option<&str>) -> Result<(), Diagnostic> {
    if title.is_some_and(|t| validate_single_line(t, 256).is_err()) {
        return Err(ui_err(
            file,
            field,
            "IRIS-UI-002",
            "invalid output title",
            "Use a single-line title within 256 bytes free of control or bidi characters.",
        ));
    }
    Ok(())
}

/// Validate panel title, layout slots, and emitted controls.
pub(crate) fn validate_panel_output(file: &str, panel: &PanelOutput) -> Result<(), Diagnostic> {
    validate_optional_title(file, "panel.title", panel.title.as_deref())?;
    let mut slots = BTreeSet::new();
    for slot in &panel.layout {
        if slot.trim().is_empty()
            || validate_single_line(slot, 128).is_err()
            || !slots.insert(slot.as_str())
        {
            return Err(ui_err(
                file,
                "controls.layout",
                "IRIS-UI-003",
                "invalid or duplicate panel layout slot",
                "Use unique single-line slot identifiers within 128 bytes.",
            ));
        }
    }
    validate_control_set(file, &panel.controls)
}

/// Validate viewer title, blocks (forbidding NUL, non-whitespace controls, and bidi overrides),
/// and emitted controls.
pub(crate) fn validate_viewer_output(file: &str, viewer: &ViewerOutput) -> Result<(), Diagnostic> {
    validate_optional_title(file, "viewer.title", viewer.title.as_deref())?;
    for block in &viewer.blocks {
        if block.kind.trim().is_empty() || validate_single_line(&block.kind, 64).is_err() {
            return Err(ui_err(
                file,
                "viewer.blocks",
                "IRIS-UI-003",
                "invalid viewer block kind",
                "Use a non-empty single-line viewer block kind within 64 bytes.",
            ));
        }
        if block.text.chars().any(|c| {
            (c.is_control() && !matches!(c, '\n' | '\r' | '\t')) || iris_api::is_bidi_control(c)
        }) {
            return Err(ui_err(
                file,
                "viewer.blocks",
                "IRIS-UI-002",
                "disallowed control or bidi character in viewer text",
                "Remove NUL, control and bidirectional override characters from viewer output.",
            ));
        }
    }
    validate_control_set(file, &viewer.controls)
}

pub(crate) fn sanitize_text(value: &str) -> String {
    value
        .chars()
        .filter(|&c| !c.is_control() && !iris_api::is_bidi_control(c))
        .collect()
}

fn action_label(action: &ControlAction) -> Option<String> {
    match action {
        ControlAction::None => None,
        ControlAction::Command(cmd) => Some(format!("command:{cmd}")),
        ControlAction::Callback(id) => Some(format!("callback:{id}")),
    }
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
        self.controls.push(Control {
            id: sanitize_text(&desc.id),
            role: sanitize_text(&desc.role),
            label: sanitize_text(&desc.label),
            action: action_label(&desc.action),
            description: desc.description.as_deref().map(sanitize_text),
            disabled: desc.disabled,
        });
    }

    fn add_manifest_commands(&mut self, wire: &Value) {
        for command in wire["commands"].as_array().into_iter().flatten() {
            self.add(
                command["id"].as_str().unwrap_or_default(),
                "command",
                command["title"].as_str().unwrap_or_default(),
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
        let identity = wire["id"].as_str().unwrap_or_default();
        let perms = if kind == Template::Config {
            preview_permissions(wire)?
        } else {
            BTreeSet::new()
        };
        let mut screen = Self::empty(
            identity,
            wire["name"].as_str().unwrap_or(identity),
            perms,
            sample,
        );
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

    /// Build a Screen directly from real sandboxed script execution results.
    pub fn from_script(
        wire: &Value,
        permissions: BTreeSet<String>,
        panel: Option<&PanelOutput>,
        viewer: Option<&ViewerOutput>,
        sample: Landing,
    ) -> Self {
        let identity = wire["id"].as_str().unwrap_or_default();
        let title = panel
            .and_then(|p| p.title.as_deref())
            .or_else(|| viewer.and_then(|v| v.title.as_deref()))
            .or_else(|| wire["name"].as_str())
            .unwrap_or(identity);
        let mut screen = Self::empty(identity, title, permissions, sample);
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
                for desc in &panel.controls {
                    screen.add_descriptor(desc);
                }
            }
        } else if let Some(viewer) = viewer {
            for (idx, block) in viewer.blocks.iter().enumerate() {
                screen.add(&format!("block-{idx}"), "text", &block.text);
            }
            for desc in &viewer.controls {
                screen.add_descriptor(desc);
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
        if !self.permissions.is_subset(&last.permissions) {
            return Err(Diagnostic::new(
                MANIFEST,
                "permissions",
                "IRIS-PLUGIN-001",
                "the new revision requests additional permissions",
                "The previous preview is still active. Review the added permissions before starting a new session.",
            ));
        }
        if let Some(id) = &last.focus
            && let Some(previous) = last.controls.iter().find(|c| &c.id == id)
            && self
                .controls
                .iter()
                .any(|c| &c.id == id && c.role == previous.role)
        {
            self.focus = Some(id.clone());
        }
        Ok(())
    }
}
