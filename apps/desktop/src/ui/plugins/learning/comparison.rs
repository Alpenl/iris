//! A signed command may request only its reviewed host panel. Both kinds
//! share the same foreground, waiting-page and cancellation checks.
use super::{
    Action, CHANGED, Context, Desktop, Page, PanelRequest, ProfileMode, Purpose, Rc, Scope, Window,
    culling, runner,
};

impl PanelRequest {
    fn waiting(&self) -> &'static str {
        match self {
            Self::Comparison(_) => {
                "正在等待照片比较请求，可随时取消。\nWaiting for the comparison request. You can cancel at any time."
            }
            Self::Learning(..) => {
                "正在等待插件请求打开面板，可随时取消。\nWaiting for the panel request. You can cancel at any time."
            }
        }
    }

    fn failed(&self) -> &'static str {
        match self {
            Self::Comparison(_) => "插件未能请求照片比较。请重新检查命令和授权。",
            Self::Learning(..) => "未能打开学习或高能面板。请重新检查命令、媒体和授权。",
        }
    }
}

impl Desktop {
    pub(in crate::ui::plugins) fn waiting_panel_title(&self) -> Option<&'static str> {
        let active = self.contributions.active.as_ref()?;
        active.cancel.as_ref()?;
        match active.purpose {
            Purpose::Compare => Some("照片比较 · Compare photos"),
            Purpose::Overlay => Some("画面叠层 · Overlay"),
            Purpose::Highlights => Some("高能片段 · Highlights"),
            Purpose::Study => Some("媒体笔记 · Media notes"),
            Purpose::ScriptCommand => Some("脚本命令 · Script command"),
            Purpose::ScriptPanel => Some("脚本面板 · Script panel"),
            _ => None,
        }
    }

    pub(super) fn wait_panel(
        &mut self,
        page: &Rc<Page>,
        entry: PanelRequest,
        pending: runner::Pending,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if !self
            .plugins
            .as_ref()
            .is_some_and(|panel| Rc::ptr_eq(page, &panel.page))
        {
            self.release_contributions(cx);
            return Err(CHANGED);
        }
        let active = self.contributions.active.as_ref().ok_or(CHANGED)?;
        let snap = self.plugin_center.read(cx).snapshot(
            ProfileMode::Normal,
            page.snapshot.filters,
            Some(&active.lease.owner),
        );
        let waiting = Page::notification(snap, entry.waiting().into(), true, cx);
        waiting.focus(Action::Refresh, window, cx);
        self.plugins.as_mut().expect("current approval").page = waiting.clone();
        cx.notify();

        let stop = pending.cancel_token();
        let watching = Self::watch_culling_job(&stop, window, cx);
        cx.spawn_in(window, async move |view, cx| {
            let result = pending.recv().await;
            drop(watching);
            let _ = view.update_in(cx, |view, window, cx| {
                let current = view
                    .contributions
                    .active
                    .as_ref()
                    .and_then(|a| a.cancel.as_ref())
                    .is_some_and(|t| t.same_token(&stop));
                if !current {
                    return;
                }
                if !view
                    .plugins
                    .as_ref()
                    .is_some_and(|p| Rc::ptr_eq(&p.page, &waiting))
                {
                    return view.release_contributions(cx);
                }
                let failed = entry.failed();
                let approved = if stop.is_cancelled()
                    || view.choosing
                    || !window.is_window_active()
                    || !window.is_visible()
                {
                    Err(CHANGED)
                } else {
                    result
                        .map_err(|_| failed)
                        .and_then(|r| view.accept_panel(&entry, r, cx))
                };
                if approved.is_ok()
                    && let Some(active) = view.contributions.active.as_mut()
                {
                    active.cancel = None;
                }
                view.plugin_action(&waiting, Action::Close, window, cx);
                view.message = approved.err();
                if view.message.is_none()
                    && let Some(active) = view.current_contribution(cx)
                    && let Scope::Normal {
                        window: id, media, ..
                    } = active.lease.scope
                {
                    let mounted = match entry {
                        PanelRequest::Comparison(e) => {
                            view.bind_culling(e, cx) && view.begin_culling(window, cx)
                        }
                        PanelRequest::Learning(e, _) => {
                            view.bind_study(e, cx) && view.begin_study(window, cx)
                        }
                    };
                    if mounted {
                        view.contributions.window = Some(id);
                        view.contributions.media = view.command_owner().map(|load| (load, media));
                        return;
                    }
                }
                view.clear_contributions(window, cx);
                view.message.get_or_insert(failed);
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    fn accept_panel(
        &self,
        entry: &PanelRequest,
        ready: runner::Ready,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let active = self.current_contribution(cx).ok_or(CHANGED)?;
        match entry {
            PanelRequest::Comparison(entry) => self.accept_comparison(active, entry, ready, cx),
            PanelRequest::Learning(entry, command) => {
                let target = active.context.target.ok_or(CHANGED)?;
                if !matches!(active.purpose, Purpose::Study | Purpose::Highlights)
                    || !entry.approved_panel(
                        &active.lease.owner,
                        active.lease.scope,
                        target,
                        command,
                    )
                {
                    return Err(CHANGED);
                }
                let (profile, lease) = (active.context.profile, active.lease.clone());
                self.plugin_center.update(cx, |c, _| {
                    c.finish_learning(profile, &lease, target, command, ready)
                })
            }
        }
    }

    fn accept_comparison(
        &self,
        active: &super::Active,
        entry: &culling::Contribution,
        ready: runner::Ready,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let review = active.comparison.as_ref().ok_or(CHANGED)?;
        if review.command != entry.command()
            || review.folder != entry.folder()
            || review.marks != entry.marks_expiry().is_some()
            || entry.owner() != &active.lease.owner
        {
            return Err(CHANGED);
        }
        let (profile, lease, folder) =
            (active.context.profile, active.lease.clone(), review.folder);
        self.plugin_center.update(cx, |c, _| {
            c.finish_comparison(profile, &lease, folder, ready)
        })
    }
}
