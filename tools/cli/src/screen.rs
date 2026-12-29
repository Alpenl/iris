//! A non-interactive projection of approved declarations. No application data,
//! scripts, persistent state or side effects are needed for this preview.
use crate::{Diagnostic, MANIFEST, input::Template, package::Display, reference::Landing};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Serialize)]
pub struct Control {
    pub id: String,
    pub role: String,
    pub label: String,
}

#[derive(Debug, PartialEq, Serialize)]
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

/// Keep the archive's explanation and the live preview on the same policy.
pub(super) fn preview_permissions(wire: &Value) -> Result<BTreeSet<String>, Diagnostic> {
    let mut requested = BTreeSet::new();
    if !wire["entry"].is_null() {
        return Err(crate::package::preview_entry());
    }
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
    if let Some(permissions) = wire["permissions"].as_array() {
        for value in permissions.iter().filter_map(Value::as_str) {
            if !matches!(
                value,
                "read_state"
                    | "control_playback"
                    | "ui_theme"
                    | "ui_status"
                    | "ui_sidebar"
                    | "ui_modal"
                    | "ui_overlay"
            ) {
                return Err(blocked("permissions"));
            }
            requested.insert(value.into());
        }
    }
    Ok(requested)
}

fn text(value: &str) -> String {
    value
        .chars()
        .filter(|&c| !c.is_control() && !iris_api::is_bidi_control(c))
        .collect()
}

impl Screen {
    fn add(&mut self, id: &str, role: &str, label: &str) {
        self.controls.push(Control {
            id: text(id),
            role: text(role),
            label: text(label),
        });
    }

    fn binding(&self, key: &str) -> String {
        match key {
            "playback.position" => format!("{} s", self.sample_position_seconds),
            "playback.duration" => "180 s".into(),
            "playback.paused" => "Paused".into(),
            _ => format!("[{key}]"),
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
                .or_else(|| label["bind"].as_str().map(|key| self.binding(key)))
                .or_else(|| node["action"].as_str().map(str::to_owned))
                .unwrap_or_else(|| id.to_owned());
            self.add(id, role, &value);
        }
        if let Some(children) = node["children"].as_array() {
            for child in children {
                if role != "pages" || node["start"] == child["id"] {
                    self.view(child, display);
                }
            }
        }
    }

    fn panel(&mut self, wire: &Value) {
        self.title = "Controls".into();
        if let Some(layout) = wire["layout"].as_array() {
            for item in layout.iter().filter_map(Value::as_str) {
                match item {
                    "restore" => self.add(item, "button", "Restore"),
                    "close" => self.add(item, "button", "Close"),
                    _ => {
                        self.focus = Some(item.into());
                        self.add(
                            item,
                            "button",
                            wire["button"]["label"].as_str().unwrap_or_default(),
                        );
                    }
                }
            }
        }
    }

    pub fn build(
        kind: Template,
        wire: &Value,
        display: &Display,
        sample: Landing,
    ) -> Result<Self, Diagnostic> {
        let identity = wire["id"].as_str().unwrap_or_default();
        let mut screen = Self {
            identity: identity.into(),
            title: text(wire["name"].as_str().unwrap_or(identity)),
            focus: None,
            controls: Vec::new(),
            permissions: BTreeSet::new(),
            sample_window: sample.window,
            sample_position_seconds: sample.seconds,
            sample_seek_target_seconds: None,
        };
        if wire["layout"].is_array() {
            screen.panel(wire);
        } else if kind == Template::Config {
            screen.permissions = preview_permissions(wire)?;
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
        } else {
            if let Some(commands) = wire["contributes"]["commands"].as_array() {
                for command in commands.iter().filter_map(Value::as_str) {
                    screen.add(command, "command", command);
                }
            }
            if let Some(viewers) = wire["contributes"]["viewers"].as_array() {
                for viewer in viewers {
                    let id = viewer["id"].as_str().unwrap_or_default();
                    screen.add(id, "viewer", id);
                }
            }
        }
        if let Some(commands) = wire["commands"].as_array() {
            for command in commands {
                screen.add(
                    command["id"].as_str().unwrap_or_default(),
                    "command",
                    command["title"].as_str().unwrap_or_default(),
                );
            }
        }
        if screen.focus.is_none() {
            screen.focus = screen
                .controls
                .iter()
                .find(|c| {
                    !c.id.is_empty()
                        && matches!(c.role.as_str(), "command" | "button" | "range" | "viewer")
                })
                .map(|c| c.id.clone());
        }
        Ok(screen)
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
