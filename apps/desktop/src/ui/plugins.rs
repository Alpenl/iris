//! A window owns its panel and focus. A normal profile shares one GPUI entity
//! for metadata and sessions across its windows. No plugin is run by this UI.
mod activation;
mod catalog;
mod loading;
mod presentation;

use super::{ACCENT, Desktop, HOVER, LINE, SECONDARY, TEXT, kit::command_button};
use crate::startup::Mode;
pub(super) use catalog::PluginCenter;
use catalog::{Change, Filters, Grant, PAGE_SIZE, Snapshot, Status};
use gpui::{
    Context, FocusHandle, KeyDownEvent, ScrollHandle, Subscription, WeakFocusHandle, Window, px,
};
use iris_app::Phase;
use iris_plugin_host::ProfileMode;
use std::rc::Rc;

fn profile(mode: Mode) -> ProfileMode {
    if mode == Mode::Normal {
        ProfileMode::Normal
    } else if mode == Mode::Safe {
        ProfileMode::Safe
    } else {
        ProfileMode::Private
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
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Close,
    Refresh,
    Browse,
    Preview,
    Confirm(bool),
    #[cfg(feature = "devtools")]
    Examples,
    Tag,
    Status,
    Previous,
    Next,
    Select(usize),
    Permissions,
    Change(Change),
}

struct Page {
    snapshot: Snapshot,
    review: Option<activation::Review>,
    handles: Vec<(Action, FocusHandle)>,
    list: ScrollHandle,
    permissions: ScrollHandle,
    message: Option<&'static str>,
}

impl Page {
    fn new(snapshot: Snapshot, message: Option<&'static str>, cx: &Context<Desktop>) -> Rc<Self> {
        let mut handles = Vec::new();
        let mut add = |action| handles.push((action, cx.focus_handle()));
        if snapshot.allows_local() {
            if !snapshot.examples {
                add(Action::Browse);
            }
            #[cfg(feature = "devtools")]
            add(Action::Examples);
        }
        add(Action::Refresh);
        add(Action::Close);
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
        }
        Rc::new(Self {
            snapshot,
            review: None,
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
        let handles = [
            Action::Refresh,
            Action::Close,
            Action::Confirm(review.plan.needs_theme),
        ]
        .into_iter()
        .map(|key| (key, cx.focus_handle()))
        .collect();
        Rc::new(Self {
            snapshot,
            review: Some(review),
            handles,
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
        if let Action::Select(row) = action {
            self.list.scroll_to_item(row % PAGE_SIZE);
        }
        if let Action::Change(Change::Revoke(cap)) = action
            && let Some(item) = self.snapshot.current()
            && let Some(position) = item.permissions.iter().position(|(other, _)| cap == *other)
        {
            self.permissions.scroll_to_item(position);
        }
        // A grant can reach its deadline between dispatch and projection. The
        // filtered list can then lose a row or its paging controls.
        let target = self
            .handles
            .iter()
            .find(|(key, _)| *key == action)
            .map_or_else(|| self.handle(Action::Refresh), |(_, handle)| handle);
        window.focus(target, cx);
    }
}

impl Desktop {
    pub(super) fn begin_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let snapshot =
            self.plugin_owner()
                .read(cx)
                .snapshot(profile(self.mode), Filters::default(), None);
        let page = Page::new(snapshot, None, cx);
        page.focus(
            if page.snapshot.can_filter() {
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
                panel.page.focus(Action::Refresh, window, cx);
                cx.notify();
            }
        });
        self.plugins = Some(Panel {
            prior,
            page,
            _updates: updates,
            loading: None,
        });
        self.read_plugins(false, window, cx);
        cx.notify();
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
        if action == Action::Close {
            if let Some(panel) = self.plugins.take() {
                let prior = panel.prior.upgrade().unwrap_or_else(|| self.focus.clone());
                window.focus(&prior, cx);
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
        if !self.plugin_owner().read(cx).current(mode, old) && action != Action::Refresh {
            // An event may have queued before another window's edit.
            message = Some("插件或权限已变化，未执行原操作。");
            directory = None;
            filters = Filters::default();
            focus = Action::Refresh;
        } else {
            match action {
                Action::Close | Action::Permissions => return,
                Action::Refresh => {
                    if directory.take().is_some() {
                        filters = Filters::default();
                        preferred = None;
                    }
                }
                Action::Browse => {
                    self.read_plugins(true, window, cx);
                    return;
                }
                Action::Preview => match self.preview_configuration(page, window, cx) {
                    Ok(()) => return,
                    Err(problem) => message = Some(problem),
                },
                Action::Confirm(consent) => {
                    match self.confirm_configuration(page, consent, window, cx) {
                        Ok(()) => return,
                        Err(problem) => message = Some(problem),
                    }
                    focus = Action::Refresh;
                }
                #[cfg(feature = "devtools")]
                Action::Examples => match self.toggle_plugin_examples(page, window, cx) {
                    Ok(()) => return,
                    Err(problem) => message = Some(problem),
                },
                Action::Tag => filters.tag = filters.tag.next(directory.is_some()),
                Action::Status => filters.status = filters.status.next(directory.is_some()),
                Action::Previous | Action::Next | Action::Select(_) => {
                    let position = match action {
                        Action::Select(i) => i,
                        Action::Previous if old.page().start == 0 => {
                            old.items.len().saturating_sub(1)
                        }
                        Action::Previous => old.page().start - PAGE_SIZE,
                        _ if old.page().end == old.items.len() => 0,
                        _ => old.page().end,
                    };
                    preferred = old.items.get(position).map(|entry| &entry.owner);
                }
                Action::Change(change) => {
                    let changed = self.plugin_owner().update(cx, |center, cx| {
                        let changed = center.apply(mode, old, change);
                        if changed {
                            cx.notify();
                        }
                        changed
                    });
                    if changed {
                        self.check_workspace(window, cx);
                    }
                    message = Some(match (changed, change) {
                        (true, Change::Disable) => "此资料的所有窗口已停用该插件。",
                        (true, Change::Revoke(_)) => "此资料已撤销该项权限。",
                        (false, _) => "权限状态已变化，未执行原操作。",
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
        // Every changed target gets a new native node. Retained accessibility
        // actions continue to carry the previous page and fail the check above.
        let next = Page::new(snapshot, message, cx);
        next.focus(focus, window, cx);
        if let Some(panel) = self.plugins.as_mut() {
            panel.page = next;
        }
        if action == Action::Refresh && page.review.is_none() {
            self.read_plugins(false, window, cx);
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
        let page = panel.page.clone();
        let live = self
            .plugin_owner()
            .read(cx)
            .current(profile(self.mode), &page.snapshot);
        let stroke = &event.keystroke;
        if stroke.modifiers.platform || stroke.modifiers.control || stroke.modifiers.alt {
            return;
        }
        if panel.loading.is_some() {
            match stroke.key.as_str() {
                "escape" if !event.is_held => self.plugin_action(&page, Action::Close, window, cx),
                "tab" | "f6" => page.focus(Action::Close, window, cx),
                _ => return,
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        let permissions = live
            && page.review.is_none()
            && page
                .snapshot
                .current()
                .is_some_and(|item| !item.permissions.is_empty());
        let inspect = permissions && page.handle(Action::Permissions).is_focused(window);
        match stroke.key.as_str() {
            "escape" if !event.is_held => self.plugin_action(&page, Action::Close, window, cx),
            "tab" | "f6" => {
                let handles = if live {
                    &page.handles[..]
                } else {
                    let start = page
                        .handles
                        .iter()
                        .position(|(key, _)| *key == Action::Refresh)
                        .unwrap_or(0);
                    &page.handles[start..start + 2]
                };
                let count = handles.len();
                let current = handles.iter().position(|(_, h)| h.is_focused(window));
                let next = current.map_or(0, |i| {
                    (i + if stroke.modifiers.shift { count - 1 } else { 1 }) % count
                });
                page.focus(handles[next].0, window, cx);
            }
            key @ ("pageup" | "pagedown" | "home" | "end" | "up" | "down")
                if live && page.review.is_some() =>
            {
                let mut offset = page.list.offset();
                match key {
                    "up" | "pageup" => offset.y += px(50.),
                    "down" | "pagedown" => offset.y -= px(50.),
                    "home" => offset.y = px(0.),
                    _ => offset.y = -page.list.max_offset().y,
                }
                page.list.set_offset(offset);
                cx.notify();
            }
            key @ ("pageup" | "pagedown" | "home" | "end" | "up" | "down")
                if permissions && (inspect || !matches!(key, "up" | "down")) =>
            {
                let mut offset = page.permissions.offset();
                match key {
                    "up" => offset.y += px(32.),
                    "down" => offset.y -= px(32.),
                    "pageup" => offset.y += px(80.),
                    "pagedown" => offset.y -= px(80.),
                    "home" => offset.y = px(0.),
                    _ => offset.y = -page.permissions.max_offset().y,
                }
                page.focus(Action::Permissions, window, cx);
                page.permissions.set_offset(offset);
                cx.notify();
            }
            "up" | "down" if live && page.review.is_none() && page.snapshot.current().is_some() => {
                let count = page.snapshot.items.len();
                let step = if stroke.key == "up" { count - 1 } else { 1 };
                let next = (page.snapshot.selected + step) % count;
                self.plugin_action(&page, Action::Select(next), window, cx);
            }
            // GPUI sends Enter and Space to the focused command on key-up.
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}
