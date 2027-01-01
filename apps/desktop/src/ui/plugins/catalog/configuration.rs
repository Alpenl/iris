//! Approval belongs to the exact selection and host state shown in the
//! confirmation. Merely registering a loose manifest never enables it.
use super::{PluginCenter, Registration, Snapshot};
use crate::ui::{kit::Colors, workspaces::Plan};
use iris_plugin_host::{ProfileMode, grants::Scope, session::Configuration};
use std::time::Instant;

const CHANGED: &str = "插件、权限或窗口设置已变化，请重新确认。";
const UNVERIFIED: &str = "缺少可信安装记录，无法启用。";

impl PluginCenter {
    #[inline]
    pub(super) fn configured_with_state(
        &self,
        owner: &Registration,
        registered: bool,
        authorized: bool,
    ) -> bool {
        #[cfg(any(test, feature = "devtools"))]
        if let Some(examples) = &self.examples {
            return examples.reader == *owner || examples.slate == *owner;
        }
        let _ = owner;
        registered && authorized
    }

    pub(super) fn configured(&self, owner: &Registration) -> bool {
        #[cfg(any(test, feature = "devtools"))]
        if let Some(examples) = &self.examples {
            return examples.reader == *owner || examples.slate == *owner;
        }
        self.installed.registered(owner) && self.installed.authorized(owner)
    }

    pub(super) fn is_example_center(&self) -> bool {
        #[cfg(any(test, feature = "devtools"))]
        {
            self.examples.is_some()
        }
        #[cfg(not(any(test, feature = "devtools")))]
        {
            false
        }
    }

    pub(in crate::ui::plugins) fn matches_profile(&self, scope: Option<(u64, u64)>) -> bool {
        self.mode == ProfileMode::Normal
            && (self.is_example_center()
                || (scope.is_some_and(|(id, session)| id != 0 && session != 0)
                    && self.installed.scope() == scope))
    }

    pub(in crate::ui::plugins) fn proposal(
        &self,
        snapshot: &Snapshot,
        base: Colors,
        swatch: Option<&Registration>,
    ) -> Result<Plan, &'static str> {
        if snapshot.directory.is_some() || !self.current(ProfileMode::Normal, snapshot) {
            return Err(CHANGED);
        }
        let owner = snapshot
            .current()
            .and_then(|item| item.owner.registration())
            .filter(|owner| self.configured(owner))
            .ok_or(UNVERIFIED)?;
        if let Some(expected) = swatch {
            if owner != expected {
                return Err(CHANGED);
            }
            return Plan::theme(&self.index, owner, base);
        }
        let view = self.installed.surface(owner);
        #[cfg(any(test, feature = "devtools"))]
        let view = self
            .examples
            .as_ref()
            .filter(|e| e.reader == *owner)
            .map(|e| &e.view)
            .or(view);
        Plan::review(&self.index, owner, view, base)
    }

    pub(in crate::ui::plugins) fn activate(
        &mut self,
        snapshot: &Snapshot,
        shown: &Plan,
        base: Colors,
        profile: Option<(u64, u64)>,
        consent: bool,
    ) -> Result<(Configuration, Option<Instant>), &'static str> {
        let fresh = self.proposal(snapshot, base, shown.theme_only.then_some(&shown.owner))?;
        if fresh != *shown || !self.matches_profile(profile) {
            return Err(CHANGED);
        }
        // Each window activation has its own host scope, even when the same
        // contribution is opened twice. Static configurations receive no media.
        let view = self.next_view.checked_add(1).ok_or(CHANGED)?;
        let scope = Scope::normal(profile.map_or(0, |(id, _)| id), view, view, 0);
        let (session, binding, deadline) = fresh.accept(&self.index, scope, consent)?;
        self.edit(|_, sessions| sessions.push(session))
            .ok_or(CHANGED)?;
        self.next_view = view;
        Ok((binding, deadline))
    }

    pub(in crate::ui::plugins) fn live_configuration(&self, binding: &Configuration) -> bool {
        self.configured(binding.registration())
            && self
                .sessions
                .iter()
                .any(|session| binding.current(&self.index, session))
    }

    pub(in crate::ui::plugins) fn release(&mut self, binding: &Configuration) -> bool {
        if !self
            .sessions
            .iter()
            .any(|session| binding.belongs_to(session))
        {
            return false;
        }
        self.edit(|_, sessions| sessions.retain(|session| !binding.belongs_to(session)))
            .is_some()
    }
}

#[cfg(any(test, feature = "devtools"))]
pub(super) struct Examples {
    reader: Registration,
    slate: Registration,
    view: crate::ui::workspaces::Surface,
}

#[cfg(any(test, feature = "devtools"))]
impl PluginCenter {
    /// Two fixed repository examples only. No file picker, package path,
    /// installation credentials or user profile contents enter this center.
    pub(in crate::ui::plugins) fn examples() -> Result<Self, &'static str> {
        use crate::ui::workspaces::Surface;
        use iris_plugin_host::{WorkbenchValidationContext, WorkbenchViewDoc};

        const READER: &[u8] =
            include_bytes!("../../../../../../examples/plugins/reading-layout/plugin.json");
        const PRIMARY: &[u8] =
            include_bytes!("../../../../../../examples/plugins/reading-layout/assets/main.json");
        const SLATE: &[u8] =
            include_bytes!("../../../../../../examples/plugins/slate-minimal/plugin.json");
        const INVALID: &str = "内置工作区示例无法通过静态校验。";

        let mut center = Self::with_trust(ProfileMode::Normal, Default::default());
        let reader = center.index.register(READER).map_err(|_| INVALID)?;
        let slate = center.index.register(SLATE).map_err(|_| INVALID)?;
        if center.index.declarations().any(|(_, m)| m.entry.is_some()) {
            return Err(INVALID);
        }
        let manifest = center.index.get(&reader).ok_or(INVALID)?;
        let workspace = manifest.workbench.as_ref().ok_or(INVALID)?;
        if workspace.view != "assets/main.json" || !workspace.auxiliary.is_empty() {
            return Err(INVALID);
        }
        let doc: WorkbenchViewDoc =
            iris_base::bounded_json::decode_exact(PRIMARY, PRIMARY.len()).map_err(|_| INVALID)?;
        let context = WorkbenchValidationContext {
            available_assets: Some([workspace.view.clone()].into()),
            default_locale_keys: Some(Default::default()),
            ..Default::default()
        };
        let scope = doc
            .validate_for_api(&workspace.view, &context, manifest.api_version.as_deref())
            .map_err(|_| INVALID)?;
        if scope.has_content_panel && !manifest.has_content_api() {
            return Err(INVALID);
        }
        let view = Surface::read(&doc).ok_or(INVALID)?;
        center.examples = Some(Examples {
            reader,
            slate,
            view,
        });
        Ok(center)
    }
}

#[cfg(test)]
mod tests;
