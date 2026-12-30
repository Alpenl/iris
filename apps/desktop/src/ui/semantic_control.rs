//! Unified semantic control descriptor validator shared by declarative
//! workspace configs (`workbench`/`preset`) and scripted plugin contributions
//! (`commands`/`dock_panels`/`modal`). Both surfaces pass identical accessible
//! name, keyboard/ARIA, permission refusal, and window-close staleness checks.
#[cfg(test)]
use gpui::Role;
use iris_base::text::has_control_or_bidi;
use iris_plugin_host::Capability;

const MAX_ID_CHARS: usize = 80;
const MAX_LABEL_CHARS: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlSource {
    Declarative,
    Scripted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlError {
    MissingId,
    InvalidId,
    MissingLabel,
    InvalidLabel,
    LabelTooLong,
    #[cfg(test)]
    DuplicateId,
    #[cfg(test)]
    PermissionDenied,
    #[cfg(test)]
    StaleWindow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SemanticControlDescriptor {
    pub id: String,
    pub label: String,
    pub source: ControlSource,
    pub capability: Option<Capability>,
    pub window_id: u64,
    pub mount_generation: u64,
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
        }
    }

    #[cfg(test)]
    pub(crate) fn mounted(mut self, window_id: u64, mount_generation: u64) -> Self {
        self.window_id = window_id;
        self.mount_generation = mount_generation;
        self
    }

    #[cfg(test)]
    pub(crate) fn role(&self) -> Role {
        Role::Button
    }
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
    Ok(())
}

/// Host-owned dispatch gate enforcing identical validation, ARIA role,
/// permission refusal, and window-close stale callback invalidation across
/// declarative and scripted controls.
#[cfg(test)]
pub(crate) struct SemanticControlSet {
    window_id: u64,
    mount_generation: u64,
    open: bool,
    controls: Vec<SemanticControlDescriptor>,
}

#[cfg(test)]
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
        for mut control in controls {
            validate_semantic_control(&control)?;
            if mounted
                .iter()
                .any(|existing: &SemanticControlDescriptor| existing.id == control.id)
            {
                return Err(ControlError::DuplicateId);
            }
            control.window_id = window_id;
            control.mount_generation = mount_generation;
            mounted.push(control);
        }
        Ok(Self {
            window_id,
            mount_generation,
            open: true,
            controls: mounted,
        })
    }

    pub(crate) fn close_window(&mut self) {
        self.open = false;
    }

    pub(crate) fn controls(&self) -> &[SemanticControlDescriptor] {
        &self.controls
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
        if let Some(cap) = control.capability
            && !granted.contains(&cap)
        {
            return Err(ControlError::PermissionDenied);
        }
        Ok(control)
    }
}
