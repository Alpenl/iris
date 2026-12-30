//! Review installed declarations without opening a file. Only an explicit
//! single-file decision can run the experimental viewer in this window.
mod execution;
mod input;
mod presentation;
mod reading;
pub(in crate::ui) use reading::Bookmark;
#[cfg(test)]
pub(in crate::ui::plugins) mod tests;

use super::{Desktop, Filters, PluginCenter, Snapshot, catalog::Scan};
use crate::startup::Mode;
use gpui::{
    Context, EntityId, FocusHandle, ScrollHandle, Subscription, Task, WeakFocusHandle, Window,
};
use input::{Origin, Prepared, Selection};
use iris_app::{LoadId, Phase, resources::ReadSource};
use iris_base::rt::CancelToken;
use iris_plugin_host::{ProfileMode, catalog::viewers::Offer, grants::Scope, runner::Installation};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, &'static str>;
type Profile = (u64, u64);

const CHANGED: &str = "文件、查看器或授权已变化。请返回来源重新选择。";
const UNAVAILABLE: &str = "无法核对安装记录。请在插件中心刷新后重试。";
const EMPTY: &str = "没有适用于此项的已核验查看器。可在插件中心核验安装记录，或返回原列表。";

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    profile: Profile,
    window: EntityId,
    center: EntityId,
    media: Option<LoadId>,
    gesture: Option<u64>,
}

struct Candidates {
    selection: Selection,
    offers: Vec<Offer>,
    row: usize,
    checking: bool,
    checked: bool,
}

impl Candidates {
    fn collect(center: &PluginCenter, profile: Profile, selection: Selection) -> Result<Self> {
        if !selection.input.current() {
            return Err(CHANGED);
        }
        let offers = center
            .inspect(|index, _| {
                selection
                    .input
                    .offers(index)
                    .into_iter()
                    .filter(|offer| {
                        if let Some(spec) = offer.viewer() {
                            let prefix = spec.prefix_len();
                            if prefix as u64 > selection.input.size()
                                || (prefix == 0
                                    && !spec.matches(selection.extension.as_deref(), &[]))
                            {
                                return false;
                            }
                        }
                        center.installation(profile, offer.owner()).is_some_and(
                            |(_, selected, _)| offer.current(index, &selected, &selection.input),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .ok_or(CHANGED)?;
        if offers.is_empty() {
            return Err(EMPTY);
        }
        Ok(Self {
            selection,
            offers,
            row: 0,
            checking: false,
            checked: false,
        })
    }

    fn current(&self, center: &PluginCenter, profile: Profile) -> Option<Installation> {
        let offer = self.offers.get(self.row)?;
        let installation = center.installation(profile, offer.owner())?;
        center
            .inspect(|index, _| offer.current(index, &installation.1, &self.selection.input))?
            .then_some(installation)
    }

    fn step(&mut self, forward: bool) {
        let count = self.offers.len();
        self.row = (self.row + if forward { 1 } else { count - 1 }) % count;
        self.checked = false;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Back,
    Previous,
    Next,
    Check,
    Open,
    PreviousPage,
    NextPage,
    LocatePage,
    Read(reading::Control),
}

pub(in crate::ui) struct Picker {
    target: Target,
    prior: WeakFocusHandle,
    snapshot: Snapshot,
    cancel: CancelToken,
    candidates: Option<Candidates>,
    active: Option<execution::Active>,
    reading: reading::State,
    pending_locate: Option<String>,
    auto_restore_bookmark: bool,
    withdrawal: Option<Task<()>>,
    notice: &'static str,
    controls: Rc<Vec<(Action, FocusHandle)>>,
    document: FocusHandle,
    scroll: ScrollHandle,
    _watch: Subscription,
    _deadline: Task<()>,
}

impl Drop for Picker {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Picker {
    fn stop(&mut self, reason: &'static str, window: &mut Window, cx: &mut Context<Desktop>) {
        self.cancel.cancel();
        self.reading.load("");
        self.pending_locate = None;
        self.auto_restore_bookmark = false;
        self.release_activation(cx);
        self.withdrawal = None;
        self.candidates = None;
        self.notice = reason;
        self.mount(Action::Back, window, cx);
    }
}

impl Desktop {
    pub(in crate::ui) fn can_review_viewers(&self, _cx: &Context<Self>) -> bool {
        self.mode == Mode::Normal
            && self.profile.is_some()
            && self.plugin_owner().entity_id() == self.plugin_center.entity_id()
            && self.player.phase() != Phase::Closed
    }

    fn viewer_target(&self, gesture: Option<u64>, cx: &Context<Self>) -> Option<Target> {
        if !self.can_review_viewers(cx)
            || self.choosing
            || gesture.map_or_else(
                || self.sources.is_none(),
                |revision| !self.inputs.current(revision),
            )
        {
            return None;
        }
        let client = self.profile.as_ref()?;
        Some(Target {
            profile: (client.profile_id(), client.session_id()),
            window: cx.entity_id(),
            center: self.plugin_center.entity_id(),
            media: self.command_owner(),
            gesture,
        })
    }

    fn viewer_current(&self, picker: &Picker, cx: &Context<Self>) -> bool {
        let center = self.plugin_center.read(cx);
        !picker.cancel.is_cancelled()
            && self.viewer_target(picker.target.gesture, cx) == Some(picker.target)
            && picker.active.as_ref().map_or_else(
                || center.current(ProfileMode::Normal, &picker.snapshot),
                |active| active.current(center),
            )
            && picker
                .candidates
                .as_ref()
                .is_none_or(|list| list.current(center, picker.target.profile).is_some())
    }

    pub(in crate::ui) fn local_viewers(
        &mut self,
        path: PathBuf,
        revision: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.modal_open() {
            self.begin_viewers(
                Origin::Local(path),
                Some(revision),
                Instant::now() + Duration::from_secs(300),
                window,
                cx,
            );
        }
    }

    pub(in crate::ui) fn authorized_viewers(
        &mut self,
        source: ReadSource,
        title: String,
        expires: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.document.is_none() && self.sources.is_some() {
            let extension = input::extension(Path::new(&title));
            self.begin_viewers(
                Origin::Authorized(source, extension),
                None,
                expires,
                window,
                cx,
            );
        }
    }

    fn begin_viewers(
        &mut self,
        origin: Origin,
        gesture: Option<u64>,
        expires: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.viewer_target(gesture, cx) else {
            return;
        };
        if self.viewer_picker.is_some() || self.plugins.is_some() || expires <= Instant::now() {
            return;
        }
        let Some(client) = self.profile.clone() else {
            return;
        };
        let center = self.plugin_center.read(cx);
        let Some(scan) = center.scan_request(target.profile) else {
            return;
        };
        let snapshot = center.snapshot(ProfileMode::Normal, Filters::default(), None);
        let Some(view) = self
            .plugin_center
            .update(cx, |center, _| center.reserve_viewer(target.profile))
        else {
            return;
        };
        let scope = Scope::normal(
            target.profile.0,
            target.window.as_u64(),
            view,
            target.media.map_or(0, |_| view),
        );
        self.cancel_preview(cx);
        self.cancel_speed(cx);
        self.photo.release(cx);
        self.gallery.cancel_drag(cx);
        let prior = window
            .focused(cx)
            .unwrap_or_else(|| self.focus.clone())
            .downgrade();
        let cancel = CancelToken::new();
        let watch = cx.observe_in(&self.plugin_center, window, |host, _, window, cx| {
            if host.viewer_picker.as_ref().is_some_and(|picker| {
                !picker.cancel.is_cancelled() && !host.viewer_current(picker, cx)
            }) && let Some(picker) = &mut host.viewer_picker
            {
                picker.stop(CHANGED, window, cx);
            }
        });
        let deadline = execution::deadline(cancel.clone(), expires, window, cx);
        let mut picker = Picker {
            target,
            prior,
            snapshot,
            cancel: cancel.clone(),
            candidates: None,
            active: None,
            reading: reading::State::new(self.viewer_bookmark.as_ref(), target.profile),
            pending_locate: None,
            auto_restore_bookmark: false,
            withdrawal: None,
            notice: "正在核对所选文件和本机安装记录…",
            controls: Rc::default(),
            document: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            _watch: watch,
            _deadline: deadline,
        };
        picker.mount(Action::Back, window, cx);
        self.viewer_picker = Some(picker);
        let request = client.submit(move |db| scan.open(db.profile().root()?));
        cx.spawn_in(window, async move |host, cx| {
            let result = match request {
                Ok(request) => match request.recv().await {
                    Ok(Ok(scan)) if !cancel.is_cancelled() => {
                        let guard = cancel.clone();
                        cx.background_executor()
                            .spawn(async move {
                                let scan = scan.read(&guard).map_err(|_| UNAVAILABLE)?;
                                Ok((scan, origin.prepare(target.profile.0, view)))
                            })
                            .await
                    }
                    _ => Err(UNAVAILABLE),
                },
                Err(_) => Err(UNAVAILABLE),
            };
            if !cancel.is_cancelled() {
                let _ = host.update_in(cx, |host, window, cx| {
                    host.finish_viewers(&cancel, scope, expires, result, window, cx)
                });
            }
        })
        .detach();
    }

    fn finish_viewers(
        &mut self,
        cancel: &CancelToken,
        scope: Scope,
        expires: Instant,
        result: Result<(Scan, Result<Prepared>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self
            .viewer_picker
            .as_ref()
            .filter(|p| p.cancel.same_token(cancel))
        else {
            return;
        };
        let current = self.viewer_current(picker, cx);
        let Some(picker) = &mut self.viewer_picker else {
            return;
        };
        if !current || Instant::now() >= expires {
            picker.stop(CHANGED, window, cx);
            return;
        }
        let (scan, prepared) = result.unwrap_or_else(|error| (Scan::default(), Err(error)));
        self.plugin_center.update(cx, |center, cx| {
            if center.reconcile(scan) {
                cx.notify();
            }
        });
        let center = self.plugin_center.read(cx);
        picker.snapshot = center.snapshot(ProfileMode::Normal, Filters::default(), None);
        let candidates = prepared
            .and_then(|source| source.bind(scope, expires, cancel))
            .and_then(|selection| Candidates::collect(center, picker.target.profile, selection));
        match candidates {
            Ok(list) => {
                if picker
                    .watch_input(list.selection.input.token(), window, cx)
                    .is_err()
                {
                    picker.stop(CHANGED, window, cx);
                    return;
                }
                picker.candidates = Some(list);
                picker.mount(Action::Back, window, cx);
            }
            Err(reason) => picker.stop(reason, window, cx),
        }
    }

    fn viewer_action(
        &mut self,
        controls: &Rc<Vec<(Action, FocusHandle)>>,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self.viewer_picker.as_ref().filter(|p| {
            Rc::ptr_eq(&p.controls, controls) && controls.iter().any(|(a, _)| *a == action)
        }) else {
            return;
        };
        if action == Action::Back {
            let prior = picker.prior.upgrade().unwrap_or_else(|| self.focus.clone());
            self.release_viewer(cx);
            window.focus(&prior, cx);
            cx.notify();
            return;
        }
        let current = self.viewer_current(picker, cx);
        let Some(picker) = &mut self.viewer_picker else {
            return;
        };
        if !current {
            picker.stop(CHANGED, window, cx);
            return;
        }
        if let Action::Read(control) = action {
            self.viewer_reading_action(control, window, cx);
            return;
        }
        if matches!(
            action,
            Action::Open | Action::PreviousPage | Action::NextPage | Action::LocatePage
        ) {
            self.request_viewer_page(action, window, cx);
            return;
        }
        let Some(list) = &mut picker.candidates else {
            return;
        };
        if matches!(action, Action::Next | Action::Previous) {
            list.step(action == Action::Next);
            picker.mount(action, window, cx);
            return;
        }
        let Some(installation) = list.current(self.plugin_center.read(cx), picker.target.profile)
        else {
            picker.stop(CHANGED, window, cx);
            return;
        };
        let local = list.selection.local();
        let guard = list.selection.input.token().clone();
        let cancel = picker.cancel.clone();
        list.checking = true;
        picker.mount(Action::Back, window, cx);
        let work = cx
            .background_executor()
            .spawn(async move { check_package(installation, local, &guard) });
        cx.spawn_in(window, async move |host, cx| {
            let result = work.await;
            let _ = host.update_in(cx, |host, window, cx| {
                let Some(picker) = host
                    .viewer_picker
                    .as_ref()
                    .filter(|p| !cancel.is_cancelled() && p.cancel.same_token(&cancel))
                else {
                    return;
                };
                let current = host.viewer_current(picker, cx);
                let Some(picker) = &mut host.viewer_picker else {
                    return;
                };
                if !current || result.is_err() {
                    picker.stop(CHANGED, window, cx);
                } else if let Some(list) = &mut picker.candidates {
                    list.checking = false;
                    list.checked = true;
                    picker.mount(Action::Back, window, cx);
                }
            });
        })
        .detach();
    }
}

/// Re-open the retained, independently approved archive. Neither the local
/// file nor the remote object is read during capability review.
fn check_package(
    (store, selected, trust): Installation,
    local: Option<input::Local>,
    cancel: &CancelToken,
) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(CHANGED);
    }
    if let Some(local) = &local {
        local.verify()?;
    }
    let package = store
        .current(selected.id(), &trust)
        .map_err(|_| CHANGED)?
        .ok_or(CHANGED)?;
    if !package.matches_selection(&selected) || cancel.is_cancelled() {
        return Err(CHANGED);
    }
    if let Some(local) = local {
        local.verify()?;
    }
    Ok(())
}
