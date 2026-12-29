use super::{Action, Desktop, Page, PluginCenter, profile};
use crate::ui::workspaces::Plan;
#[cfg(feature = "devtools")]
use gpui::AppContext;
use gpui::{Context, Entity, EntityId, Window};
use iris_app::{LoadId, Phase};
use iris_plugin_host::{ProfileMode, session::Configuration};
use std::rc::Rc;

pub(super) struct Review {
    pub(super) plan: Plan,
    pub(super) replacing: bool,
    window: EntityId,
    profile: Option<(u64, u64)>,
    media: Option<LoadId>,
    directory_open: bool,
}

impl Desktop {
    pub(super) fn plugin_owner(&self) -> &Entity<PluginCenter> {
        #[cfg(feature = "devtools")]
        if let Some(examples) = &self.plugin_examples {
            return examples;
        }
        &self.plugin_center
    }

    pub(in crate::ui) fn configuration_current(
        &self,
        binding: &Configuration,
        cx: &Context<Self>,
    ) -> bool {
        profile(self.mode) == ProfileMode::Normal
            && self.player.phase() != Phase::Closed
            && self
                .plugin_owner()
                .read(cx)
                .matches_profile(self.plugin_scope())
            && self.plugin_owner().read(cx).live_configuration(binding)
    }

    pub(in crate::ui) fn remove_configuration(
        &self,
        binding: &Configuration,
        cx: &mut Context<Self>,
    ) {
        self.plugin_owner().update(cx, |center, cx| {
            if center.release(binding) {
                cx.notify();
            }
        });
    }

    fn plugin_scope(&self) -> Option<(u64, u64)> {
        self.profile
            .as_ref()
            .map(|client| (client.profile_id(), client.session_id()))
    }

    pub(super) fn preview_configuration(
        &mut self,
        page: &Rc<Page>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if profile(self.mode) != ProfileMode::Normal
            || !self
                .plugin_owner()
                .read(cx)
                .matches_profile(self.plugin_scope())
        {
            return Err("当前资料未授权管理插件。");
        }
        let plan = self
            .plugin_owner()
            .read(cx)
            .proposal(&page.snapshot, self.appearance.colors())?;
        let review = Review {
            plan,
            window: cx.entity_id(),
            profile: self.plugin_scope(),
            media: self.command_owner(),
            directory_open: self.directory_open(),
            replacing: self.workspace.active(),
        };
        let next = Page::confirmation(page.snapshot.clone(), review, cx);
        next.focus(Action::Refresh, window, cx);
        if let Some(panel) = self.plugins.as_mut() {
            panel.page = next;
        }
        cx.notify();
        Ok(())
    }

    pub(super) fn confirm_configuration(
        &mut self,
        page: &Rc<Page>,
        consent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let review = page.review.as_ref().ok_or("请重新查看预设影响。")?;
        if profile(self.mode) != ProfileMode::Normal
            || self.choosing
            || self.player.phase() == Phase::Closed
            || cx.entity_id() != review.window
            || self.command_owner() != review.media
            || self.plugin_scope() != review.profile
            || !self.plugin_owner().read(cx).matches_profile(review.profile)
            || self.directory_open() != review.directory_open
            || review.replacing != self.workspace.active()
            || consent != review.plan.needs_theme
        {
            return Err("窗口、媒体或授权发生变化，未应用设置。");
        }
        let source = self.plugin_owner().clone();
        let (lease, until) = source.update(cx, |center, cx| {
            let result = center.activate(
                &page.snapshot,
                &review.plan,
                self.appearance.colors(),
                review.profile.map_or(0, |p| p.0),
                consent,
            );
            if result.is_ok() {
                cx.notify();
            }
            result
        })?;
        self.plugin_action(page, Action::Close, window, cx);
        let changed = cx.observe_in(&source, window, |view, _, window, cx| {
            view.check_workspace(window, cx)
        });
        self.mount_workspace(review.plan.clone(), lease, until, changed, window, cx);
        Ok(())
    }

    #[cfg(feature = "devtools")]
    pub(super) fn toggle_plugin_examples(
        &mut self,
        page: &Rc<Page>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if profile(self.mode) != ProfileMode::Normal {
            return Err("受限资料中无法打开示例。");
        }
        let next = if self.plugin_examples.is_some() {
            None
        } else {
            if self.workspace.active() {
                return Err("请先恢复当前工作区，以便隔离示例。");
            }
            let center = PluginCenter::examples()?;
            Some(cx.new(|_| center))
        };
        self.plugin_action(page, Action::Close, window, cx);
        if self.workspace.active() {
            self.restore_workspace(window, cx);
        }
        self.plugin_examples = next;
        self.begin_plugins(window, cx);
        Ok(())
    }
}
