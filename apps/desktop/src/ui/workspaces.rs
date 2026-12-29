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

struct Active {
    origin: Origin,
    surface: Option<Surface>,
    colors: Option<Colors>,
    mount: Rc<()>,
    handles: Vec<FocusHandle>,
    scroll: ScrollHandle,
    focused: Cell<Option<usize>>,
}

impl Active {
    fn new(
        origin: Origin,
        surface: Option<Surface>,
        colors: Option<Colors>,
        mount: Rc<()>,
        cx: &Context<Desktop>,
    ) -> Self {
        let mut active = Self {
            origin,
            surface,
            colors,
            mount,
            handles: Vec::new(),
            scroll: ScrollHandle::new(),
            focused: Cell::new(None),
        };
        active.bind_controls(cx);
        active
    }

    fn bind_controls(&mut self, cx: &Context<Desktop>) {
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
    active: Option<Active>,
    personal: Option<presets::Saved>,
    restore: Option<bool>,
    wait: Option<Subscription>,
}

impl Workspace {
    pub(super) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            window: cx.entity_id(),
            active: None,
            personal: None,
            restore: None,
            wait: None,
        }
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
    pub(super) fn workspace_appearance(&self, cx: &Context<Self>) -> Appearance {
        self.workspace
            .active
            .as_ref()
            .and_then(|active| active.colors.filter(|_| active.current(self, cx)))
            .map_or(self.appearance, |colors| {
                self.appearance.with_palette(colors)
            })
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
            binding,
            skipped: plan.skipped,
            until,
            _changes: changes,
            _expiry: timer,
        };
        let active = Active::new(
            Origin::Installed(plugin),
            plan.surface,
            plan.colors,
            mount,
            cx,
        );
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
        if let Some(Active {
            origin: Origin::Installed(plugin),
            ..
        }) = self.workspace.active.take()
        {
            self.remove_configuration(&plugin.binding, cx);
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
