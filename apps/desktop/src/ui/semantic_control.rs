//! Unified semantic control descriptor validator, live host dispatch gate, and
//! GPUI control renderer shared by declarative workspace configs
//! (`workbench`/`preset`) and verified scripted plugin contributions
//! (`commands`/`dock_panels`/`sidebar`/`toolbar`/`modal`).
//!
//! All surfaces pass identical accessible-name validation, ARIA roles, focus
//! handles, keyboard activation (`Enter`/`Space`), permission refusal, and
//! window-close / unmount / revocation staleness checks.
use crate::ui::kit::{Appearance, Colors, ThemeTokens, command_button};
use gpui::{Context, Div, FocusHandle, Role, SharedString, Stateful, Window, div, prelude::*, px};
use iris_base::text::has_control_or_bidi;
use iris_plugin_host::{Capability, script::ControlDescriptor as ScriptControlDescriptor};

const MAX_ID_CHARS: usize = 80;
const MAX_LABEL_CHARS: usize = 120;
const MAX_TEXT_CHARS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlSource {
    Declarative,
    Scripted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ControlKind {
    #[default]
    Button,
    Toggle,
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlError {
    MissingId,
    InvalidId,
    MissingLabel,
    InvalidLabel,
    LabelTooLong,
    InvalidRole,
    DuplicateId,
    PermissionDenied,
    StaleWindow,
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SemanticControlDescriptor {
    pub id: String,
    pub label: String,
    pub source: ControlSource,
    pub capability: Option<Capability>,
    pub window_id: u64,
    pub mount_generation: u64,
    pub kind: ControlKind,
    pub description: Option<String>,
    pub value: Option<String>,
    pub disabled: bool,
}

impl SemanticControlDescriptor {
    pub(crate) fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        source: ControlSource,
        capability: Option<Capability>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            source,
            capability,
            window_id: 0,
            mount_generation: 0,
            kind: ControlKind::Button,
            description: None,
            value: None,
            disabled: false,
        }
    }

    pub(crate) fn from_script_control(
        control: &ScriptControlDescriptor,
        capability: Option<Capability>,
    ) -> Result<Self, ControlError> {
        let kind = match control.role.as_str() {
            "button" => ControlKind::Button,
            "toggle" => ControlKind::Toggle,
            "text" => ControlKind::Text,
            _ => return Err(ControlError::InvalidRole),
        };
        let label = if !control.label.trim().is_empty() {
            control.label.clone()
        } else if kind == ControlKind::Text {
            control.value.clone().unwrap_or_default()
        } else {
            control.label.clone()
        };
        let descriptor = Self {
            id: control.id.clone(),
            label,
            source: ControlSource::Scripted,
            capability,
            window_id: 0,
            mount_generation: 0,
            kind,
            description: control.description.clone(),
            value: control.value.clone(),
            disabled: control.disabled,
        };
        validate_semantic_control(&descriptor)?;
        Ok(descriptor)
    }

    pub(crate) fn mounted(mut self, window_id: u64, mount_generation: u64) -> Self {
        self.window_id = window_id;
        self.mount_generation = mount_generation;
        self
    }

    pub(crate) fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    #[cfg(test)]
    pub(crate) fn with_kind(mut self, kind: ControlKind) -> Self {
        self.kind = kind;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn is_interactive(&self) -> bool {
        !matches!(self.kind, ControlKind::Text)
    }

    pub(crate) fn role(&self) -> Role {
        match self.kind {
            ControlKind::Button | ControlKind::Toggle => Role::Button,
            ControlKind::Text => Role::Status,
        }
    }
}

fn validate_optional_text(text: Option<&str>) -> Result<(), ControlError> {
    let Some(raw) = text else {
        return Ok(());
    };
    if raw.chars().count() > MAX_TEXT_CHARS {
        return Err(ControlError::LabelTooLong);
    }
    if has_control_or_bidi(raw) || raw.contains(['\r', '\n', '\u{2028}', '\u{2029}']) {
        return Err(ControlError::InvalidLabel);
    }
    Ok(())
}

/// Validate one declarative or scripted semantic control descriptor.
pub(crate) fn validate_semantic_control(
    descriptor: &SemanticControlDescriptor,
) -> Result<(), ControlError> {
    let id = descriptor.id.trim();
    if id.is_empty() {
        return Err(ControlError::MissingId);
    }
    if id.len() != descriptor.id.len()
        || id.chars().count() > MAX_ID_CHARS
        || has_control_or_bidi(id)
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(ControlError::InvalidId);
    }
    let label = descriptor.label.trim();
    if label.is_empty() {
        return Err(ControlError::MissingLabel);
    }
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(ControlError::LabelTooLong);
    }
    if has_control_or_bidi(label) || label.contains(['\r', '\n', '\u{2028}', '\u{2029}']) {
        return Err(ControlError::InvalidLabel);
    }
    validate_optional_text(descriptor.description.as_deref())?;
    validate_optional_text(descriptor.value.as_deref())?;
    Ok(())
}

/// Live host-owned dispatch gate enforcing identical validation, ARIA role,
/// permission refusal, and window-close / unmount / revocation stale-callback
/// invalidation across declarative config and verified scripted controls.
#[derive(Clone, Debug)]
pub(crate) struct SemanticControlSet {
    window_id: u64,
    mount_generation: u64,
    open: bool,
    controls: Vec<SemanticControlDescriptor>,
}

impl SemanticControlSet {
    pub(crate) fn mount(
        window_id: u64,
        mount_generation: u64,
        controls: Vec<SemanticControlDescriptor>,
    ) -> Result<Self, ControlError> {
        if window_id == 0 || mount_generation == 0 {
            return Err(ControlError::StaleWindow);
        }
        let mut mounted = Vec::with_capacity(controls.len());
        for control in controls {
            validate_semantic_control(&control)?;
            if mounted
                .iter()
                .any(|existing: &SemanticControlDescriptor| existing.id == control.id)
            {
                return Err(ControlError::DuplicateId);
            }
            mounted.push(control.mounted(window_id, mount_generation));
        }
        Ok(Self {
            window_id,
            mount_generation,
            open: true,
            controls: mounted,
        })
    }

    pub(crate) fn window_id(&self) -> u64 {
        self.window_id
    }

    pub(crate) fn mount_generation(&self) -> u64 {
        self.mount_generation
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn close_window(&mut self) {
        self.open = false;
    }

    pub(crate) fn controls(&self) -> &[SemanticControlDescriptor] {
        &self.controls
    }

    pub(crate) fn get(&self, control_id: &str) -> Option<&SemanticControlDescriptor> {
        self.controls.iter().find(|c| c.id == control_id)
    }

    pub(crate) fn dispatch(
        &self,
        callback_window: u64,
        callback_generation: u64,
        control_id: &str,
        granted: &[Capability],
    ) -> Result<&SemanticControlDescriptor, ControlError> {
        if !self.open
            || callback_window != self.window_id
            || callback_generation != self.mount_generation
        {
            return Err(ControlError::StaleWindow);
        }
        let control = self
            .controls
            .iter()
            .find(|c| c.id == control_id)
            .ok_or(ControlError::MissingId)?;
        if control.disabled || !control.is_interactive() {
            return Err(ControlError::Disabled);
        }
        if let Some(cap) = control.capability
            && !granted.contains(&cap)
        {
            return Err(ControlError::PermissionDenied);
        }
        Ok(control)
    }
}

/// Render an interactive declarative or scripted semantic control through the
/// single host `command_button` path (identical ARIA role, accessible name,
/// focus handle, keyboard `Enter`/`Space` activation, and UIA/AX Click).
pub(crate) fn render_semantic_button<T: 'static>(
    descriptor: &SemanticControlDescriptor,
    accessibility_id: impl Into<SharedString>,
    visible_label: impl Into<SharedString>,
    focus: &FocusHandle,
    colors: Colors,
    cx: &Context<T>,
    invoke: impl Fn(&mut T, &mut Window, &mut Context<T>) + Clone + 'static,
) -> Stateful<Div> {
    let t = ThemeTokens::from_appearance(Appearance::default().with_palette(colors));
    let accessibility_id = accessibility_id.into();
    let visible_label = visible_label.into();
    let aria_label: SharedString = descriptor.label.clone().into();
    let description = descriptor.description.clone();
    let toggle_value = (descriptor.kind == ControlKind::Toggle)
        .then(|| descriptor.value.as_deref() == Some("true"));
    let active_toggle = toggle_value == Some(true);

    let button = if descriptor.disabled || !descriptor.is_interactive() {
        div()
            .id(focus)
            .accessibility_id(accessibility_id)
            .role(descriptor.role())
            .aria_label(aria_label)
            .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_h(t.control_h_sm)
            .px(px(10.))
            .py(px(3.))
            .rounded(t.r_sm)
            .bg(t.bg)
            .border_1()
            .border_color(t.line)
            .cursor_default()
            .opacity(0.6)
            .text_size(t.text_sm)
            .text_color(t.text_dim)
    } else {
        let rest_bg = if active_toggle { t.selected } else { t.surface };
        let rest_border = if active_toggle {
            t.accent
        } else {
            t.line_strong
        };
        let rest_fg = if active_toggle { t.text } else { t.text_muted };
        command_button(accessibility_id, aria_label, focus, cx, invoke)
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_h(t.control_h_sm)
            .px(px(10.))
            .py(px(3.))
            .rounded(t.r_sm)
            .cursor_pointer()
            .bg(rest_bg)
            .border_1()
            .border_color(rest_border)
            .text_size(t.text_sm)
            .text_color(rest_fg)
            .hover(move |s| s.bg(t.hover).border_color(t.accent).text_color(t.text))
            .active(move |s| s.bg(t.selected).text_color(t.text))
            .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
    };

    button
        .when_some(description, |v, desc| v.aria_description(desc))
        .when_some(toggle_value, |v, on| {
            let dot = if on { t.accent } else { t.text_faint };
            v.aria_toggled(on.into())
                .child(div().flex_none().size(px(6.)).rounded(t.r_pill).bg(dot))
        })
        .child(visible_label)
}

/// Render a non-interactive read-only status/text descriptor through the
/// unified semantic control path.
pub(crate) fn render_semantic_text(
    descriptor: &SemanticControlDescriptor,
    accessibility_id: impl Into<SharedString>,
    colors: Colors,
) -> Stateful<Div> {
    let t = ThemeTokens::from_appearance(Appearance::default().with_palette(colors));
    let accessibility_id = accessibility_id.into();
    let text: SharedString = descriptor.label.clone().into();
    div()
        .id(accessibility_id.clone())
        .accessibility_id(accessibility_id)
        .role(descriptor.role())
        .aria_label(text.clone())
        .when_some(descriptor.description.clone(), |v, desc| {
            v.aria_description(desc)
        })
        .px(px(8.))
        .py(px(4.))
        .rounded(t.r_sm)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
        .text_size(t.text_sm)
        .text_color(t.text_muted)
        .child(text)
}
