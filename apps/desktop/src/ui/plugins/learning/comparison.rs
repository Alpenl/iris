//! Only a single successful, current, signed command can open the host panel.
//! Folder identities and marks stay here. The guest gets a command, not files.
use super::{
    Action, CHANGED, Context, Desktop, Page, ProfileMode, Rc, Scope, Window, culling, runner,
};
use iris_plugin_host::install::ReleaseVerifier;
use std::time::{Duration, Instant, SystemTime};

const FAILED: &str = "插件未能请求照片比较。请重新检查命令和授权。";

// A publisher approval can expire before the user's one-hour session.
// Carry the earlier deadline into both permits so background writes also
// stop when the window has not received a fresh event.
pub(super) fn lease_deadline(installation: &runner::Installation) -> Result<Instant, &'static str> {
    let (_, selected, trust) = installation;
    let release = trust
        .verify(selected.id(), selected.version())
        .map_err(|_| CHANGED)?;
    if release.sha256 != selected.sha256() || &release.source != selected.source() {
        return Err(CHANGED);
    }
    let now = Instant::now();
    let remaining = release
        .valid_until
        .duration_since(SystemTime::now())
        .map_err(|_| CHANGED)?;
    Ok(now + remaining.min(Duration::from_secs(3600)))
}

impl Desktop {
    pub(in crate::ui::plugins) fn waiting_for_comparison(&self) -> bool {
        self.contributions
            .active
            .as_ref()
            .is_some_and(|a| a.comparison.is_some() && a.cancel.is_some())
    }

    pub(super) fn wait_comparison(
        &mut self,
        page: &Rc<Page>,
        entry: culling::Contribution,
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
        let snapshot = self.plugin_center.read(cx).snapshot(
            ProfileMode::Normal,
            page.snapshot.filters,
            Some(entry.owner()),
        );
        let waiting = Page::notification(
            snapshot,
            "正在等待照片比较请求，可随时取消。\nWaiting for the comparison request. You can cancel at any time.".into(),
            true, cx,
        );
        waiting.focus(Action::Refresh, window, cx);
        self.plugins.as_mut().expect("current approval").page = waiting.clone();
        cx.notify();

        // A window switch is irreversible for this request, even if focus
        // comes back before the reply. Never open a hidden background panel.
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
                    .and_then(|active| active.cancel.as_ref())
                    .is_some_and(|token| token.same_token(&stop));
                if !current {
                    return;
                }
                if !view
                    .plugins
                    .as_ref()
                    .is_some_and(|panel| Rc::ptr_eq(&panel.page, &waiting))
                {
                    view.release_contributions(cx);
                    return;
                }
                let approved =
                    if stop.is_cancelled() || !window.is_window_active() || !window.is_visible() {
                        Err(CHANGED)
                    } else {
                        result
                            .map_err(|_| FAILED)
                            .and_then(|ready| view.accept_comparison(&entry, ready, cx))
                    };
                if approved.is_ok()
                    && let Some(active) = view.contributions.active.as_mut()
                {
                    // Closing the waiting page normally cancels its pending
                    // session. Only a consumed, validated reply may keep it.
                    active.cancel = None;
                }
                view.plugin_action(&waiting, Action::Close, window, cx);
                view.message = approved.err();
                if view.message.is_none() {
                    let scope = entry.folder().scope;
                    if let Scope::Normal {
                        window: id, media, ..
                    } = scope
                        && view.bind_culling(entry, cx)
                        && view.begin_culling(window, cx)
                    {
                        view.contributions.window = Some(id);
                        view.contributions.media = view.command_owner().map(|load| (load, media));
                        return;
                    }
                }
                view.revoke_culling(window, cx);
                view.release_contributions(cx);
                view.message.get_or_insert(FAILED);
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    fn accept_comparison(
        &self,
        entry: &culling::Contribution,
        ready: runner::Ready,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let active = self.current_contribution(cx).ok_or(CHANGED)?;
        let review = active.comparison.as_ref().ok_or(CHANGED)?;
        if review.command != entry.command()
            || review.folder != entry.folder()
            || review.marks != entry.marks_expiry().is_some()
            || entry.owner() != &active.lease.owner
        {
            return Err(CHANGED);
        }
        self.plugin_center.update(cx, |center, _| {
            center.finish_comparison(active.context.profile, &active.lease, review.folder, ready)
        })
    }
}
