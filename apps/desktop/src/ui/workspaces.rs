//! Native, window-local adaptation of a confirmed static contribution. All
//! effects are removable overlays except the reversible directory visibility.
mod plan;
mod presentation;
pub(super) use plan::{Plan, Surface};

use super::{Desktop, kit::Appearance};
use gpui::{Context, EntityId, FocusHandle, Subscription, Task, Window};
use iris_app::Phase;
use iris_plugin_host::session::Configuration;
use std::{rc::Rc, time::Instant};

struct Active {
    plan: Plan,
    binding: Configuration,
    until: Option<Instant>,
    mount: Rc<()>,
    handles: Vec<FocusHandle>,
    _changes: Subscription,
    _expiry: Option<Task<()>>,
}

impl Active {
    fn current(&self) -> bool {
        self.until.is_none_or(|deadline| Instant::now() < deadline)
    }
}

pub(super) struct Workspace {
    window: EntityId,
    active: Option<Active>,
    restore: Option<bool>,
    wait: Option<Subscription>,
}

impl Workspace {
    pub(super) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            window: cx.entity_id(),
            active: None,
            restore: None,
            wait: None,
        }
    }

    pub(super) fn active(&self) -> bool {
        self.active.is_some()
    }
}

impl Desktop {
    pub(super) fn workspace_appearance(&self, cx: &Context<Self>) -> Appearance {
        self.workspace
            .active
            .as_ref()
            .filter(|a| a.current() && self.configuration_current(&a.binding, cx))
            .and_then(|a| a.plan.colors)
            .map_or(self.appearance, |colors| {
                self.appearance.with_palette(colors)
            })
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
        let count = plan
            .surface
            .as_ref()
            .map_or(0, |surface| surface.commands.len());
        let handles = (0..=count)
            .map(|i| cx.focus_handle().tab_index(50 + i as isize).tab_stop(true))
            .collect();
        self.workspace.active = Some(Active {
            plan,
            binding,
            until,
            mount,
            handles,
            _changes: changes,
            _expiry: timer,
        });
        cx.notify();
    }

    pub(super) fn check_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.active.as_ref().is_some_and(|active| {
            !active.current() || !self.configuration_current(&active.binding, cx)
        }) {
            self.restore_workspace(window, cx);
            self.message = Some("工作区或授权已失效，已退出本窗工作区。");
            cx.notify();
        }
    }

    pub(super) fn release_workspace(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.workspace.active.take() {
            self.remove_configuration(&active.binding, cx);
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
