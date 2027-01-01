//! A window owns its panel and focus. A normal profile shares one GPUI entity
//! for metadata and sessions across its windows. Explicit previews run on
//! the host's worker and can return only validated notifications.
mod activation;
mod catalog;
pub(super) mod consent;
pub(super) mod jobs;
mod learning;
mod loading;
mod offline;
pub(super) mod playback;
mod presentation;
mod script_panel;
#[cfg(test)]
pub(super) mod test_package;
pub(super) mod viewers;

use super::{Desktop, kit::command_button};
use crate::startup::Mode;
pub(in crate::ui) use catalog::plugins_dir;
use catalog::{Change, Filters, Grant, PAGE_SIZE, Snapshot, Status};
pub(super) use catalog::{
    PluginCenter,
    source::{SourceLease, SourceLifetime, SourceOffer},
};
use gpui::{
    Context, FocusHandle, KeyDownEvent, Pixels, Point, ScrollHandle, Subscription, WeakFocusHandle,
    Window, px,
};
use iris_app::Phase;
use iris_plugin_host::ProfileMode;
pub(super) use learning::Contributions;
use loading::PendingOpen;
pub(in crate::ui) use offline::restore_plugin_trust;
pub(in crate::ui) use presentation::parse_capability_id;
pub(super) use script_panel::ScriptPanel;
use std::rc::Rc;

fn profile(mode: Mode) -> ProfileMode {
    match mode {
        Mode::Normal => ProfileMode::Normal,
        Mode::Safe => ProfileMode::Safe,
        _ => ProfileMode::Private,
    }
}

impl PluginCenter {
    pub(super) fn new(mode: Mode) -> Self {
        Self::with_trust(
            profile(mode),
            iris_plugin_host::catalog::LocalTrust::default(),
        )
    }
}

pub(super) struct Panel {
    prior: WeakFocusHandle,
    page: Rc<Page>,
    _updates: Subscription,
    loading: Option<loading::Loading>,
    install: Option<offline::Confirmation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Close,
    Refresh,
    Browse,
    Preview,
    ReviewRun,
    NextRun,
    Optional(iris_plugin_host::Capability),
    ApproveRun,
    Confirm(bool),
    #[cfg(feature = "devtools")]
    Examples,
    #[cfg(feature = "devtools")]
    ReviewInstall,
    #[cfg(feature = "devtools")]
    RevokeInstall,
    ReviewPackage,
    InspectBundled,
    BundleDetails(usize),
    ReviewBundled(usize),
    ReviewRollback,
    ReviewUninstall,
    ReviewRevocation,
    ReviewPin,
    ApproveInstall,
    Tag,
    Status,
    Previous,
    Next,
    Select(usize),
    Permissions,
    Change(Change),
}

enum Readout {
    Notification(String, bool),
    Bundled(Vec<offline::bundled::Row>),
}

type Outcome = Result<&'static str, &'static str>;

struct Page {
    snapshot: Snapshot,
    review: Option<activation::Review>,
    run: Option<learning::Review>,
    readout: Option<Readout>,
    handles: Vec<(Action, FocusHandle)>,
    list: ScrollHandle,
    permissions: ScrollHandle,
    message: Option<Outcome>,
}

fn fallback_focus_action(
    missing: Action,
    items_len: usize,
    selected: usize,
    has_status: bool,
    has_tag: bool,
    has_permissions: bool,
) -> Action {
    match missing {
        Action::Previous | Action::Next | Action::Select(_) if items_len > 0 => {
            Action::Select(selected.min(items_len - 1))
        }
        Action::Previous | Action::Next | Action::Select(_) if has_status => Action::Status,
        Action::Previous | Action::Next | Action::Select(_) if has_tag => Action::Tag,
        Action::Change(Change::Revoke(_)) if has_permissions => Action::Permissions,
        _ => Action::Refresh,
    }
}

fn apply_scroll_key(handle: &ScrollHandle, key: &str, step: f32, page: f32) {
    let mut offset: Point<Pixels> = handle.offset();
    match key {
        "up" => offset.y += px(step),
        "down" => offset.y -= px(step),
        "pageup" => offset.y += px(page),
        "pagedown" => offset.y -= px(page),
        "home" => offset.y = px(0.),
        _ => offset.y = -handle.max_offset().y,
    }
    handle.set_offset(offset);
}

impl Page {
    fn new(
        snapshot: Snapshot,
        message: Option<Outcome>,
        #[cfg(feature = "devtools")] fixture: bool,
        cx: &Context<Desktop>,
    ) -> Rc<Self> {
        let mut handles = Vec::new();
        let mut add = |action| handles.push((action, cx.focus_handle()));
        let nested = snapshot.directory.is_some();
        if nested {
            add(Action::Refresh);
        }
        if snapshot.allows_local() {
            if !snapshot.examples {
                add(Action::Browse);
            }
            #[cfg(feature = "devtools")]
            add(Action::Examples);
        }
        if !nested {
            add(Action::Refresh);
        }
        add(Action::Close);
        #[cfg(feature = "devtools")]
        if offline::available(fixture, &snapshot) {
            add(Action::ReviewInstall);
            if snapshot
                .current()
                .is_some_and(|item| item.owner.registration().is_some())
            {
                add(Action::RevokeInstall);
            }
        }
        #[cfg(not(feature = "devtools"))]
        let fixture = false;
        let ordinary = offline::ordinary(fixture, &snapshot);
        if ordinary {
            add(Action::ReviewPackage);
            add(Action::InspectBundled);
        }
        if snapshot.can_filter() {
            add(Action::Tag);
            add(Action::Status);
        }
        for i in snapshot.page() {
            add(Action::Select(i));
        }
        if snapshot.items.len() > PAGE_SIZE {
            add(Action::Previous);
            add(Action::Next);
        }
        if let Some(item) = snapshot.current() {
            if item.configurable {
                add(Action::Preview);
            }
            if !snapshot.offers.is_empty() {
                add(Action::ReviewRun);
            }
            if item.can_disable() {
                add(Action::Change(Change::Disable));
            }
            if !item.permissions.is_empty() {
                add(Action::Permissions);
            }
            for &(cap, grant) in &item.permissions {
                if grant.granted() {
                    add(Action::Change(Change::Revoke(cap)));
                }
            }
            if ordinary {
                add(Action::ReviewPin);
                add(Action::ReviewRollback);
                add(Action::ReviewUninstall);
                add(Action::ReviewRevocation);
            }
        }
        Rc::new(Self {
            snapshot,
            review: None,
            run: None,
            readout: None,
            handles,
            list: ScrollHandle::new(),
            permissions: ScrollHandle::new(),
            message,
        })
    }

    fn confirmation(
        snapshot: Snapshot,
        review: activation::Review,
        cx: &Context<Desktop>,
    ) -> Rc<Self> {
        let confirm = Action::Confirm(review.plan.needs_theme);
        Self::with_handles(
            snapshot,
            Some(review),
            None,
            None,
            vec![Action::Refresh, Action::Close, confirm],
            cx,
        )
    }

    fn reviewing(&self) -> bool {
        self.has(Action::ApproveInstall)
            || self.review.is_some()
            || self.run.is_some()
            || self.readout.is_some()
    }

    fn has(&self, action: Action) -> bool {
        self.handles.iter().any(|(c, _)| *c == action)
    }

    fn review_run(snapshot: Snapshot, review: learning::Review, cx: &Context<Desktop>) -> Rc<Self> {
        let mut actions = vec![Action::Refresh, Action::Close];
        if snapshot.offers.len() > 1 {
            actions.push(Action::NextRun);
        }
        if review.blocked.is_none() {
            actions.extend(
                review
                    .offer
                    .optional
                    .iter()
                    .copied()
                    .filter(|c| review.supports(*c))
                    .map(Action::Optional),
            );
            actions.push(Action::ApproveRun);
        }
        Self::with_handles(snapshot, None, Some(review), None, actions, cx)
    }

    fn notification(
        snapshot: Snapshot,
        label: String,
        running: bool,
        cx: &Context<Desktop>,
    ) -> Rc<Self> {
        Self::with_handles(
            snapshot,
            None,
            None,
            Some(Readout::Notification(label, running)),
            vec![Action::Refresh, Action::Close],
            cx,
        )
    }

    fn with_handles(
        snapshot: Snapshot,
        review: Option<activation::Review>,
        run: Option<learning::Review>,
        readout: Option<Readout>,
        actions: Vec<Action>,
        cx: &Context<Desktop>,
    ) -> Rc<Self> {
        Rc::new(Self {
            snapshot,
            review,
            run,
            readout,
            handles: actions
                .into_iter()
                .map(|a| (a, cx.focus_handle()))
                .collect(),
            list: ScrollHandle::new(),
            permissions: ScrollHandle::new(),
            message: None,
        })
    }

    fn handle(&self, action: Action) -> &FocusHandle {
        &self
            .handles
            .iter()
            .find(|(key, _)| *key == action)
            .expect("visible plugin control has a focus handle")
            .1
    }

    fn focus(&self, action: Action, window: &mut Window, cx: &mut Context<Desktop>) {
        let resolved = if self.has(action) {
            action
        } else {
            let fb = fallback_focus_action(
                action,
                self.snapshot.items.len(),
                self.snapshot.selected,
                self.has(Action::Status),
                self.has(Action::Tag),
                self.has(Action::Permissions),
            );
            if self.has(fb) { fb } else { Action::Refresh }
        };
        match resolved {
            Action::BundleDetails(row) | Action::ReviewBundled(row) => {
                self.list.scroll_to_item(row)
            }
            Action::Select(row) => self.list.scroll_to_item(row % PAGE_SIZE),
            Action::Change(Change::Revoke(cap)) => {
                if let Some(pos) = self
                    .snapshot
                    .current()
                    .and_then(|it| it.permissions.iter().position(|(c, _)| *c == cap))
                {
                    self.permissions.scroll_to_item(pos);
                }
            }
            _ => {}
        }
        let target = self
            .handles
            .iter()
            .find(|(k, _)| *k == resolved)
            .map_or_else(|| self.handle(Action::Refresh), |(_, h)| h);
        window.focus(target, cx);
    }
}

impl Desktop {
    pub(in crate::ui) fn can_review_plugins(&self) -> bool {
        self.mode == Mode::Normal
            && self.profile.is_some()
            && self.plugin_owner().entity_id() == self.plugin_center.entity_id()
            && self.player.phase() != Phase::Closed
    }

    pub(super) fn observe_plugin_playback(
        &mut self,
        load: iris_app::LoadId,
        receipts: &[iris_app::Receipt],
        cx: &mut Context<Self>,
    ) {
        if profile(self.mode) != ProfileMode::Normal {
            return;
        }
        let center = self.plugin_center.read(cx);
        if !center.has_active_playback() && !center.has_active_models() {
            return;
        }
        let seeked = receipts.iter().any(|r| {
            matches!(
                r,
                iris_app::Receipt::Applied(cmd)
                    if matches!(
                        cmd.action(),
                        iris_app::Action::Seek(_)
                            | iris_app::Action::SeekBy(_)
                            | iris_app::Action::Subtitle(iris_app::SubtitleAction::SeekLine { .. })
                    )
            )
        });
        let interacting = self.modal_open() || self.choosing;
        let player = &self.player;
        self.plugin_center.update(cx, |center, _| {
            center.observe_playback(player, load, seeked, interacting);
        });
    }

    pub(in crate::ui) fn plugins_profile_mode(&self) -> ProfileMode {
        profile(self.mode)
    }

    pub(super) fn begin_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_plugins_for(None, window, cx);
    }

    pub(in crate::ui) fn begin_plugins_for(
        &mut self,
        plugin_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_plugins_with(
            plugin_id.map(|id| PendingOpen::Select(id.to_owned())),
            window,
            cx,
        );
    }

    fn begin_plugins_with(
        &mut self,
        pending: Option<PendingOpen>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        self.photo.release(cx);
        let prior = window
            .focused(cx)
            .unwrap_or_else(|| self.focus.clone())
            .downgrade();
        let mut snapshot =
            self.plugin_owner()
                .read(cx)
                .snapshot(profile(self.mode), Filters::default(), None);
        let mut matched_target = false;
        if let Some(id) = pending.as_ref().and_then(PendingOpen::selection)
            && let Some(idx) = snapshot.items.iter().position(|it| it.owner.id() == id)
        {
            snapshot.selected = idx;
            snapshot.offers = self.plugin_owner().read(cx).offers(&snapshot);
            matched_target = true;
        }
        let page = Page::new(
            snapshot,
            None,
            #[cfg(feature = "devtools")]
            self.is_dev_profile(cx),
            cx,
        );
        page.focus(
            if matched_target {
                Action::Select(page.snapshot.selected)
            } else if page.snapshot.can_filter() {
                Action::Tag
            } else {
                Action::Close
            },
            window,
            cx,
        );
        let updates = cx.observe_in(self.plugin_owner(), window, |view, center, window, cx| {
            if let Some(panel) = &mut view.plugins
                && !center
                    .read(cx)
                    .current(profile(view.mode), &panel.page.snapshot)
            {
                panel.loading = None;
                panel.install = None;
                panel.page.focus(Action::Refresh, window, cx);
                cx.notify();
            }
        });
        self.plugins = Some(Panel {
            prior,
            page,
            _updates: updates,
            loading: None,
            install: None,
        });
        self.read_plugins_with(false, None, pending, window, cx);
        cx.notify();
    }

    pub(in crate::ui) fn begin_input_archive_review(
        &mut self,
        revision: u64,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.can_review_plugins() && self.inputs.archive_for_review(revision, row).is_some() {
            self.begin_plugins_with(
                Some(PendingOpen::InputArchive { revision, row }),
                window,
                cx,
            );
        }
    }

    pub(in crate::ui) fn begin_bundled_review(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_plugins_with(Some(PendingOpen::Bundled(id)), window, cx);
    }

    pub(in crate::ui) fn begin_plugin_enable(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_plugins_with(Some(PendingOpen::Enable(id)), window, cx);
    }

    pub(in crate::ui) fn begin_plugin_theme_review(
        &mut self,
        owner: iris_plugin_host::manifest::Registration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.can_review_plugins() {
            self.begin_plugins_with(Some(PendingOpen::Theme(owner)), window, cx);
        }
    }

    pub(in crate::ui) fn begin_plugin_package_review(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_plugins_with(Some(PendingOpen::PackageReview), window, cx);
    }

    pub(in crate::ui) fn begin_plugin_uninstall(
        &mut self,
        plugin_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_plugins_with(
            Some(PendingOpen::Uninstall(plugin_id.to_owned())),
            window,
            cx,
        );
    }

    pub(in crate::ui) fn trigger_plugin_rescan(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_plugins_for(None, window, cx);
    }

    fn plugin_action(
        &mut self,
        page: &Rc<Page>,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player.phase() == Phase::Closed
            || !self
                .plugins
                .as_ref()
                .is_some_and(|panel| Rc::ptr_eq(&panel.page, page))
        {
            return;
        }
        if matches!(action, Action::Close | Action::Refresh)
            && matches!(page.readout, Some(Readout::Notification(..)))
        {
            self.cancel_preview_run(cx);
        }
        if action == Action::Close {
            if let Some(panel) = self.plugins.take() {
                window.focus(
                    &panel.prior.upgrade().unwrap_or_else(|| self.focus.clone()),
                    cx,
                );
                cx.notify();
            }
            return;
        }
        if self.plugins.as_ref().is_some_and(|p| p.loading.is_some()) {
            return;
        }

        let mode = profile(self.mode);
        let old = &page.snapshot;
        let mut directory = old.directory.clone();
        let mut filters = old.filters;
        let mut preferred = old.current().map(|entry| &entry.owner);
        let mut focus = action;
        let mut message = None;
        macro_rules! try_route {
            ($call:expr $(, refresh = $reset:expr)?) => {
                match $call {
                    Ok(()) => return,
                    Err(problem) => {
                        message = Some(Err(problem));
                        $(if $reset { focus = Action::Refresh; })?
                    }
                }
            };
        }

        if !self.plugin_owner().read(cx).current(mode, old) && action != Action::Refresh {
            message = Some(Err("插件或权限已变化，未执行原操作。"));
            directory = None;
            filters = Filters::default();
            focus = Action::Refresh;
        } else {
            match action {
                Action::Close | Action::Permissions | Action::BundleDetails(_) => return,
                Action::Refresh => {
                    if matches!(page.readout, Some(Readout::Bundled(_))) {
                        focus = Action::InspectBundled;
                    }
                    if directory.take().is_some() {
                        filters = Filters::default();
                        preferred = None;
                    }
                }
                Action::Browse => return self.read_plugins(true, None, window, cx),
                #[cfg(feature = "devtools")]
                Action::ReviewInstall | Action::RevokeInstall => {
                    try_route!(
                        self.offline_action(page, action, window, cx),
                        refresh = true
                    );
                }
                Action::ReviewPackage
                | Action::InspectBundled
                | Action::ReviewBundled(_)
                | Action::ReviewRollback
                | Action::ReviewUninstall
                | Action::ReviewRevocation
                | Action::ReviewPin
                | Action::ApproveInstall => {
                    try_route!(
                        self.offline_action(page, action, window, cx),
                        refresh = true
                    );
                }
                Action::Preview => try_route!(self.preview_configuration(page, None, window, cx)),
                Action::ReviewRun | Action::NextRun | Action::Optional(_) => {
                    try_route!(self.review_action(page, action, window, cx), refresh = true);
                }
                Action::ApproveRun => {
                    try_route!(self.confirm_run(page, window, cx), refresh = true);
                }
                Action::Confirm(consent) => {
                    try_route!(
                        self.confirm_configuration(page, consent, window, cx),
                        refresh = true
                    );
                }
                #[cfg(feature = "devtools")]
                Action::Examples => match self.toggle_plugin_examples(page, window, cx) {
                    Ok(()) => return self.check_contributions(window, cx),
                    Err(problem) => message = Some(Err(problem)),
                },
                Action::Tag => filters.tag = filters.tag.next(directory.is_some()),
                Action::Status => filters.status = filters.status.next(directory.is_some()),
                Action::Previous | Action::Next | Action::Select(_) => {
                    let pos = match action {
                        Action::Select(i) => i,
                        Action::Previous if old.page().start == 0 => {
                            old.items.len().saturating_sub(1)
                        }
                        Action::Previous => old.page().start - PAGE_SIZE,
                        _ if old.page().end == old.items.len() => 0,
                        _ => old.page().end,
                    };
                    preferred = old.items.get(pos).map(|entry| &entry.owner);
                }
                Action::Change(change) => {
                    let changed = self.plugin_owner().update(cx, |center, cx| {
                        let ok = center.apply(mode, old, change);
                        if ok {
                            cx.notify();
                        }
                        ok
                    });
                    if changed {
                        self.check_workspace(window, cx);
                        self.check_contributions(window, cx);
                        self.check_script_panels(cx);
                    }
                    message = Some(match (changed, change) {
                        (true, Change::Disable) => Ok("此资料的所有窗口已停用该插件。"),
                        (true, Change::Revoke(_)) => Ok("此资料已撤销该项权限。"),
                        (false, _) => Err("权限状态已变化，未执行原操作。"),
                    });
                    focus = Action::Refresh;
                }
            }
        }
        let snapshot = self
            .plugin_owner()
            .read(cx)
            .project(mode, filters, preferred, directory);
        if matches!(focus, Action::Select(_)) {
            focus = Action::Select(snapshot.selected);
        }
        let next = Page::new(
            snapshot,
            message,
            #[cfg(feature = "devtools")]
            self.is_dev_profile(cx),
            cx,
        );
        next.focus(focus, window, cx);
        if let Some(panel) = self.plugins.as_mut() {
            panel.install = None;
            panel.page = next;
        }
        if action == Action::Refresh && !page.reviewing() {
            self.read_plugins(false, None, window, cx);
        }
        cx.notify();
    }

    pub(super) fn plugins_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.plugins else { return };
        let stroke = &event.keystroke;
        if stroke.modifiers.platform || stroke.modifiers.control || stroke.modifiers.alt {
            return;
        }
        let page = panel.page.clone();
        if panel.loading.is_some() {
            match stroke.key.as_str() {
                "escape" if !event.is_held => self.plugin_action(&page, Action::Close, window, cx),
                "tab" | "f6" => page.focus(Action::Close, window, cx),
                _ => return,
            }
            window.prevent_default();
            return cx.stop_propagation();
        }
        let live = self
            .plugin_owner()
            .read(cx)
            .current(profile(self.mode), &page.snapshot);
        let permissions = live
            && !page.reviewing()
            && page
                .snapshot
                .current()
                .is_some_and(|it| !it.permissions.is_empty());
        let inspect = permissions && page.handle(Action::Permissions).is_focused(window);
        match stroke.key.as_str() {
            "escape" if !event.is_held => self.plugin_action(&page, Action::Close, window, cx),
            "tab" | "f6" => {
                let handles: Vec<_> = page
                    .handles
                    .iter()
                    .filter(|(k, _)| live || matches!(k, Action::Refresh | Action::Close))
                    .collect();
                if handles.is_empty() {
                    return;
                }
                let n = handles.len();
                let next = handles
                    .iter()
                    .position(|(_, h)| h.is_focused(window))
                    .map_or(0, |i| {
                        (i + if stroke.modifiers.shift { n - 1 } else { 1 }) % n
                    });
                page.focus(handles[next].0, window, cx);
            }
            "pageup" | "pagedown" | "home" | "end" | "up" | "down" if !live => {
                page.focus(Action::Refresh, window, cx);
                cx.notify();
            }
            key @ ("pageup" | "pagedown" | "home" | "end" | "up" | "down") if page.reviewing() => {
                apply_scroll_key(&page.list, key, 50., 50.);
                cx.notify();
            }
            key @ ("pageup" | "pagedown" | "home" | "end" | "up" | "down")
                if permissions && (inspect || !matches!(key, "up" | "down")) =>
            {
                apply_scroll_key(&page.permissions, key, 32., 80.);
                page.focus(Action::Permissions, window, cx);
                cx.notify();
            }
            "up" | "down" if !page.reviewing() && page.snapshot.current().is_some() => {
                let n = page.snapshot.items.len();
                let next =
                    (page.snapshot.selected + if stroke.key == "up" { n - 1 } else { 1 }) % n;
                self.plugin_action(&page, Action::Select(next), window, cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}

pub(super) fn short_release(version: &str) -> bool {
    let mut parts = version.split('.');
    let ok = |p: Option<&str>| {
        p.is_some_and(|s| !s.is_empty() && s.len() <= 8 && s.bytes().all(|b| b.is_ascii_digit()))
    };
    ok(parts.next()) && ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_fallback_keeps_selection_when_pagination_shrinks_and_lands_on_filters_when_empty() {
        let revoke = Action::Change(Change::Revoke(iris_plugin_host::Capability::ReadState));
        for (missing, len, sel, st, tg, perm, expected) in [
            (Action::Next, 5, 4, true, true, false, Action::Select(4)),
            (Action::Previous, 3, 5, true, true, false, Action::Select(2)),
            (Action::Select(0), 0, 0, true, true, false, Action::Status),
            (Action::Select(0), 0, 0, false, true, false, Action::Tag),
            (
                Action::Select(0),
                0,
                0,
                false,
                false,
                false,
                Action::Refresh,
            ),
            (revoke, 1, 0, true, true, true, Action::Permissions),
        ] {
            assert_eq!(
                fallback_focus_action(missing, len, sel, st, tg, perm),
                expected
            );
        }
    }
}
