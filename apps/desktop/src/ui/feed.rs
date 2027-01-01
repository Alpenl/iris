//! The sample is available only in ordinary windows. Neither
//! opening a view nor browsing its rows starts or replaces a playback queue.
mod clip;
mod draft;
mod favorites;
mod preview;
mod render;
mod signal;
mod transport;

use super::Desktop;
use clip::Trip;
use gpui::{
    Context, EntityId, FocusHandle, Global, KeyDownEvent, ListAlignment, ListOffset, ListState,
    Subscription, WeakFocusHandle, Window, px,
};
use iris_app::{
    Phase,
    feed::{Edit, Error, Feed, View},
};
use iris_base::rt::CancelToken;
use std::collections::{HashMap, HashSet};
pub(super) use transport::MediaTargets;

struct Reading {
    source: Feed,
    views: [View; 2],
    split: bool,
    active: usize,
}

#[derive(Default)]
struct History(HashMap<EntityId, Reading>);
impl Global for History {}

pub(super) struct Panel {
    reading: Reading,
    lists: [ListState; 2],
    focus: [FocusHandle; 2],
    buttons: Vec<FocusHandle>,
    prior: WeakFocusHandle,
    owner: CancelToken,
    favorites: HashSet<u64>,
    saving: bool,
    status: Option<&'static str>,
    trip: Option<Trip>,
    editor: Option<draft::Editor>,
    previews: [Option<preview::Preview>; 2],
    _activation: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    Split,
    Insert,
    Sort,
    More,
    Delete,
    Reorder,
    Expand,
    Save,
    Restore,
    Draft,
    Post,
    Audio,
    Next,
    Play,
    Back,
    Media,
    Close,
}

const BUTTONS: [Button; 17] = [
    Button::Split,
    Button::Insert,
    Button::Sort,
    Button::More,
    Button::Delete,
    Button::Reorder,
    Button::Expand,
    Button::Save,
    Button::Restore,
    Button::Draft,
    Button::Post,
    Button::Audio,
    Button::Next,
    Button::Play,
    Button::Back,
    Button::Media,
    Button::Close,
];

impl Reading {
    fn remember_top(&mut self, lane: usize, offset: ListOffset) {
        self.views[lane].remember_top(&self.source, offset.item_ix, offset.offset_in_item.into());
    }

    fn toggle_split(&mut self, right_scroll: ListOffset) {
        // A hidden list no longer receives scroll updates. Capture its
        // last visible occurrence before edits can rebase either pane.
        if self.split {
            self.remember_top(1, right_scroll);
        }
        self.split = !self.split;
        self.active = usize::from(self.split);
    }

    fn edit(&mut self, edit: Edit) -> Result<(), Error> {
        self.source
            .edit(self.source.version(), edit, &mut self.views)?;
        // Reversing puts the old first visible row *below* the cursor.
        // The active list gets keyboard focus back. Keep that occurrence
        // mounted, without scrolling the other pane away from its anchor.
        if edit == Edit::Reverse {
            let view = &mut self.views[self.active];
            if let Some(index) = self.source.index(view.selected())
                && view.top(&self.source).is_none_or(|(top, _)| top != index)
            {
                view.remember_top(&self.source, index, 0.);
            }
        }
        Ok(())
    }

    // Resolve after the edit: removing a row can move the active descendant
    // and switching panes can change which list is visible.
    fn list_focus_after(&self, action: Button) -> Option<usize> {
        match action {
            Button::Split
            | Button::Insert
            | Button::Sort
            | Button::More
            | Button::Delete
            | Button::Reorder
            | Button::Expand
            | Button::Save
            | Button::Restore
            | Button::Next
            | Button::Post
            | Button::Audio => {
                let lane = self.active;
                if lane != 0 && !self.split {
                    return None;
                }
                self.views.get(lane)?.locator(&self.source)?;
                Some(lane)
            }
            // The editor, clip controls and window have their own focus rules.
            Button::Draft | Button::Play | Button::Back | Button::Media | Button::Close => None,
        }
    }
}

impl Panel {
    fn disabled(&self, button: Button) -> bool {
        (self.saving && matches!(button, Button::Audio | Button::Post))
            || (button == Button::Play && self.trip.as_ref().is_some_and(|t| t.id().is_none()))
    }
    fn count(&self) -> usize {
        if self.reading.split { 2 } else { 1 }
    }
    fn handles(&self) -> Vec<&FocusHandle> {
        self.focus[..self.count()]
            .iter()
            .chain(
                self.buttons
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| {
                        !self.disabled(BUTTONS[*i])
                            && (BUTTONS[*i] != Button::Back || self.trip.is_some())
                    })
                    .map(|(_, handle)| handle),
            )
            .collect()
    }
    fn capture(&mut self) {
        for i in 0..self.count() {
            self.reading
                .remember_top(i, self.lists[i].logical_scroll_top());
        }
    }
    fn scroll(&self, i: usize) {
        if let Some((item_ix, offset)) = self.reading.views[i].top(&self.reading.source) {
            self.lists[i].scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(offset),
            });
        }
    }
    fn reveal(&self, i: usize, index: usize) {
        if self.lists[i].bounds_for_item(index).is_some() {
            self.lists[i].scroll_to_reveal_item(index);
        } else {
            self.lists[i].scroll_to(ListOffset {
                item_ix: index,
                offset_in_item: px(0.),
            });
        }
    }
    fn edit(&mut self, edit: Edit, appearance: super::kit::Appearance) {
        self.capture();
        let read = &mut self.reading;
        let old = read.source.rows().len();
        let removed = if let Edit::Remove(id) = edit {
            read.source.index(id)
        } else {
            None
        };
        if let Err(error) = read.edit(edit) {
            self.status = Some(if error == Error::Limit {
                appearance.label(
                    "已达到示例列表的数量限制",
                    "The sample list has reached its limit",
                )
            } else {
                appearance.label(
                    "列表已更新，请重新选择",
                    "The list has changed. Select a row again.",
                )
            });
            return;
        }
        let len = read.source.rows().len();
        for list in &self.lists {
            match edit {
                Edit::More => list.splice(old..old, len - old),
                Edit::Prepend => list.splice(0..0, 1),
                Edit::Remove(_) => {
                    if let Some(i) = removed {
                        list.splice(i..i + 1, 0)
                    }
                }
                Edit::Reverse => list.reset(len),
                Edit::SwapAttachments => {}
            }
        }
        for i in 0..2 {
            self.scroll(i);
        }
        if matches!(edit, Edit::Remove(_)) && self.reading.views.iter().any(|v| v.displaced) {
            self.status = Some(appearance.label(
                "原条目已移除，已定位邻近条目，保存的位置未更改",
                "The row was removed. Moved to a nearby row without changing your saved position.",
            ));
        } else if edit == Edit::Prepend {
            self.status = Some(appearance.label(
                "顶部已新增一条，原阅读位置已保留",
                "Added a row at the top. Kept your reading position.",
            ));
        } else if edit == Edit::More {
            self.status = Some(appearance.label("已加载更多条目", "Loaded more rows"));
        }
    }
}

impl Desktop {
    fn owns_feed(&self) -> bool {
        self.mode == crate::startup::Mode::Normal
            && self
                .profile
                .as_ref()
                .zip(self.feed.as_ref())
                .is_some_and(|(client, panel)| {
                    !panel.owner.is_cancelled()
                        && panel
                            .reading
                            .source
                            .owns(client.profile_id(), client.session_id())
                })
    }

    fn feed_live(&self) -> bool {
        self.player.phase() != Phase::Closed && self.owns_feed()
    }

    pub(super) fn begin_feed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open()
            || self.choosing
            || self.mode != crate::startup::Mode::Normal
            || self.player.phase() == Phase::Closed
        {
            return;
        }
        let Some(client) = &self.profile else { return };
        let entity = cx.entity_id();
        let reading = cx
            .default_global::<History>()
            .0
            .remove(&entity)
            .filter(|r| r.source.owns(client.profile_id(), client.session_id()))
            .unwrap_or_else(|| {
                let source = Feed::new(client.profile_id(), client.session_id());
                Reading {
                    views: [View::new(&source), View::new(&source)],
                    source,
                    active: 0,
                    split: false,
                }
            });
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        self.gallery.cancel_drag(cx);
        let focus = [cx.focus_handle(), cx.focus_handle()];
        let prior = window
            .focused(cx)
            .unwrap_or_else(|| self.focus.clone())
            .downgrade();
        window.focus(&focus[reading.active], cx);
        let lists = std::array::from_fn(|_| {
            ListState::new(reading.source.rows().len(), ListAlignment::Top, px(144.))
        });
        let panel = Panel {
            reading,
            lists,
            focus,
            prior,
            owner: CancelToken::new(),
            buttons: BUTTONS.map(|_| cx.focus_handle()).into(),
            favorites: HashSet::new(),
            saving: false,
            status: None,
            trip: None,
            editor: None,
            previews: [None, None],
            _activation: cx.observe_window_activation(window, |host, window, cx| {
                if window.is_window_active() {
                    host.feed_favorites(None, cx);
                }
            }),
        };
        for i in 0..2 {
            panel.scroll(i);
        }
        self.feed = Some(panel);
        self.feed_favorites(None, cx);
        self.sync_feed_previews(window, cx);
        cx.notify();
    }

    /// Called by the window owner on teardown, including native close.
    pub(super) fn close_feed(&mut self, cx: &mut Context<Self>) {
        self.stop_clip(self.owns_feed(), cx);
        if let Some(panel) = self.feed.take() {
            panel.owner.cancel();
        }
        let entity = cx.entity_id();
        cx.default_global::<History>().0.remove(&entity);
    }

    fn dismiss_feed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.feed_live();
        self.stop_clip(current, cx);
        if let Some(mut panel) = self.feed.take() {
            panel.capture();
            panel.owner.cancel();
            for lane in 0..panel.previews.len() {
                panel.retire_preview(lane, window);
            }
            let entity = cx.entity_id();
            if current {
                cx.default_global::<History>()
                    .0
                    .insert(entity, panel.reading);
            } else {
                cx.default_global::<History>().0.remove(&entity);
            }
            window.focus(
                &panel.prior.upgrade().unwrap_or_else(|| self.focus.clone()),
                cx,
            );
            cx.notify();
        }
    }

    fn feed_action(&mut self, button: Button, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active()
            || !window.is_visible()
            || self.feed.as_ref().is_some_and(|p| p.editor.is_some())
        {
            return;
        }
        if button == Button::Close {
            return self.dismiss_feed(window, cx);
        }
        if !self.feed_live() {
            return;
        }
        let Some(p) = &mut self.feed else { return };
        if p.disabled(button) {
            return;
        }
        let lane = p.reading.active;
        let source = &p.reading.source;
        let view = &mut p.reading.views[lane];
        let Some(target) = view.locator(source) else {
            return;
        };
        p.status = None;
        match button {
            Button::Split => {
                p.reading.toggle_split(p.lists[1].logical_scroll_top());
                if p.reading.split {
                    p.scroll(1);
                }
            }
            Button::Insert => p.edit(Edit::Prepend, self.appearance),
            Button::Sort => p.edit(Edit::Reverse, self.appearance),
            Button::More => p.edit(Edit::More, self.appearance),
            Button::Delete => {
                p.edit(Edit::Remove(target.occurrence), self.appearance);
                if p.trip
                    .as_ref()
                    .is_some_and(|trip| p.reading.source.index(trip.occurrence()).is_none())
                {
                    self.stop_clip(true, cx);
                }
            }
            Button::Reorder => p.edit(Edit::SwapAttachments, self.appearance),
            Button::Expand => {
                let previous = view.expanded;
                view.expanded = (previous != Some(target.occurrence)).then_some(target.occurrence);
                for id in [previous, view.expanded].into_iter().flatten() {
                    if let Some(i) = source.index(id) {
                        p.lists[lane].remeasure_items(i..i + 1);
                    }
                }
            }
            Button::Save => {
                view.save(source);
                p.status = Some(self.appearance.label(
                    "已记住此视图的条目和附件",
                    "Saved the post and audio in this view",
                ));
            }
            Button::Restore => match view.restore(source) {
                Ok(i) => p.reveal(lane, i),
                Err(_) => p.status = Some(self.appearance.label(
                    "定位不存在或原条目已移除，请重新选择",
                    "No saved position, or the original row has been removed. Select a row again.",
                )),
            },
            Button::Post | Button::Audio => {
                let item = if button == Button::Post {
                    target.post
                } else {
                    target.attachment
                };
                let on = !p.favorites.contains(&item.object);
                self.feed_favorites(Some((item, on)), cx);
            }
            Button::Next => view.next_attachment(source),
            Button::Draft => self.open_feed_draft(window, cx),
            Button::Play => {
                if let Some(trip) = &p.trip {
                    if let Some(id) = trip.id() {
                        self.toggle_feed_clip(id, cx);
                    }
                } else {
                    self.begin_clip(window, cx);
                }
            }
            Button::Back => self.return_clip(window, cx),
            Button::Media => Self::dispatch_transport(cx),
            Button::Close => return,
        }
        if let Some(panel) = &self.feed
            && panel.editor.is_none()
            && let Some(active) = panel.reading.list_focus_after(button)
        {
            window.focus(&panel.focus[active], cx);
        }
        self.sync_feed_previews(window, cx);
        cx.notify();
    }

    pub(super) fn feed_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let k = &event.keystroke;
        let m = k.modifiers;
        if m.platform || m.control || m.alt {
            return;
        }
        if !self.feed_live() {
            if k.key == "escape" && !event.is_held {
                self.dismiss_feed(window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        if self
            .feed
            .as_ref()
            .is_some_and(|panel| panel.editor.is_some())
        {
            self.feed_draft_key(event, window, cx);
            return;
        }
        let Some(p) = &mut self.feed else { return };
        let name = k.key.as_str();
        if name == "f6" {
            let mut regions: Vec<_> = p.focus[..p.count()].iter().collect();
            let mut current = regions.iter().position(|f| f.is_focused(window));
            for mut range in [0..9, 9..BUTTONS.len()] {
                if range.clone().any(|i| p.buttons[i].is_focused(window)) {
                    current = Some(regions.len());
                }
                if let Some(i) = range.find(|&i| !p.disabled(BUTTONS[i])) {
                    regions.push(&p.buttons[i]);
                }
            }
            let n = regions.len();
            let next = (current.unwrap_or(n - 1) + if m.shift { n - 1 } else { 1 }) % n;
            window.focus(regions[next], cx);
            if next < p.count() {
                p.reading.active = next;
            }
            cx.notify();
        } else if name == "tab" {
            let handles = p.handles();
            let n = handles.len();
            let at = handles
                .iter()
                .position(|h| h.is_focused(window))
                .unwrap_or(n - 1);
            let next = (at + if m.shift { n - 1 } else { 1 }) % n;
            window.focus(handles[next], cx);
            if next < p.count() {
                p.reading.active = next;
            }
            cx.notify();
        } else if name == "escape" {
            if !event.is_held {
                if p.trip.is_some() {
                    self.return_clip(window, cx);
                } else {
                    self.dismiss_feed(window, cx);
                }
            }
        } else if let Some(i) = p.focus[..p.count()]
            .iter()
            .position(|h| h.is_focused(window))
        {
            p.reading.active = i;
            let source = &p.reading.source;
            let view = &mut p.reading.views[i];
            let index = source.index(view.selected()).unwrap_or_default();
            let Some(end) = source.rows().len().checked_sub(1) else {
                return;
            };
            let choice = match name {
                "up" => index.saturating_sub(1),
                "down" => (index + 1).min(end),
                "pageup" => index.saturating_sub(5),
                "pagedown" => (index + 5).min(end),
                "home" => 0,
                "end" => end,
                "left" | "right" => {
                    view.next_attachment(source);
                    index
                }
                "enter" | "space" => {
                    if !event.is_held {
                        if name == "enter"
                            && p.trip
                                .as_ref()
                                .is_some_and(|t| !t.matches(i, view.locator(source)))
                        {
                            p.status = Some(self.appearance.label(
                                "请先按 Esc 返回正在试听的条目，再播放其他附件",
                                "Press Esc to return to the current post before playing other audio",
                            ));
                            cx.notify();
                        } else {
                            self.feed_action(
                                if name == "enter" {
                                    Button::Play
                                } else {
                                    Button::Expand
                                },
                                window,
                                cx,
                            );
                        }
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                _ => return,
            };
            view.select(source.rows()[choice]);
            p.reveal(i, choice);
            self.sync_feed_previews(window, cx);
            cx.notify();
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_pane_returns_to_its_last_visible_repost_after_edits_in_the_other_pane() {
        let source = Feed::new(3, 5);
        let mut r = Reading {
            views: [View::new(&source), View::new(&source)],
            source,
            split: true,
            active: 1,
        };
        let row = r.source.rows()[7];
        assert_eq!(r.source.rows()[0].post, row.post);
        r.views[1].select(row);
        r.views[1].next_attachment(&r.source);
        let selected = r.views[1].locator(&r.source).unwrap();
        r.views[1].keep_draft(&r.source, selected, "右栏").unwrap();
        let offset = |item_ix, inset| ListOffset {
            item_ix,
            offset_in_item: px(inset),
        };
        // The scroll happened since the last edit. The other lane's top
        // has no information about it once the right lane is hidden.
        r.toggle_split(offset(7, 11.5));
        assert_eq!(r.list_focus_after(Button::Split), Some(0));
        r.edit(Edit::Prepend).unwrap();
        r.edit(Edit::Reverse).unwrap();
        r.edit(Edit::SwapAttachments).unwrap();
        r.toggle_split(offset(0, 0.));
        assert_eq!(r.list_focus_after(Button::Split), Some(1));
        assert_eq!(r.source.rows()[24].occurrence, row.occurrence);
        assert_eq!(r.views[1].top(&r.source), Some((24, 11.5)));
        assert_eq!(r.views[1].draft(&r.source, row), Some("右栏"));
        assert_eq!(r.views[0].draft(&r.source, row), None);
        assert_eq!(
            r.views[1].locator(&r.source).unwrap().attachment,
            selected.attachment
        );
        r.toggle_split(offset(24, 11.5));
        r.edit(Edit::Remove(row.occurrence)).unwrap();
        r.toggle_split(offset(0, 0.));
        assert_eq!(r.views[1].top(&r.source), Some((24, 0.)));
        assert_eq!(r.views[1].selected(), 7);
        assert!(r.views[1].displaced);
    }

    #[test]
    fn reverse_keeps_keyboard_target_visible_and_preserves_the_other_anchor() {
        for active in 0..2 {
            let source = Feed::new(3, 5);
            let mut r = Reading {
                views: [View::new(&source), View::new(&source)],
                source,
                split: true,
                active,
            };
            r.edit(Edit::More).unwrap();
            // End selects the last repost, several rows below the viewport's top.
            let other = 1 - active;
            r.views[other].remember_top(&r.source, 5, 7.5);
            r.views[active].remember_top(&r.source, 58, 12.);
            r.views[active].select(r.source.rows()[63]);
            r.views[active].next_attachment(&r.source);
            let target = r.views[active].locator(&r.source).unwrap();
            assert_eq!(target.occurrence, 64);
            assert_eq!(target.post, r.source.rows()[56].post);

            r.edit(Edit::Reverse).unwrap();
            assert_eq!(r.list_focus_after(Button::Sort), Some(active));
            assert_eq!(r.views[active].top(&r.source), Some((0, 0.)));
            assert_eq!(r.views[active].selected(), 64);
            assert_eq!(
                r.views[active].locator(&r.source).unwrap().attachment,
                target.attachment
            );
            assert_eq!(r.views[other].top(&r.source), Some((58, 7.5)));

            // An incremental update must not reset an inset. Nor should a
            // second reverse when the selected row is already the anchor.
            r.views[active].remember_top(&r.source, 0, 11.);
            r.edit(Edit::Prepend).unwrap();
            assert_eq!(r.views[active].top(&r.source), Some((1, 11.)));
            r.edit(Edit::Reverse).unwrap();
            assert_eq!(r.views[active].top(&r.source), Some((63, 11.)));
            assert_eq!(r.views[other].top(&r.source), Some((5, 7.5)));
        }
    }

    #[test]
    fn list_commands_return_focus_to_the_surviving_selection_in_the_active_pane() {
        let source = Feed::new(3, 5);
        let mut r = Reading {
            views: [View::new(&source), View::new(&source)],
            source,
            split: false,
            active: 0,
        };
        r.source
            .edit(r.source.version(), Edit::More, &mut r.views)
            .unwrap();
        assert_eq!(r.list_focus_after(Button::More), Some(0));
        assert_eq!(r.views[0].selected(), 1);
        r.active = 1;
        assert_eq!(r.list_focus_after(Button::More), None);
        r.split = true;
        assert_eq!(r.list_focus_after(Button::Split), Some(1));
        r.views[1].select(r.source.rows()[7]);
        r.views[1].save(&r.source);
        r.source
            .edit(r.source.version(), Edit::Remove(8), &mut r.views)
            .unwrap();
        assert_eq!(r.views[0].selected(), 1);
        assert_eq!(r.views[1].selected(), 9);
        assert!(r.views[1].restore(&r.source).is_err());
        for action in [
            Button::Restore,
            Button::Delete,
            Button::Expand,
            Button::Insert,
        ] {
            assert_eq!(r.list_focus_after(action), Some(1));
        }
        for action in [
            Button::Draft,
            Button::Back,
            Button::Play,
            Button::Media,
            Button::Close,
        ] {
            assert_eq!(r.list_focus_after(action), None);
        }
        r.source = Feed::new(3, 6);
        assert_eq!(r.list_focus_after(Button::Restore), None);
    }
}
