//! A window-local snapshot of a confirmed load. No path, arbitrary metadata
//! or native frame handle survives in this dialog.
mod access;
mod actions;
mod capture;
mod color;
mod export;
mod photo;
mod report;
mod scan;
mod stats;

use super::{ACCENT, Desktop, HOVER, LINE, SECONDARY, controls::command_button};
use crate::{
    platform::photo_actions::{CAN_TRASH, HAS_SYSTEM_ACTIONS, Photo},
    startup::Mode,
};
use access::Access;
use actions::Action;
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
use std::{path::PathBuf, sync::Arc};

const PROMPT: &str = "仅复制或导出上方快照，不含文件名和路径。";
const READ_ONLY: &str = "当前模式仅可查看，复制和导出已停用。";

#[derive(Default)]
pub(super) struct Details {
    owner: Option<LoadId>,
    pixels: Option<(u32, u32)>,
    pub(super) embedded_sensor: Option<(u32, u32)>,
    source_color: Option<Arc<iris_media::SourceColor>>,
    pending: Option<PathBuf>,
    photo: Option<Photo>,
    stats: stats::Received,
    media_stats: iris_media::PlaybackStats,
    show_stats: bool,
    capture: capture::Options,
    captions: Captions,
    dialog: Option<Dialog>,
}

impl Details {
    pub(super) fn clear(&mut self) {
        *self = Self {
            show_stats: self.show_stats,
            ..Self::default()
        };
    }

    pub(super) fn authorize_photo(&mut self, request: &iris_app::OpenRequest, mode: Mode) {
        self.clear();
        self.owner = Some(request.id());
        if mode == Mode::Normal && request.path().is_absolute() {
            self.pending = Some(request.path().to_owned());
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn observe(&mut self, update: &Update) {
        if self.owner != Some(update.id) {
            self.clear();
            self.owner = Some(update.id);
        }
        self.media_stats = update.stats;
        let subtitles = &update.subtitles;
        self.captions =
            Captions::observed(&subtitles.tracks, subtitles.selected, subtitles.delay_ms);
        let frame = update.frame.as_ref();
        if !update.state.still_image {
            self.pending = None;
            self.photo = None;
        }
        // A clock-only update keeps the last frame. A new opaque frame has
        // no exposed dimensions and must not inherit an earlier bitmap's.
        if frame.is_some() {
            self.stats.frame();
            self.embedded_sensor = update.embedded_sensor;
            self.pixels = if let Some(Frame::Bgra { width, height, .. }) = frame {
                Some((*width, *height))
            } else {
                None
            };
            // A gallery cursor, filename or opaque video surface is never a
            // grant. The decoder must supply the stamp of these exact pixels.
            self.photo = self
                .pending
                .take()
                .filter(|_| {
                    update.state.still_image
                        && self.embedded_sensor.is_none()
                        && !update.state.animated_image
                        && !update.state.animation_failed
                        && self.pixels.is_some()
                })
                .and_then(|path| Photo::decoded(&path, update.still_revision?));
        }
    }
}

struct Dialog {
    access: Access,
    body: Arc<str>,
    previous: Option<WeakFocusHandle>,
    document: FocusHandle,
    close: FocusHandle,
    buttons: Vec<(Action, FocusHandle)>,
    confirming: bool,
    saved_size: Option<(u32, u32)>,
    photo_save: Option<photo::SaveNotice>,
    scroll: ScrollHandle,
    status: &'static str,
    busy: bool,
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
        let mut body = report::report(
            self.player.state(),
            self.details.pixels,
            self.video.layout(),
            self.details.captions,
        );
        if let Some((width, height)) = self.details.embedded_sensor {
            body.push_str(&format!(
                "显示内容\tDNG 内嵌 JPEG 预览\n传感器尺寸\t{width} × {height} px\n"
            ));
        }
        if let Some(source) = self.details.source_color.as_deref() {
            color::append(&mut body, source);
        }
        let access = Access::new(owner, self.mode);
        let normal = access.normal;
        let photo = self.current_photo();
        if let Some(source) = photo {
            body.push_str(&format!(
                "原件后缀\t.{}\n原件大小\t{} 字节\n",
                source.extension(),
                source.size_bytes()
            ));
        }
        let screenshot = self.screenshot_available();
        let mut choices = Action::choices(
            normal,
            photo.is_some(),
            HAS_SYSTEM_ACTIONS,
            photo.is_some_and(Photo::can_trash),
            photo.is_some_and(Photo::can_set_wallpaper),
        );
        if screenshot {
            choices.extend([
                Action::CaptureFormat,
                Action::CaptureCaptions,
                Action::SaveFrame,
                Action::CopyFrame,
            ]);
        }
        let buttons = choices
            .into_iter()
            .map(|action| (action, cx.focus_handle()))
            .collect();
        let dialog = Dialog {
            access,
            body: body.into(),
            previous: window.focused(cx).map(|handle| handle.downgrade()),
            document: cx.focus_handle(),
            close: cx.focus_handle(),
            buttons,
            confirming: false,
            saved_size: None,
            photo_save: None,
            scroll: ScrollHandle::new(),
            status: if !normal {
                READ_ONLY
            } else if screenshot {
                "截图取点击时的画面。字幕开关只影响 Iris 叠加的字幕。"
            } else if photo.is_some() && !HAS_SYSTEM_ACTIONS && CAN_TRASH {
                "此平台支持复制像素、另存与 XDG 回收站，不支持文件剪贴板和壁纸设置。"
            } else if photo.is_some() && !HAS_SYSTEM_ACTIONS {
                "此平台仅支持复制预览像素和另存，不支持文件剪贴板、壁纸和回收站。"
            } else if photo.is_some() {
                "PNG 导出预览像素，另存原件会保留原始元数据。"
            } else {
                PROMPT
            },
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
        if !window.is_window_active() {
            return;
        }
        let Some(dialog) = self
            .share_details(token)
            .filter(|dialog| !dialog.busy && dialog.buttons.iter().any(|(a, _)| *a == action))
        else {
            return;
        };
        dialog.saved_size = None;
        if !matches!(action, Action::SaveOriginal | Action::SavePixels) {
            dialog.photo_save = None;
        }
        if action == Action::Copy {
            cx.write_to_clipboard(ClipboardItem::new_string(dialog.body.to_string()));
            dialog.status = "已复制媒体详情";
        } else if action == Action::Export {
            dialog.busy = true;
            dialog.status = "请选择新建 Iris.txt 的文件夹";
            let body = dialog.body.clone();
            self.export_details(token.clone(), body, window, cx);
        } else if matches!(
            action,
            Action::SaveFrame | Action::CopyFrame | Action::CaptureFormat | Action::CaptureCaptions
        ) {
            self.frame_action(action, token.clone(), window, cx);
        } else {
            self.photo_action(action, token.clone(), window, cx);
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
                let mut all = vec![&dialog.document, &dialog.close];
                if dialog.access.normal && !dialog.busy && self.mode == Mode::Normal {
                    all.extend(dialog.buttons.iter().map(|(_, handle)| handle));
                }
                let count = all.len();
                let current = all
                    .iter()
                    .position(|focus| focus.is_focused(window))
                    .unwrap_or(0);
                let next = (current + if m.shift { count - 1 } else { 1 }) % count;
                window.focus(all[next], cx);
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
        let button = |action: Action, focus: &FocusHandle| {
            let (name, label) = if dialog.confirming
                && !dialog.busy
                && !dialog.buttons.is_empty()
                && action == Action::Close
            {
                ("details-cancel", "取消")
            } else {
                self.details.capture.label(action)
            };
            let retry = dialog
                .photo_save
                .as_ref()
                .filter(|notice| notice.next(action).is_some());
            let busy = dialog.busy && action != Action::Close;
            let token = dialog.access.token.clone();
            command_button(name, label, focus, cx, move |view, window, cx| {
                view.detail_action(action, &token, window, cx);
            })
            .border_1()
            .border_color(rgb(LINE))
            .px(px(10.))
            .py(px(5.))
            .when_some(retry, |button, notice| {
                button.aria_description(notice.text.clone())
            })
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
        let title = if dialog.confirming {
            "确认照片操作"
        } else {
            "媒体详情"
        };
        let content = div()
            .id(&dialog.document)
            .track_focus(&dialog.document)
            .role(Role::Document)
            .accessibility_id("details-body")
            .aria_label(title)
            .aria_value(text.clone())
            .track_scroll(&dialog.scroll)
            .overflow_y_scroll()
            .h(px(if dialog.buttons.len() > 2 { 92. } else { 156. }))
            .min_h(px(40.))
            .p(px(8.))
            .bg(rgb(0x101113))
            .border_1()
            .border_color(rgb(LINE))
            .focus_visible(|v| v.border_color(rgb(ACCENT)))
            .child(text);
        let status = match (normal, dialog.saved_size) {
            (false, _) => READ_ONLY.to_owned(),
            (true, Some((w, h))) => format!("{} · {w} × {h} px", dialog.status),
            _ => dialog
                .photo_save
                .as_ref()
                .map_or_else(|| dialog.status.to_owned(), |notice| notice.text.clone()),
        };
        let row = || div().flex().flex_wrap().justify_end().gap(px(6.));
        let mut actions = Vec::new();
        let mut first = row().child(button(Action::Close, &dialog.close));
        if normal {
            for (action, handle) in dialog.buttons.iter().take(2) {
                first = first.child(button(*action, handle));
            }
        }
        actions.push(first);
        if normal && let Some(more) = dialog.buttons.get(2..) {
            for buttons in more.chunks(3) {
                let mut next = row();
                for (action, handle) in buttons {
                    next = next.child(button(*action, handle));
                }
                actions.push(next);
            }
        }
        let card = div()
            .id(&dialog.close)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("details-dialog")
            .aria_label(title)
            .w(px(408.))
            .max_w(relative(0.96))
            .max_h(relative(0.96))
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .bg(rgb(0x191a1d))
            .border_1()
            .border_color(rgb(LINE))
            .child(title)
            .child(content)
            .child(
                div()
                    .id("details-status")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .text_color(rgb(SECONDARY))
                    .text_size(px(12.))
                    .child(status),
            )
            .children(actions);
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

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::Player;

    #[test]
    fn an_open_request_grants_no_photo_action_before_matching_still_delivery() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("example.png");
        let mut model = Player::default();
        let request = model.open(path.clone()).unwrap();
        let mut details = Details::default();
        details.authorize_photo(&request, Mode::Normal);
        assert_eq!(details.owner, Some(request.id()));
        assert_eq!(details.pending.as_deref(), Some(path.as_path()));
        assert!(details.photo.is_none());
        let next = model.open(path).unwrap();
        details.authorize_photo(&next, Mode::Safe);
        assert_eq!(details.owner, Some(next.id()));
        assert!(details.pending.is_none());
        assert!(details.photo.is_none());
        #[cfg(feature = "devtools")]
        for mode in [Mode::Private, Mode::Probe] {
            details.authorize_photo(&next, mode);
            assert!(details.pending.is_none());
            assert!(details.photo.is_none());
        }
        details.clear();
        assert!(details.owner.is_none());
    }
}
