//! One removable workspace per window. Host presets select native controls.
//! Installed contributions keep their own exact configuration authorization.
mod plan;
mod presentation;
mod presets;
pub(super) use plan::{Plan, Surface};
pub(super) use presets::Reference as PresetReference;

use super::{
    Desktop,
    kit::{Appearance, Colors},
    semantic_control::{
        ControlError, ControlSource, SemanticControlDescriptor, SemanticControlSet,
    },
};
use gpui::{Context, EntityId, FocusHandle, ScrollHandle, Subscription, Task, Window};
use iris_app::Phase;
use iris_plugin_host::session::Configuration;
use std::{cell::Cell, rc::Rc, time::Instant};

struct Installed {
    binding: Configuration,
    skipped: bool,
    until: Option<Instant>,
    _changes: Subscription,
    _expiry: Option<Task<()>>,
}

enum Origin {
    Installed(Installed),
    Host(presets::Mounted),
}

#[derive(Clone, Copy)]
pub(super) enum ThemeOverride {
    Builtin(&'static str, Colors),
    Custom(Colors),
}

impl ThemeOverride {
    pub(super) fn apply(self, base: Appearance) -> Appearance {
        match self {
            Self::Builtin(id, colors) => base
                .with_theme(id)
                .unwrap_or_else(|| base.with_palette(colors)),
            Self::Custom(colors) => base.with_palette(colors),
        }
    }
}

struct Active {
    origin: Origin,
    surface: Option<Surface>,
    theme: Option<ThemeOverride>,
    mount: Rc<()>,
    control_set: SemanticControlSet,
    handles: Vec<FocusHandle>,
    scroll: ScrollHandle,
    focused: Cell<Option<usize>>,
}

impl Active {
    fn build_control_set(
        window_id: u64,
        mount_generation: u64,
        origin: &Origin,
        surface: Option<&Surface>,
        appearance: Appearance,
    ) -> Result<SemanticControlSet, ControlError> {
        let mut descriptors = Vec::new();
        descriptors.push(SemanticControlDescriptor::new(
            "workspace-restore",
            appearance.label("恢复此窗口原有设置", "Restore this window"),
            ControlSource::Declarative,
            None,
        ));
        if let Some(surface) = surface {
            for &command in &surface.commands {
                descriptors.push(SemanticControlDescriptor::new(
                    format!("workspace-{}", command.id()),
                    appearance.label(command.zh(), command.en()),
                    ControlSource::Declarative,
                    None,
                ));
            }
        }
        if let Origin::Host(host) = origin {
            descriptors.extend(host.control_descriptors(appearance));
        }
        SemanticControlSet::mount(window_id, mount_generation, descriptors)
    }

    fn new(
        origin: Origin,
        surface: Option<Surface>,
        theme: Option<ThemeOverride>,
        mount: Rc<()>,
        mount_scope: (u64, u64),
        appearance: Appearance,
        cx: &Context<Desktop>,
    ) -> Result<Self, ControlError> {
        let control_set = Self::build_control_set(
            mount_scope.0,
            mount_scope.1,
            &origin,
            surface.as_ref(),
            appearance,
        )?;
        let mut active = Self {
            origin,
            surface,
            theme,
            mount,
            control_set,
            handles: Vec::new(),
            scroll: ScrollHandle::new(),
            focused: Cell::new(None),
        };
        active.bind_handles(cx);
        Ok(active)
    }

    fn bind_handles(&mut self, cx: &Context<Desktop>) {
        self.focused.set(None);
        let commands = self.surface.as_ref().map_or(0, |s| s.commands.len());
        let extra = match &self.origin {
            Origin::Host(host) => host.control_count(),
            Origin::Installed(_) => 0,
        };
        self.handles = (0..=commands + extra)
            .map(|i| cx.focus_handle().tab_index(50 + i as isize).tab_stop(true))
            .collect();
    }

    fn rebind_controls(
        &mut self,
        window_id: u64,
        mount_generation: u64,
        appearance: Appearance,
        cx: &Context<Desktop>,
    ) -> Result<(), ControlError> {
        self.control_set.close_window();
        self.control_set = Self::build_control_set(
            window_id,
            mount_generation,
            &self.origin,
            self.surface.as_ref(),
            appearance,
        )?;
        self.bind_handles(cx);
        Ok(())
    }

    fn current(&self, view: &Desktop, cx: &Context<Desktop>) -> bool {
        view.workspace.window == cx.entity_id()
            && match &self.origin {
                Origin::Host(host) => host.current(view),
                Origin::Installed(plugin) => {
                    plugin
                        .until
                        .is_none_or(|deadline| Instant::now() < deadline)
                        && view.configuration_current(&plugin.binding, cx)
                }
            }
    }
}

pub(super) struct Workspace {
    window: EntityId,
    generation: u64,
    active: Option<Active>,
    personal: Option<presets::Saved>,
    restore: Option<bool>,
    wait: Option<Subscription>,
}

impl Workspace {
    pub(super) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            window: cx.entity_id(),
            generation: 0,
            active: None,
            personal: None,
            restore: None,
            wait: None,
        }
    }

    fn next_generation(&mut self) -> u64 {
        self.generation = self.generation.saturating_add(1).max(1);
        self.generation
    }

    fn window_id(&self) -> u64 {
        self.window.as_u64().max(1)
    }

    pub(super) fn active(&self) -> bool {
        self.active.is_some()
    }

    /// Enter at Restore. When already inside, the focused child represents
    /// this region so reverse traversal leaves it in a single step.
    pub(super) fn region(&self, window: &Window) -> Option<&FocusHandle> {
        let active = self.active.as_ref()?;
        active
            .handles
            .iter()
            .find(|h| h.is_focused(window))
            .or_else(|| active.handles.first())
    }
}

impl Desktop {
    /// The picture is always on black, so a light theme hands it dark controls.
    pub(super) fn stage_appearance(&self, cx: &Context<Self>) -> Appearance {
        let a = self.workspace_appearance(cx);
        if a.tokens().is_dark() {
            a
        } else {
            a.with_theme("graphite").unwrap_or(a)
        }
    }

    pub(super) fn workspace_appearance(&self, cx: &Context<Self>) -> Appearance {
        if let Some(theme) = self
            .workspace
            .active
            .as_ref()
            .filter(|active| active.current(self, cx))
            .and_then(|active| active.theme)
        {
            return theme.apply(self.appearance);
        }
        self.appearance
    }

    pub(super) fn selected_plugin_theme(
        &self,
        cx: &gpui::App,
    ) -> Option<&iris_plugin_host::manifest::Registration> {
        let active = self.workspace.active.as_ref()?;
        let Origin::Installed(plugin) = &active.origin else {
            return None;
        };
        (matches!(active.theme, Some(ThemeOverride::Custom(_)))
            && self.configuration_current(&plugin.binding, cx))
        .then(|| plugin.binding.registration())
    }

    fn show_workspace(&mut self, active: Active, window: &mut Window, cx: &mut Context<Self>) {
        if !self.modal_open() && !self.choosing {
            window.focus(&active.handles[0], cx);
        }
        self.workspace.active = Some(active);
        cx.notify();
    }

    pub(super) fn mount_workspace(
        &mut self,
        plan: Plan,
        binding: Configuration,
        until: Option<Instant>,
        changes: Subscription,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.window != cx.entity_id() || !self.configuration_current(&binding, cx) {
            self.remove_configuration(&binding, cx);
            return;
        }
        // A directory-only preset must have an effect after restoring the
        // previous overlay. Reject it before tearing down a usable workspace.
        let baseline = self
            .workspace
            .restore
            .unwrap_or_else(|| self.directory_open());
        if plan.colors.is_none()
            && plan.surface.is_none()
            && (plan.directory.is_none_or(|open| open == baseline) || !self.directory_can_set())
        {
            self.remove_configuration(&binding, cx);
            self.message = Some("目录正忙或预设没有可应用的更改，已保留当前工作区。");
            cx.notify();
            return;
        }
        self.restore_workspace(window, cx);
        let mut applied_directory = false;
        if let Some(target) = plan.directory
            && target != self.directory_open()
        {
            let prior = self.directory_open();
            applied_directory = self.set_directory_open(target, window, cx);
            if applied_directory {
                self.workspace.restore = Some(prior);
            } else {
                self.message = Some("目录正忙，已保留当前目录和胶片条状态。");
            }
        }
        if plan.colors.is_none() && plan.surface.is_none() && !applied_directory {
            self.remove_configuration(&binding, cx);
            self.message = Some("预设没有可应用的更改。");
            cx.notify();
            return;
        }
        let mount = Rc::new(());
        let timer = until.map(|until| {
            let expected = mount.clone();
            let alarm = cx
                .background_executor()
                .timer(until.saturating_duration_since(Instant::now()));
            cx.spawn_in(window, async move |view, cx| {
                alarm.await;
                let _ = view.update_in(cx, |view, window, cx| {
                    if view
                        .workspace
                        .active
                        .as_ref()
                        .is_some_and(|a| Rc::ptr_eq(&a.mount, &expected))
                    {
                        view.restore_workspace(window, cx);
                        view.message = Some("主题授权已到期，已恢复本窗口的原有设置。");
                        cx.notify();
                    }
                });
            })
        });
        let plugin = Installed {
            binding: binding.clone(),
            skipped: plan.skipped,
            until,
            _changes: changes,
            _expiry: timer,
        };
        let window_id = self.workspace.window_id();
        let generation = self.workspace.next_generation();
        let theme = match (plan.theme_id, plan.colors) {
            (Some(id), Some(colors)) => Some(ThemeOverride::Builtin(id, colors)),
            (None, Some(colors)) => Some(ThemeOverride::Custom(colors)),
            _ => None,
        };
        let appearance = theme.map_or(self.appearance, |theme| theme.apply(self.appearance));
        let Ok(active) = Active::new(
            Origin::Installed(plugin),
            plan.surface,
            theme,
            mount,
            (window_id, generation),
            appearance,
            cx,
        ) else {
            self.remove_configuration(&binding, cx);
            self.restore_directory(window, cx);
            self.message = Some("工作区控件校验失败，已保留当前工作区。");
            cx.notify();
            return;
        };
        self.show_workspace(active, window, cx);
    }

    pub(super) fn check_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .workspace
            .active
            .as_ref()
            .is_some_and(|a| !a.current(self, cx))
        {
            self.restore_workspace(window, cx);
            self.message = Some(self.appearance.label(
                "预设、安装或授权已变化。已恢复本窗口的原有设置，重新启用前请核对。",
                "The preset, installation or permission changed. This window was restored. Review before enabling again.",
            ));
            cx.notify();
        }
    }

    pub(super) fn release_workspace(&mut self, cx: &mut Context<Self>) {
        if let Some(mut active) = self.workspace.active.take() {
            active.control_set.close_window();
            if let Origin::Installed(plugin) = active.origin {
                self.remove_configuration(&plugin.binding, cx);
            }
        }
        self.workspace.wait = None;
    }

    pub(super) fn restore_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self
            .workspace
            .active
            .as_ref()
            .is_some_and(|active| active.handles.iter().any(|h| h.is_focused(window)));
        self.release_workspace(cx);
        if focused {
            window.focus(&self.focus, cx);
        }
        self.restore_directory(window, cx);
        cx.notify();
    }

    fn restore_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prior) = self.workspace.restore else {
            return;
        };
        if self.player.phase() != Phase::Closed
            && self.directory_open() != prior
            && !self.directory_can_set()
        {
            if self.workspace.wait.is_none() {
                // Wait for an actual UI update. Do not poll or steal focus
                // from a different dialog when another window revokes access.
                let entity = cx.entity();
                self.workspace.wait =
                    Some(cx.observe_in(&entity, window, |view, _, window, cx| {
                        view.restore_directory(window, cx);
                    }));
            }
            return;
        }
        self.workspace.restore = None;
        self.workspace.wait = None;
        if self.directory_open() != prior && self.directory_can_set() {
            self.set_directory_open(prior, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::semantic_control::ControlError;
    use gpui::Role;
    use iris_app::shortcuts::Command;

    #[test]
    fn workspace_declarative_controls_mount_and_invalidate_through_live_semantic_control_set() {
        let surface = Surface {
            player_page: None,
            commands: vec![Command::TogglePause, Command::ToggleMute],
            left: false,
            content: false,
            position: None,
            duration: None,
            tools: false,
            gap: 6.,
        };
        let mut set = Active::build_control_set(
            42,
            1,
            &Origin::Installed(Installed {
                binding: {
                    let mut index = iris_plugin_host::manifest::ManifestIndex::default();
                    let owner = index
                        .register(include_bytes!(
                            "../../../../examples/plugins/slate-minimal/plugin.json"
                        ))
                        .unwrap();
                    let scope = iris_plugin_host::grants::Scope::normal(1, 42, 1, 0);
                    let session = iris_plugin_host::session::Session::enabled(owner, scope);
                    session.configuration(&index, None).unwrap()
                },
                skipped: false,
                until: None,
                _changes: gpui::Subscription::new(|| {}),
                _expiry: None,
            }),
            Some(&surface),
            Appearance::default(),
        )
        .unwrap();

        assert_eq!(set.controls().len(), 3);
        for id in [
            "workspace-restore",
            "workspace-toggle_pause",
            "workspace-toggle_mute",
        ] {
            let desc = set.get(id).expect("mounted workspace control");
            assert_eq!(desc.role(), Role::Button);
            assert!(!desc.label.trim().is_empty());
            assert!(set.dispatch(42, 1, id, &[]).is_ok());
            assert_eq!(
                set.dispatch(43, 1, id, &[]).err(),
                Some(ControlError::StaleWindow)
            );
            assert_eq!(
                set.dispatch(42, 2, id, &[]).err(),
                Some(ControlError::StaleWindow)
            );
        }

        // Unmounting / closing window immediately rejects all retained callbacks
        set.close_window();
        for id in [
            "workspace-restore",
            "workspace-toggle_pause",
            "workspace-toggle_mute",
        ] {
            assert_eq!(
                set.dispatch(42, 1, id, &[]).err(),
                Some(ControlError::StaleWindow)
            );
        }
    }
}
