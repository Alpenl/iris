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

use super::{
    Desktop,
    controls::command_button,
    kit::{self, Appearance, ButtonSize, ButtonStyle, ButtonVariant, Glyph},
};
use crate::{
    platform::photo_actions::{CAN_TRASH, HAS_SYSTEM_ACTIONS, Photo},
    startup::Mode,
};
use access::Access;
use actions::Action;
use gpui::{
    ClipboardItem, Context, Div, FocusHandle, FontWeight, KeyDownEvent, Role, ScrollHandle,
    WeakFocusHandle, Window, div, prelude::*, px, relative, rgba,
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

enum PhotoSource {
    Pending(PathBuf),
    Decoded(Photo),
}

#[derive(Default)]
pub(super) struct Details {
    owner: Option<LoadId>,
    pixels: Option<(u32, u32)>,
    pub(super) embedded_sensor: Option<iris_media::EmbeddedSensor>,
    full_size: Option<(u32, u32)>,
    source_color: Option<Arc<iris_media::SourceColor>>,
    photo_source: Option<PhotoSource>,
    stats: stats::Received,
    media_stats: iris_media::PlaybackStats,
    show_stats: bool,
    capture: capture::Options,
    captions: Captions,
    dialog: Option<Dialog>,
}

impl Details {
    pub(super) fn apply_preferences(&mut self, prefs: &iris_data::config::Preferences) {
        self.capture.apply_preferences(prefs);
    }

    pub(super) fn clear(&mut self) {
        *self = Self {
            show_stats: self.show_stats,
            capture: self.capture.clone(),
            ..Self::default()
        };
    }

    pub(super) fn authorize_photo(&mut self, request: &iris_app::OpenRequest, mode: Mode) {
        self.clear();
        self.owner = Some(request.id());
        if mode == Mode::Normal && request.path().is_absolute() {
            self.photo_source = Some(PhotoSource::Pending(request.path().to_owned()));
        }
    }

    fn photo(&self) -> Option<&Photo> {
        match self.photo_source.as_ref()? {
            PhotoSource::Pending(_) => None,
            PhotoSource::Decoded(photo) => Some(photo),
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
        if !update.state.still_image || update.state.animated_image || update.state.animation_failed
        {
            self.photo_source = None;
        }
        // A clock-only update keeps the last frame. A new opaque frame has
        // no exposed dimensions and must not inherit an earlier bitmap's.
        if frame.is_some() {
            self.stats.frame();
            self.embedded_sensor = update.embedded_sensor;
            self.full_size = update.full_size;
            self.pixels = if let Some(Frame::Bgra { width, height, .. }) = frame {
                Some((*width, *height))
            } else {
                None
            };
            // Only the first still may bind the request. Rotations and flips
            // deliver new pixels but cannot grant a different file or revive
            // an original revoked by a successful move to the system trash.
            let revision = update
                .still_revision
                .filter(|_| self.embedded_sensor.is_none() && self.pixels.is_some());
            self.photo_source = match (self.photo_source.take(), revision) {
                (Some(PhotoSource::Pending(path)), Some(stamp)) => {
                    Photo::decoded(&path, stamp).map(PhotoSource::Decoded)
                }
                (Some(PhotoSource::Decoded(photo)), Some(stamp)) if photo.revision() == stamp => {
                    Some(PhotoSource::Decoded(photo))
                }
                _ => None,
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
    buttons: Vec<(Action, FocusHandle)>,
    confirming: bool,
    saved_size: Option<(u32, u32)>,
    photo_save: Option<photo::SaveNotice>,
    scroll: ScrollHandle,
    status: &'static str,
    busy: bool,
}

type Control = (Action, FocusHandle);

impl Dialog {
    /// Copying and exporting act on the whole text and sit beside its title.
    /// The other actions follow below.
    fn split(&self) -> (&[Control], &[Control]) {
        let header = self
            .buttons
            .iter()
            .take_while(|(action, _)| matches!(action, Action::Copy | Action::Export))
            .count();
        self.buttons.split_at(header)
    }
}

impl Desktop {
    /// Compact real-time media summary for wide titlebars. Only observed
    /// backend/frame properties are included; never invents codec/fps strings.
    pub(in crate::ui) fn titlebar_media_info(&self) -> Option<String> {
        if !self.details_available() {
            return None;
        }
        let mut parts = Vec::with_capacity(3);
        if let Some((w, h)) = self.details.full_size.or(self.details.pixels) {
            parts.push(format!("{w}×{h}"));
        }
        if let Some(color) = self.details.source_color.as_deref() {
            if let Some(fmt) = color.pixel_format {
                parts.push(fmt.to_owned());
            }
            if matches!(
                color.transfer,
                Some("pq" | "hlg" | "smpte2084" | "arib-std-b67")
            ) {
                parts.push("HDR".to_owned());
            }
        }
        if !self.player.state().still_image
            && let Some(rate) = self.details.stats.rate()
            && rate.is_finite()
            && rate >= 1.
        {
            parts.push(format!("{rate:.0}fps"));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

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
        if let Some((width, height)) = self.details.full_size {
            body.push_str(&format!("原图尺寸\t{width} × {height} px\n"));
        }
        if let Some(sensor) = self.details.embedded_sensor {
            let (width, height) = sensor.size;
            let format = sensor.format.label();
            body.push_str(&format!(
                "显示内容\t{format} 内嵌 JPEG 预览\n传感器尺寸\t{width} × {height} px\n"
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
                Action::CopyFrame,
                Action::SaveFrame,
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
            dialog.status = "已复制媒体信息";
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
                let mut all = vec![&dialog.document];
                if dialog.access.normal && !dialog.busy && self.mode == Mode::Normal {
                    let (header, footer) = dialog.split();
                    all.extend(header.iter().map(|(_, handle)| handle));
                    all.push(&dialog.close);
                    all.extend(footer.iter().map(|(_, handle)| handle));
                } else {
                    all.push(&dialog.close);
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
        // Host-controlled confirmation dialogs always keep the host appearance
        // so workspace overrides cannot disguise security or trash prompts.
        let a = if dialog.confirming {
            self.appearance
        } else {
            self.workspace_appearance(cx)
        };
        let t = a.tokens();
        let button = |action: Action, focus: &FocusHandle| {
            // Once an operation runs or has failed there is nothing to cancel.
            let (name, label) = if action == Action::Close
                && dialog.confirming
                && !dialog.busy
                && !dialog.buttons.is_empty()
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
            let variant = match action {
                Action::SaveFrame | Action::ConfirmFile | Action::ConfirmWallpaper => {
                    ButtonVariant::Primary
                }
                Action::ConfirmTrash => ButtonVariant::Danger,
                Action::Copy | Action::Export => ButtonVariant::Ghost,
                Action::CaptureFormat | Action::CaptureCaptions => ButtonVariant::Chip,
                _ => ButtonVariant::Secondary,
            };
            let selected = action == Action::CaptureCaptions && self.details.capture.captions;
            let size = if dialog.confirming {
                ButtonSize::Md
            } else {
                ButtonSize::Sm
            };
            kit::style_button(
                command_button(name, label, focus, cx, move |view, window, cx| {
                    view.detail_action(action, &token, window, cx);
                }),
                ButtonStyle::new(variant, size)
                    .selected(selected)
                    .busy(busy),
                t,
            )
            .when_some(retry, |button, notice| {
                button.aria_description(notice.text.clone())
            })
            .when(busy, |b| {
                b.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .child(label)
        };

        let title = if dialog.confirming {
            "确认照片操作"
        } else {
            "媒体信息"
        };
        // The frame shows only under keyboard focus.
        let document = div()
            .id(&dialog.document)
            .track_focus(&dialog.document)
            .role(Role::Document)
            .accessibility_id("details-body")
            .aria_label(title)
            .aria_value(dialog.body.to_string())
            .track_scroll(&dialog.scroll)
            .overflow_y_scroll()
            .flex_shrink_1()
            .min_h_0()
            .flex()
            .flex_col()
            .border_1()
            .border_color(rgba(0))
            .focus_visible(move |v| v.border_color(t.line_strong));

        let status = match (normal, dialog.saved_size) {
            (false, _) => READ_ONLY.to_owned(),
            (true, Some((w, h))) => format!("{} · {w} × {h} px", dialog.status),
            _ => dialog
                .photo_save
                .as_ref()
                .map_or_else(|| dialog.status.to_owned(), |notice| notice.text.clone()),
        };
        let status = (!status.is_empty()).then(|| {
            div()
                .id("details-status")
                .role(Role::Status)
                .aria_label(status.clone())
                .w_full()
                .flex_none()
                .text_size(t.text_xs)
                .line_height(relative(1.5))
                .text_color(if dialog.saved_size.is_some() {
                    t.text
                } else {
                    t.text_dim
                })
                .child(status)
        });

        let card = kit::modal_card(
            &dialog.close,
            title,
            (420. * t.ui_scale).min(520.),
            (520. * t.ui_scale).round(),
            false,
            t,
        )
        .accessibility_id("details-dialog")
        .font_family(a.font())
        .text_color(t.text);
        let card = if dialog.confirming {
            // The question itself is the title.
            let mut lines = dialog.body.lines();
            let question = lines.next().unwrap_or_default().to_owned();
            card.p(px(20.))
                .gap(px(14.))
                .child(
                    document
                        .mx(px(-9.))
                        .px(px(8.))
                        .py(px(4.))
                        .gap(px(6.))
                        .rounded(t.r_sm)
                        .child(
                            div()
                                .w_full()
                                .flex_none()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(t.text_lg)
                                .child(question),
                        )
                        .children(lines.map(|line| {
                            div()
                                .w_full()
                                .flex_none()
                                .text_size(t.text_sm)
                                .line_height(relative(1.5))
                                .text_color(t.text_dim)
                                .child(line.to_owned())
                        })),
                )
                .children(status)
                .child(
                    kit::hstack(8.)
                        .flex_none()
                        .justify_end()
                        .child(button(Action::Close, &dialog.close))
                        .children(
                            dialog
                                .buttons
                                .iter()
                                .filter(|_| normal)
                                .map(|(action, focus)| button(*action, focus)),
                        ),
                )
        } else {
            let (header, footer) = if normal {
                dialog.split()
            } else {
                (&[][..], &[][..])
            };
            let token = dialog.access.token.clone();
            let close = kit::style_icon_button(
                command_button(
                    "details-close",
                    "关闭",
                    &dialog.close,
                    cx,
                    move |view, window, cx| {
                        view.detail_action(Action::Close, &token, window, cx);
                    },
                ),
                Glyph::Close,
                false,
                false,
                false,
                t,
            );
            let actions = kit::hstack(2.)
                .flex_none()
                .children(header.iter().map(|(action, focus)| button(*action, focus)))
                .child(close);
            // Settings of a screenshot stay apart from the buttons taking one.
            let (options, others): (Vec<_>, Vec<_>) = footer.iter().partition(|(action, _)| {
                matches!(action, Action::CaptureFormat | Action::CaptureCaptions)
            });
            let row = if options.is_empty() {
                // Photo actions are equals, so they share an even grid.
                div()
                    .grid()
                    .grid_cols(3)
                    .children(others.iter().map(|(action, focus)| button(*action, focus)))
            } else {
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .child(
                        kit::hstack(6.)
                            .mr_auto()
                            .children(options.iter().map(|(action, focus)| button(*action, focus))),
                    )
                    .children(others.iter().map(|(action, focus)| button(*action, focus)))
            };
            card.child(kit::modal_header(
                None,
                title,
                None,
                Some(actions.into_any_element()),
                t,
            ))
            .child(
                document
                    .px(px(15.))
                    .py(px(12.))
                    .gap(px(7.))
                    .children(details_rows(&dialog.body, a)),
            )
            .child(
                kit::modal_footer(t)
                    .children(status)
                    .when(!footer.is_empty(), |v| v.child(row.w_full().gap(t.sp_2))),
            )
        };
        Some(
            kit::modal_backdrop("details-backdrop", px(0.), t)
                .on_pinch(|_, _, cx| cx.stop_propagation())
                .child(card),
        )
    }
}

fn details_rows(body: &str, a: Appearance) -> Vec<Div> {
    let t = a.tokens();
    parse_detail_lines(body)
        .into_iter()
        .enumerate()
        .map(|(index, line)| match line {
            DetailLine::Pair(key, value) => div()
                .w_full()
                .flex_none()
                .flex()
                .items_baseline()
                .justify_between()
                .gap(t.sp_3)
                .text_size(t.text_sm)
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_color(t.text_dim)
                        .child(key.to_owned()),
                )
                .child(
                    kit::ellipsis_text(value.to_owned())
                        .flex_1()
                        .text_right()
                        .when(!value.chars().any(|c| c >= '\u{2e80}'), |v| {
                            v.font_family(a.mono())
                        })
                        .text_color(t.text),
                ),
            DetailLine::Heading(heading) => div()
                .w_full()
                .flex_none()
                .when(index > 0, |d| {
                    d.mt(px(4.)).pt(px(10.)).border_t_1().border_color(t.line)
                })
                .text_size(t.text_xs)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_dim)
                .child(heading.to_owned()),
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
enum DetailLine<'a> {
    Heading(&'a str),
    Pair(&'a str, &'a str),
}

fn parse_detail_lines(body: &str) -> Vec<DetailLine<'_>> {
    let mut out = Vec::new();
    for (index, raw) in body.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if index == 0 && line == "Iris" {
            continue;
        }
        if let Some((key, value)) = raw.split_once('\t') {
            out.push(DetailLine::Pair(key, value));
        } else {
            out.push(DetailLine::Heading(line));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::Player;

    #[test]
    fn photo_transfer_after_rotation_keeps_the_original_only_for_the_same_file() {
        use iris_base::fs_util::{FileStamp, new_file::NewFile};
        use std::{fs, sync::mpsc, time::Duration};

        // A 2×1 uncompressed BMP with two different pixels and row padding.
        let mut bytes = vec![0; 54];
        bytes[..2].copy_from_slice(b"BM");
        bytes[2] = 62;
        bytes[10] = 54;
        bytes[14] = 40;
        bytes[18] = 2;
        bytes[22] = 1;
        bytes[26] = 1;
        bytes[28] = 24;
        bytes.extend_from_slice(&[1, 2, 3, 4, 5, 6, 0, 0]);
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let path = root.join("photo.BMP");
        fs::write(&path, &bytes).unwrap();
        let mut model = Player::default();
        let request = model.open(path.clone()).unwrap();
        let mut details = Details::default();
        details.authorize_photo(&request, Mode::Normal);
        let (tx, rx) = mpsc::sync_channel(1);
        let playback = iris_media::Playback::start(request.id(), path.clone(), 0, move || {
            let _ = tx.try_send(());
        })
        .unwrap();
        let receive = || {
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            playback.take().unwrap().unwrap()
        };
        let first = receive();
        assert!(model.observe(first.id, first.state));
        details.observe(&first);
        assert!(details.photo().is_some());
        let rotate = iris_app::Action::Video(iris_app::VideoAction::RotateClockwise);
        playback.send(model.command(rotate).unwrap()).unwrap();
        let mut rotated = receive();
        playback.shutdown().unwrap();
        assert!(model.observe(rotated.id, rotated.state));
        details.observe(&rotated);
        assert_eq!(details.pixels, Some((1, 2)));
        let original = details.photo().expect("rotating lost the original");
        let cancel = CancelToken::new();
        let copy = root.join(original.save_name(false, 1));
        original
            .save_original(NewFile::selected(&copy).unwrap(), &cancel)
            .unwrap();
        assert_eq!(fs::read(&copy).unwrap(), bytes);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let Some(Frame::Bgra {
            width,
            height,
            bgra,
        }) = &rotated.frame
        else {
            panic!("expected rotated bitmap");
        };
        let encoded =
            crate::platform::photo_actions::png(original, *width, *height, bgra, &cancel).unwrap();
        let png = image::load_from_memory(&encoded).unwrap().to_rgba8();
        assert_eq!(png.dimensions(), (1, 2));
        assert_eq!(png.as_raw(), &[3, 2, 1, 255, 6, 5, 4, 255]);
        // A same-size copy is a different file. Neither a mismatched frame
        // nor a delayed frame with the old stamp may reauthorize the source.
        rotated.still_revision = FileStamp::read(&copy).unwrap();
        details.observe(&rotated);
        assert!(details.photo_source.is_none());
        details.observe(&first);
        assert!(details.photo_source.is_none());
        details.authorize_photo(&request, Mode::Safe);
        details.observe(&first);
        assert!(details.photo_source.is_none());
        details.authorize_photo(&request, Mode::Normal);
        details.observe(&first);
        details.photo_source = None;
        details.observe(&first);
        assert!(details.photo_source.is_none());
    }

    #[test]
    fn an_open_request_grants_no_photo_action_before_matching_still_delivery() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("example.png");
        let mut model = Player::default();
        let request = model.open(path.clone()).unwrap();
        let mut details = Details::default();
        details.authorize_photo(&request, Mode::Normal);
        assert_eq!(details.owner, Some(request.id()));
        assert!(matches!(&details.photo_source, Some(PhotoSource::Pending(p)) if p == &path));
        assert!(details.photo().is_none());
        let next = model.open(path).unwrap();
        details.authorize_photo(&next, Mode::Safe);
        assert_eq!(details.owner, Some(next.id()));
        assert!(details.photo_source.is_none());
        assert!(details.photo().is_none());
        #[cfg(feature = "devtools")]
        for mode in [Mode::Private, Mode::Probe] {
            details.authorize_photo(&next, mode);
            assert!(details.photo_source.is_none());
            assert!(details.photo().is_none());
        }
        details.clear();
        assert!(details.owner.is_none());
    }

    #[test]
    fn parse_detail_lines_splits_pairs_and_headings() {
        let body =
            "Iris\n类型\t视频\n画面尺寸\t1920 × 1080 px\n视频源参数（解码器报告）\n原色\tBT.709\n";
        assert_eq!(
            parse_detail_lines(body),
            vec![
                DetailLine::Pair("类型", "视频"),
                DetailLine::Pair("画面尺寸", "1920 × 1080 px"),
                DetailLine::Heading("视频源参数（解码器报告）"),
                DetailLine::Pair("原色", "BT.709"),
            ]
        );
    }
}
