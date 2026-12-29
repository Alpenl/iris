//! A window-local snapshot of a confirmed load. No path, arbitrary metadata
//! or native frame handle survives in this dialog.
mod access;
mod export;
mod report;
mod scan;

use super::{ACCENT, Desktop, HOVER, LINE, SECONDARY, controls::command_button};
use crate::startup::Mode;
use access::Access;
use gpui::{
    ClipboardItem, Context, FocusHandle, KeyDownEvent, Role, ScrollHandle, WeakFocusHandle, Window,
    div, prelude::*, px, relative, rgb, rgba,
};
use iris_app::{
    LoadId, Phase,
    shortcuts::{Chord, Command, Focus, Route},
};
use iris_base::rt::CancelToken;
use iris_media::{Frame, Update};
use report::Captions;
use std::sync::Arc;

const PROMPT: &str = "仅复制或导出上方快照，不含文件名和路径。";
const READ_ONLY: &str = "当前模式仅可查看，复制和导出已停用。";

#[derive(Default)]
pub(super) struct Details {
    owner: Option<LoadId>,
    pixels: Option<(u32, u32)>,
    captions: Captions,
    dialog: Option<Dialog>,
}

impl Details {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn is_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn observe(&mut self, update: &Update) {
        if self.owner != Some(update.id) {
            self.clear();
            self.owner = Some(update.id);
        }
        let subtitles = &update.subtitles;
        self.captions =
            Captions::observed(&subtitles.tracks, subtitles.selected, subtitles.delay_ms);
        let frame = update.frame.as_ref();
        // A clock-only update keeps the last frame. A new opaque frame has
        // no exposed dimensions and must not inherit an earlier bitmap's.
        if frame.is_some() {
            self.pixels = if let Some(Frame::Bgra { width, height, .. }) = frame {
                Some((*width, *height))
            } else {
                None
            };
        }
    }
}

struct Dialog {
    access: Access,
    body: Arc<str>,
    previous: Option<WeakFocusHandle>,
    document: FocusHandle,
    close: FocusHandle,
    copy: FocusHandle,
    export: FocusHandle,
    scroll: ScrollHandle,
    status: &'static str,
    busy: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Close,
    Copy,
    Export,
}

impl Desktop {
    pub(super) fn details_available(&self) -> bool {
        self.details.owner.is_some()
            && self.details.owner == self.command_owner()
            && matches!(
                self.player.phase(),
                Phase::Playing | Phase::Paused | Phase::Ended
            )
    }

    pub(super) fn begin_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || !self.details_available() {
            return;
        }
        let Some(owner) = self.command_owner() else {
            return;
        };
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        let body = report::report(
            self.player.state(),
            self.details.pixels,
            self.video.layout(),
            self.details.captions,
        );
        let access = Access::new(owner, self.mode);
        let normal = access.normal;
        let dialog = Dialog {
            access,
            body: body.into(),
            previous: window.focused(cx).map(|handle| handle.downgrade()),
            document: cx.focus_handle(),
            close: cx.focus_handle(),
            copy: cx.focus_handle(),
            export: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            status: if normal { PROMPT } else { READ_ONLY },
            busy: false,
        };
        window.focus(&dialog.document, cx);
        self.details.dialog = Some(dialog);
        cx.notify();
    }

    fn share_details(&mut self, token: &CancelToken) -> Option<&mut Dialog> {
        if !self.details_available() {
            return None;
        }
        let owner = self.command_owner()?;
        self.details
            .dialog
            .as_mut()
            .filter(|dialog| dialog.access.permits(owner, self.mode, token))
    }

    fn detail_action(
        &mut self,
        action: Action,
        token: &CancelToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action == Action::Close {
            if let Some(dialog) = self
                .details
                .dialog
                .take_if(|dialog| dialog.access.token.same_token(token))
            {
                let previous = dialog
                    .previous
                    .as_ref()
                    .and_then(WeakFocusHandle::upgrade)
                    .filter(|handle| handle.is_rendered(window));
                window.focus(previous.as_ref().unwrap_or(&self.focus), cx);
                cx.notify();
            }
            return;
        }
        let Some(dialog) = self.share_details(token).filter(|dialog| !dialog.busy) else {
            return;
        };
        if action == Action::Copy {
            cx.write_to_clipboard(ClipboardItem::new_string(dialog.body.to_string()));
            dialog.status = "已复制媒体详情";
        } else {
            dialog.busy = true;
            dialog.status = "请选择新建 Iris.txt 的文件夹";
            let body = dialog.body.clone();
            self.export_details(token.clone(), body, window, cx);
        }
        cx.notify();
    }

    pub(super) fn details_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &self.details.dialog else {
            return;
        };
        let token = dialog.access.token.clone();
        let key = &event.keystroke;
        let m = key.modifiers;
        let focus = if dialog.document.is_focused(window) {
            Focus::Content
        } else {
            Focus::Button
        };
        let toggle =
            Chord::from_parts(&key.key, m.platform, m.control, m.alt, m.shift).is_ok_and(|chord| {
                self.keymap.resolve(self.shortcut_content(), focus, &chord)
                    == Route::Command(Command::ToggleInfo)
            });
        match key.key.as_str() {
            "tab" => {
                let all = [
                    &dialog.document,
                    &dialog.close,
                    &dialog.copy,
                    &dialog.export,
                ];
                let count = if dialog.access.normal && !dialog.busy && self.mode == Mode::Normal {
                    4
                } else {
                    2
                };
                let current = all[..count]
                    .iter()
                    .position(|focus| focus.is_focused(window))
                    .unwrap_or(0);
                let next = (current + if m.shift { count - 1 } else { 1 }) % count;
                window.focus(&all[next].clone(), cx);
            }
            "c" if (m.platform || m.control) && m.number_of_modifiers() == 1 => {
                if !event.is_held {
                    self.detail_action(Action::Copy, &token, window, cx);
                }
            }
            _ if key.key == "escape" || toggle => {
                if !event.is_held {
                    self.detail_action(Action::Close, &token, window, cx);
                }
            }
            _ => {
                let mut offset = dialog.scroll.offset();
                match key.key.as_str() {
                    "up" => offset.y += px(20.),
                    "down" => offset.y -= px(20.),
                    "pageup" => offset.y += px(100.),
                    "pagedown" => offset.y -= px(100.),
                    "home" => offset.y = px(0.),
                    "end" => offset.y = -dialog.scroll.max_offset().y,
                    _ => return, // Keep native focused button activation.
                }
                dialog.scroll.set_offset(offset);
                cx.notify();
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn details_overlay(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let dialog = self.details.dialog.as_ref()?;
        let normal = self.mode == Mode::Normal && dialog.access.normal;
        let button = |action: Action| {
            let (name, label, focus) = match action {
                Action::Close => ("details-close", "关闭", &dialog.close),
                Action::Copy => ("details-copy", "复制详情", &dialog.copy),
                Action::Export => ("details-export", "导出文本", &dialog.export),
            };
            let busy = dialog.busy && action != Action::Close;
            let token = dialog.access.token.clone();
            command_button(name, label, focus, cx, move |view, window, cx| {
                view.detail_action(action, &token, window, cx);
            })
            .border_1()
            .border_color(rgb(LINE))
            .px(px(10.))
            .py(px(5.))
            .when(action == Action::Export, |b| {
                b.bg(rgb(ACCENT)).text_color(rgb(0x121212))
            })
            .when(busy, |b| {
                b.opacity(0.55)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .when(!busy, |b| {
                b.cursor_pointer()
                    .hover(|s| s.bg(rgb(HOVER)).text_color(rgb(0xffffff)))
            })
            .focus_visible(|v| v.border_color(rgb(0xffffff)))
            .child(label)
        };
        let text = dialog.body.to_string();
        let content = div()
            .id(&dialog.document)
            .track_focus(&dialog.document)
            .role(Role::Document)
            .accessibility_id("details-body")
            .aria_label("媒体详情快照")
            .aria_value(text.clone())
            .track_scroll(&dialog.scroll)
            .overflow_y_scroll()
            .h(px(156.))
            .p(px(8.))
            .bg(rgb(0x101113))
            .border_1()
            .border_color(rgb(LINE))
            .focus_visible(|v| v.border_color(rgb(ACCENT)))
            .child(text);
        let status = if normal { dialog.status } else { READ_ONLY };
        let actions = div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .child(button(Action::Close))
            .when(normal, |row| {
                row.child(button(Action::Copy))
                    .child(button(Action::Export))
            });
        let card = div()
            .id(&dialog.close)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("details-dialog")
            .aria_label("媒体详情")
            .w(px(374.))
            .max_w(relative(0.96))
            .max_h(relative(0.96))
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .bg(rgb(0x191a1d))
            .border_1()
            .border_color(rgb(LINE))
            .child("媒体详情")
            .child(content)
            .child(
                div()
                    .id("details-status")
                    .role(Role::Status)
                    .aria_label(status)
                    .text_color(rgb(SECONDARY))
                    .text_size(px(12.))
                    .child(status),
            )
            .child(actions);
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .bg(rgba(0x00000066))
                .child(card),
        )
    }
}
