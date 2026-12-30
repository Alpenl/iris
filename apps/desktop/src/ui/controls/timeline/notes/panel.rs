//! A marker selector belongs to the loaded cut, not to the contents of a
//! timestamp. The transport shortcuts continue to step between distinct times.
mod actions;
mod render;

use super::{Desktop, Markers};
use crate::progress::markers::Format;
use gpui::{Context, FocusHandle, KeyDownEvent, WeakFocusHandle, Window};
use iris_app::{resume::TimeMarker, shortcuts::Content};
use iris_base::rt::CancelToken;
use std::{rc::Rc, sync::Arc, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    Previous,
    Next,
    Jump,
    Scope,
    Format,
    Copy,
    Save,
    Retry,
    Discard,
    Close,
}

const RECOVER: &[Button] = &[Button::Retry, Button::Discard, Button::Close];
const ACTIONS: &[Button] = &[
    Button::Previous,
    Button::Next,
    Button::Jump,
    Button::Scope,
    Button::Format,
    Button::Copy,
    Button::Save,
    Button::Close,
];

pub(super) struct Panel {
    previous: Option<WeakFocusHandle>,
    document: FocusHandle,
    buttons: Vec<(Button, FocusHandle)>,
    selected: Option<String>,
    format: Format,
    all: bool,
    chapters: Arc<[Duration]>,
    status: &'static str,
    busy: bool,
    token: CancelToken,
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

impl Panel {
    fn neighbor<'a>(&self, items: &'a Markers, forward: bool) -> Option<&'a TimeMarker> {
        items.neighbor(self.selected.as_deref()?, forward)
    }

    fn allows(&self, action: Button, items: Option<&Markers>) -> bool {
        if action == Button::Close {
            return true;
        }
        if !self.buttons.iter().any(|(b, _)| *b == action) {
            return false;
        }
        let Some(items) = items.filter(|_| !self.busy) else {
            return false;
        };
        match action {
            Button::Previous | Button::Next => {
                self.neighbor(items, action == Button::Next).is_some()
            }
            Button::Jump => self
                .selected
                .as_deref()
                .is_some_and(|id| items.can_seek(id)),
            Button::Scope => self.selected.is_some(),
            Button::Discard => true,
            Button::Retry => items.items().len() < Markers::LIMIT,
            _ => self.selected.is_some() || (self.all && !self.chapters.is_empty()),
        }
    }

    /// Retired native actions must never address the next selection or format.
    fn rebind(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        let previous = self
            .buttons
            .iter()
            .find(|(_, f)| f.is_focused(window))
            .map(|(a, _)| *a);
        for (_, focus) in &mut self.buttons {
            *focus = cx.focus_handle();
        }
        if let Some(button) = previous {
            let focus = self
                .buttons
                .iter()
                .find(|(b, _)| *b == button)
                .map(|(_, f)| f);
            window.focus(focus.unwrap_or(&self.document), cx);
        }
        cx.notify();
    }
}

impl Desktop {
    pub(in crate::ui) fn marker_panel_open(&self) -> bool {
        self.timeline.notes.panel.is_some()
    }

    pub(in crate::ui) fn can_open_markers(&self) -> bool {
        !self.choosing
            && !self.reference_mode().preview()
            && self.source_playback.is_none()
            && matches!(self.shortcut_content(), Content::Video | Content::Audio)
            && !self.timeline.pressing()
            && !self.timeline.notes.pending
            && self.marker_cut().is_some_and(|cut| {
                self.timeline.notes.cut == Some(cut) && self.command_owner() == Some(cut.0.load)
            })
            && self
                .marker_access()
                .is_some_and(|access| access.markers_ready())
    }

    fn marker_chapters(&self) -> Arc<[Duration]> {
        self.timeline
            .info
            .as_ref()
            .filter(|info| {
                self.player
                    .state()
                    .chapter
                    .is_none_or(|c| c.count == info.chapters.len())
            })
            .map(|info| info.chapters.clone())
            .unwrap_or_default()
    }

    fn marker_panel_owns(&self, token: &CancelToken) -> bool {
        self.timeline
            .notes
            .panel
            .as_ref()
            .is_some_and(|p| p.token.same_token(token))
            && !token.is_cancelled()
    }

    pub(in crate::ui) fn begin_marker_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !window.is_window_active() || self.modal_open() || !self.can_open_markers() {
            return;
        }
        let Some(target) = self.current_progress() else {
            return;
        };
        let Some(read) = self
            .marker_access()
            .and_then(|access| access.load_markers(&self.player, target))
        else {
            return;
        };
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        let token = CancelToken::new();
        let panel = Panel {
            previous: window.focused(cx).map(|handle| handle.downgrade()),
            document: cx.focus_handle(),
            buttons: if self.timeline.notes.draft.is_some() {
                RECOVER
            } else {
                ACTIONS
            }
            .iter()
            .map(|&b| (b, cx.focus_handle()))
            .collect(),
            selected: None,
            format: Format::Markdown,
            all: false,
            chapters: Arc::default(),
            status: self
                .appearance
                .label("正在读取时间标记…", "Loading markers…"),
            busy: true,
            token: token.clone(),
        };
        window.focus(&panel.document, cx);
        self.timeline.notes.panel = Some(panel);
        cx.notify();
        // Reopen from the writer, even if this window had no markers when
        // playback began. A peer may have added some since then.
        cx.spawn_in(window, async move |view, cx| {
            let result = read.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.marker_panel_owns(&token) {
                    return;
                }
                let snapshot = result.ok().and_then(|row| {
                    let items = row.decode(target, &view.player)?;
                    Some((row, Rc::new(items)))
                });
                let Some((row, items)) = snapshot.filter(|_| view.can_open_markers()) else {
                    view.markers_changed(window, cx);
                    return;
                };
                let chapters = view.marker_chapters();
                let notes = &mut view.timeline.notes;
                let Some(panel) = &mut notes.panel else {
                    return;
                };
                panel.selected = items.items().first().map(|m| m.id.clone());
                panel.all = panel.selected.is_none();
                panel.chapters = chapters;
                panel.status = "";
                panel.busy = false;
                notes.pressed = None;
                notes.items = Some(items);
                notes.row = Some(row);
                cx.notify();
            });
        })
        .detach();
    }

    fn close_markers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.timeline.notes.panel.take() {
            let previous = panel
                .previous
                .as_ref()
                .and_then(WeakFocusHandle::upgrade)
                .filter(|handle| handle.is_rendered(window));
            window.focus(previous.as_ref().unwrap_or(&self.focus), cx);
            cx.notify();
        }
    }

    fn markers_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_markers(window, cx);
        self.message = Some(self.appearance.label(
            "标记或媒体已变化，请重新打开时间标记。",
            "The media or markers changed. Reopen time markers.",
        ));
        let same_cut = self.timeline.notes.cut == self.marker_cut();
        let draft = self.timeline.notes.draft.take();
        self.timeline.notes.cut = None;
        self.refresh_markers(cx);
        if same_cut {
            self.timeline.notes.draft = draft;
        }
    }

    fn marker_panel_action(&mut self, action: Button, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.timeline.notes.panel.as_ref() else {
            return;
        };
        if action == Button::Close {
            self.close_markers(window, cx);
            return;
        }
        let items = self.timeline_notes();
        if !window.is_window_active() || !panel.allows(action, items.as_deref()) {
            return;
        }
        if !self.can_open_markers() {
            self.markers_changed(window, cx);
            return;
        }
        let Some(items) = items else { return };
        let Some(panel) = self.timeline.notes.panel.as_mut() else {
            return;
        };
        match action {
            Button::Next | Button::Previous => {
                let Some(mark) = panel.neighbor(&items, action == Button::Next) else {
                    return;
                };
                panel.selected = Some(mark.id.clone());
                window.focus(&panel.document, cx);
            }
            Button::Scope => panel.all = !panel.all,
            Button::Format => {
                panel.format = match panel.format {
                    Format::Markdown => Format::Ffmetadata,
                    Format::Ffmetadata => Format::Markdown,
                }
            }
            Button::Discard => {
                self.timeline.notes.draft = None;
                self.close_markers(window, cx);
                self.message = Some(self.appearance.label(
                    "已放弃本窗待保存的标记。",
                    "Discarded this window’s pending marker.",
                ));
                return;
            }
            Button::Retry => {
                self.retry_marker(window, cx);
                return;
            }
            Button::Jump | Button::Copy | Button::Save => {
                self.submit_marker_action(action, window, cx);
                return;
            }
            Button::Close => return,
        }
        panel.status = "";
        panel.rebind(window, cx);
    }

    fn retry_marker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let notes = &self.timeline.notes;
        let (Some(cut), Some(draft), Some(row)) =
            (self.marker_cut(), notes.draft.clone(), notes.row.as_ref())
        else {
            return;
        };
        let Some(save) = self
            .marker_access()
            .and_then(|access| access.retry_marker(&self.player, cut.0, row, &draft))
        else {
            self.markers_changed(window, cx);
            return;
        };
        self.close_markers(window, cx);
        self.read_markers(cut, save, Some(draft), cx);
        self.message = Some(
            self.appearance
                .label("正在追加原位置的标记…", "Adding marker at original time…"),
        );
    }

    pub(in crate::ui) fn marker_panel_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.timeline.notes.panel else {
            return;
        };
        let key = &event.keystroke;
        let mods = key.modifiers;
        let plain = mods.number_of_modifiers() == 0;
        match key.key.as_str() {
            "tab" | "f6" if plain || (mods.shift && mods.number_of_modifiers() == 1) => {
                let mut cycle = vec![&panel.document];
                cycle.extend(panel.buttons.iter().filter_map(|(action, focus)| {
                    panel
                        .allows(*action, self.timeline.notes.items.as_deref())
                        .then_some(focus)
                }));
                let current = cycle.iter().position(|f| f.is_focused(window)).unwrap_or(0);
                let step = if mods.shift { cycle.len() - 1 } else { 1 };
                window.focus(cycle[(current + step) % cycle.len()], cx);
            }
            "escape" if !event.is_held => self.marker_panel_action(Button::Close, window, cx),
            "up" | "left" if plain => self.marker_panel_action(Button::Previous, window, cx),
            "down" | "right" if plain => self.marker_panel_action(Button::Next, window, cx),
            "enter" if plain && !event.is_held && panel.document.is_focused(window) => {
                self.marker_panel_action(Button::Jump, window, cx);
            }
            "c" if (mods.platform || mods.control)
                && mods.number_of_modifiers() == 1
                && !event.is_held =>
            {
                self.marker_panel_action(Button::Copy, window, cx);
            }
            "enter" | "space" if plain && !event.is_held => return, // native focused button
            _ => {}
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}
