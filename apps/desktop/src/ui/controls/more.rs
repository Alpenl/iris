//! The playback menu holds every action that does not earn a place in the
//! dock. It also takes in the dock buttons that a narrow window cannot fit.
use super::{Desktop, DockVisibility, chapters, command_button};
use crate::ui::{
    kit::{self, Appearance, Glyph},
    video,
};
use gpui::{
    Bounds, Context, Div, FocusHandle, KeyDownEvent, Pixels, Role, ScrollHandle, SharedString,
    Stateful, Window, div, prelude::*, px,
};
use iris_app::{AbLoop, Action, LoadId, VideoAction, shortcuts::Command};
use iris_media::VideoAspect;
use std::{cell::Cell, rc::Rc};

const WIDTH: f32 = 236.;

pub(in crate::ui) struct More {
    button: FocusHandle,
    anchor: Rc<Cell<Bounds<Pixels>>>,
    panel: Option<Rc<Panel>>,
}

struct Panel {
    owner: LoadId,
    rows: Vec<(Item, FocusHandle)>,
    scroll: ScrollHandle,
}

impl More {
    pub(in crate::ui) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            button: cx.focus_handle().tab_index(6).tab_stop(true),
            anchor: Rc::default(),
            panel: None,
        }
    }

    pub(in crate::ui) fn is_open(&self) -> bool {
        self.panel.is_some()
    }

    pub(in crate::ui) fn button(&self) -> &FocusHandle {
        &self.button
    }

    pub(in crate::ui) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        if let Some(panel) = self.panel.take() {
            if panel.rows.iter().any(|(_, focus)| focus.is_focused(window)) {
                window.focus(&self.button, cx);
            }
            cx.notify();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Subtitles,
    Audio,
    Speed,
    Aspect(VideoAspect),
    Rotate,
    FlipHorizontal,
    FlipVertical,
    Screenshot,
    Jump,
    PrevChapter,
    NextChapter,
    ClearLoop,
    Output,
    Notes,
    Info,
    Color,
    Decode,
}

impl Item {
    /// The keyboard visits these in the order in which they are drawn.
    const ALL: [Self; 21] = [
        Self::Subtitles,
        Self::Audio,
        Self::Speed,
        Self::Aspect(VideoAspect::Original),
        Self::Aspect(VideoAspect::Ratio16x9),
        Self::Aspect(VideoAspect::Ratio4x3),
        Self::Aspect(VideoAspect::Ratio21x9),
        Self::Aspect(VideoAspect::FillCrop),
        Self::Rotate,
        Self::FlipHorizontal,
        Self::FlipVertical,
        Self::Screenshot,
        Self::Jump,
        Self::PrevChapter,
        Self::NextChapter,
        Self::ClearLoop,
        Self::Output,
        Self::Notes,
        Self::Info,
        Self::Color,
        Self::Decode,
    ];

    /// These take effect in place, so the menu stays open for another step.
    fn action(self) -> Option<Action> {
        Some(match self {
            Self::Aspect(aspect) => Action::Video(VideoAction::Aspect(aspect)),
            Self::Rotate => Action::Video(VideoAction::RotateClockwise),
            Self::FlipHorizontal => Action::Video(VideoAction::FlipHorizontal),
            Self::FlipVertical => Action::Video(VideoAction::FlipVertical),
            Self::PrevChapter => Action::PrevChapter,
            Self::NextChapter => Action::NextChapter,
            Self::ClearLoop => Action::ClearAbLoop,
            _ => return None,
        })
    }

    fn id(self) -> &'static str {
        match self {
            Self::Subtitles => "more-subtitles",
            Self::Audio => "more-audio",
            Self::Speed => "more-speed",
            Self::Aspect(VideoAspect::Original) => "aspect-original",
            Self::Aspect(VideoAspect::Ratio16x9) => "aspect-16x9",
            Self::Aspect(VideoAspect::Ratio4x3) => "aspect-4x3",
            Self::Aspect(VideoAspect::Ratio21x9) => "aspect-21x9",
            Self::Aspect(VideoAspect::FillCrop) => "aspect-crop",
            Self::Rotate => "video-rotate",
            Self::FlipHorizontal => "video-flip-horizontal",
            Self::FlipVertical => "video-flip-vertical",
            Self::Screenshot => "take-screenshot",
            Self::Jump => "more-jump",
            Self::PrevChapter => "prev-chapter",
            Self::NextChapter => "next-chapter",
            Self::ClearLoop => "ab-loop-action",
            Self::Output => "audio-output-settings",
            Self::Notes => "more-notes",
            Self::Info => "media-info",
            Self::Color => "video-color",
            Self::Decode => "video-decode",
        }
    }

    fn label(self, a: Appearance) -> &'static str {
        match self {
            Self::Subtitles => a.label("字幕", "Subtitles"),
            Self::Audio => a.label("音轨", "Audio track"),
            Self::Speed => a.label("倍速", "Speed"),
            Self::Aspect(aspect) => aspect_label(aspect, a),
            Self::Rotate => a.label("旋转 90°", "Rotate 90°"),
            Self::FlipHorizontal => a.label("水平翻转", "Flip H"),
            Self::FlipVertical => a.label("垂直翻转", "Flip V"),
            Self::Screenshot => a.label("截图", "Screenshot"),
            Self::Jump => a.label("跳转到时间", "Jump to time"),
            Self::PrevChapter => a.label("上一章", "Previous chapter"),
            Self::NextChapter => a.label("下一章", "Next chapter"),
            Self::ClearLoop => a.label("清除 A-B 循环", "Clear A-B loop"),
            Self::Output => a.label("音频输出与音效", "Audio output and effects"),
            Self::Notes => a.label("笔记", "Notes"),
            Self::Info => a.label("媒体信息", "Media info"),
            Self::Color => a.label("画面调节", "Picture adjustments"),
            Self::Decode => a.label("解码与隔行修复", "Decoding and deinterlacing"),
        }
    }

    fn glyph(self) -> Glyph {
        match self {
            Self::Subtitles => Glyph::Subtitles,
            Self::Audio => Glyph::Audio,
            Self::Speed | Self::Color => Glyph::Sliders,
            Self::Screenshot => Glyph::Camera,
            Self::Jump => Glyph::Next,
            Self::Output => Glyph::Volume,
            Self::Notes => Glyph::PanelRight,
            Self::Info => Glyph::Info,
            _ => Glyph::Video,
        }
    }

    fn command(self) -> Option<Command> {
        match self {
            Self::Screenshot => Some(Command::TakeScreenshot),
            Self::Jump => Some(Command::JumpToTime),
            Self::Info => Some(Command::ToggleInfo),
            _ => None,
        }
    }
}

pub(in crate::ui) fn aspect_label(aspect: VideoAspect, a: Appearance) -> &'static str {
    match aspect {
        VideoAspect::Original => a.label("原始", "Original"),
        VideoAspect::Ratio16x9 => "16:9",
        VideoAspect::Ratio4x3 => "4:3",
        VideoAspect::Ratio21x9 => "21:9",
        VideoAspect::FillCrop => a.label("裁剪", "Crop"),
    }
}

impl Desktop {
    fn more_item_visible(&self, item: Item, dock: DockVisibility) -> bool {
        let state = self.player.state();
        let available = |command| self.command_available(command, self.command_owner());
        match item {
            Item::Subtitles => !dock.subtitles,
            Item::Audio => !dock.audio,
            Item::Speed => !dock.speed,
            Item::Aspect(_) | Item::Rotate | Item::FlipHorizontal | Item::FlipVertical => {
                self.video.layout().is_some() && available(Command::CycleAspect)
            }
            Item::Screenshot | Item::Jump | Item::Info => item.command().is_some_and(available),
            Item::PrevChapter | Item::NextChapter => state.chapter.is_some(),
            Item::ClearLoop => state.ab_loop != AbLoop::Off,
            Item::Output => self.output_owner().is_some(),
            Item::Notes => self.mode == crate::startup::Mode::Normal && self.profile.is_some(),
            Item::Color | Item::Decode => available(Command::CycleAspect),
        }
    }

    fn more_item_disabled(&self, item: Item) -> Option<&'static str> {
        match item {
            Item::PrevChapter | Item::NextChapter => {
                chapters::disabled_reason(self.player.state(), item.action()?)
            }
            _ => None,
        }
    }

    pub(in crate::ui) fn show_more(
        &mut self,
        owner: Option<LoadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = owner.filter(|id| self.player.is_current(*id)) else {
            return;
        };
        if self.modal_open() || self.choosing || self.player.state().still_image {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        let rows: Vec<_> = Item::ALL
            .into_iter()
            .map(|item| (item, cx.focus_handle()))
            .collect();
        let dock = self.dock_visibility(window, cx);
        if let Some((_, focus)) = rows
            .iter()
            .find(|(item, _)| self.more_item_visible(*item, dock))
        {
            window.focus(focus, cx);
        }
        self.message = None;
        self.more.panel = Some(Rc::new(Panel {
            owner,
            rows,
            scroll: ScrollHandle::new(),
        }));
        cx.notify();
    }

    fn more_item(
        &mut self,
        item: Item,
        origin: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.more.panel.clone().filter(|panel| {
            panel.rows.iter().any(|(_, focus)| focus == origin)
                && self.player.is_current(panel.owner)
        }) else {
            return;
        };
        if !self.more_item_visible(item, self.dock_visibility(window, cx))
            || self.more_item_disabled(item).is_some()
        {
            return;
        }
        if let Some(action) = item.action() {
            self.perform(action, cx);
            cx.notify();
            return;
        }
        // The next panel remembers the current focus as the place to return to.
        window.focus(&self.more.button, cx);
        self.more.panel = None;
        cx.notify();
        let owner = Some(panel.owner);
        match item {
            Item::Subtitles => self.show_subtitles(self.subtitle_owner(), window, cx),
            Item::Audio => self.show_audio(window, cx),
            Item::Speed => self.show_speed(owner, window, cx),
            Item::Output => self.show_output(window, cx),
            Item::Notes => self.begin_notes(window, cx),
            Item::Color => self.begin_color(window, cx),
            Item::Decode => self.begin_decode(window, cx),
            _ => {
                if let Some(command) = item.command() {
                    self.execute_command(command, owner, window, cx);
                }
            }
        }
    }

    pub(super) fn more_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.more.panel.clone() else {
            return;
        };
        let key = &event.keystroke;
        match key.key.as_str() {
            "escape" => self.more.dismiss(window, cx),
            _ => {
                let dock = self.dock_visibility(window, cx);
                let rows: Vec<_> = panel
                    .rows
                    .iter()
                    .filter(|(item, _)| {
                        self.more_item_visible(*item, dock)
                            && self.more_item_disabled(*item).is_none()
                    })
                    .map(|(_, focus)| focus)
                    .collect();
                if !kit::menu_step(&rows, key, window, cx) {
                    return;
                }
                cx.notify();
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn more_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let owner = self.media.as_ref().map(|media| media.id());
        let open = self.more.is_open();
        // A lost output device needs a decision. Its row lives in this menu.
        let lost = self.output_lost();
        let label = a.label("更多", "More");
        let tip = if lost { output_label(true, a) } else { label };
        let anchor = self.more.anchor.clone();
        let button = command_button(
            "more",
            label,
            &self.more.button,
            cx,
            move |view, window, cx| view.show_more(owner, window, cx),
        )
        .aria_expanded(open)
        .when(lost, |v| v.aria_description(tip));
        div()
            .flex_none()
            .on_children_prepainted(move |children, _, _| {
                if let Some(button) = children.first() {
                    anchor.set(*button);
                }
            })
            .child(
                kit::style_icon_button(button, Glyph::More, false, open, false, false, t)
                    .when(lost, |v| v.border_color(t.danger))
                    .tooltip(kit::tooltip_view(t, tip, None)),
            )
    }

    pub(super) fn more_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let panel = self.more.panel.as_ref()?;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let dock = self.dock_visibility(window, cx);
        let state = self.player.state();
        let focus = |item: Item| {
            panel
                .rows
                .iter()
                .find(|(row, _)| *row == item && self.more_item_visible(item, dock))
                .map(|(_, focus)| focus.clone())
        };
        let control = |item: Item, label: &'static str, focus: &FocusHandle| {
            let origin = focus.clone();
            command_button(item.id(), label, focus, cx, move |view, window, cx| {
                view.more_item(item, &origin, window, cx)
            })
        };
        let row = |item: Item, value: Option<SharedString>| -> Option<Stateful<Div>> {
            let focus = focus(item)?;
            let label = item.label(a);
            let hint = item.command().and_then(|command| self.key_hint(command));
            Some(
                kit::menu_line(control(item, label, &focus), t)
                    .when_some(hint.clone(), |v, keys| v.aria_keyshortcuts(keys))
                    .child(kit::menu_label(item.glyph(), label, t))
                    .when_some(value, |v, value| v.child(kit::menu_value(value, t))),
            )
            .map(|v| v.when_some(hint, |v, keys| v.child(kit::menu_value(keys, t))))
        };

        let folded = [
            row(Item::Subtitles, None),
            row(
                Item::Audio,
                state
                    .audio
                    .filter(|track| track.count > 1)
                    .map(|track| format!("{}/{}", track.ordinal, track.count).into()),
            ),
            row(
                Item::Speed,
                Some(super::rate_label(state.speed_percent).into()),
            ),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();

        let picture = self
            .video
            .layout()
            .zip(focus(Item::Rotate))
            .map(|(layout, _)| {
                let segment = |index: usize, item: Item, active: bool| {
                    focus(item).map(|focus| {
                        let label = item.label(a);
                        kit::style_segment(
                            control(item, label, &focus).aria_selected(active),
                            index,
                            active,
                            false,
                            t,
                        )
                        // Five English labels must share one row.
                        .px(px(6.))
                        .child(label)
                    })
                };
                let aspects = Item::ALL
                    .into_iter()
                    .filter_map(|item| match item {
                        Item::Aspect(aspect) => Some((item, aspect == layout.aspect())),
                        _ => None,
                    })
                    .enumerate()
                    .filter_map(|(index, (item, active))| segment(index, item, active));
                let (horizontal, vertical) = layout.mirrors();
                let turns = [
                    (Item::Rotate, layout.rotation() != 0),
                    (Item::FlipHorizontal, horizontal),
                    (Item::FlipVertical, vertical),
                ]
                .into_iter()
                .enumerate()
                .filter_map(|(index, (item, active))| segment(index, item, active));
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(t.text_md)
                            .child(a.label("画面比例", "Aspect ratio"))
                            .when_some(video::status(layout, a), |v, status| {
                                v.child(
                                    kit::menu_value(status.clone(), t)
                                        .id("video-geometry")
                                        .accessibility_id("video-geometry")
                                        .role(Role::Status)
                                        .aria_label(status),
                                )
                            }),
                    )
                    .child(kit::segmented_bar(t).children(aspects))
                    .child(kit::segmented_bar(t).children(turns))
            });

        let chapters = state.chapter.map(|chapter| {
            let (announced, shown) = chapters::position_label(chapter, a);
            let step = |item: Item, glyph: Glyph| {
                focus(item).map(|focus| {
                    let label = item.label(a);
                    let reason = self.more_item_disabled(item);
                    let focus = focus.tab_stop(reason.is_none());
                    kit::style_icon_button(
                        control(item, label, &focus),
                        glyph,
                        true,
                        false,
                        false,
                        reason.is_some(),
                        t,
                    )
                    .tooltip(kit::tooltip_view(t, label, None))
                    .when_some(reason, |v, reason| {
                        v.aria_description(reason)
                            .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                    })
                })
            };
            kit::menu_line(div().id("more-chapters"), t)
                .child(kit::menu_label(Glyph::Menu, a.label("章节", "Chapter"), t))
                .child(
                    kit::menu_value(shown, t)
                        .id("chapter-position")
                        .accessibility_id("chapter-position")
                        .role(Role::Status)
                        .aria_label(announced),
                )
                .children(step(Item::PrevChapter, Glyph::Prev))
                .children(step(Item::NextChapter, Glyph::Next))
        });

        let interval = focus(Item::ClearLoop).map(|focus| {
            let caption = chapters::caption(state.ab_loop);
            div()
                .id("ab-loop")
                .accessibility_id("ab-loop")
                .role(Role::Status)
                .aria_label(format!("{} {caption}", a.label("A-B 循环", "A-B loop")))
                .flex_none()
                .child(
                    kit::menu_line(
                        control(Item::ClearLoop, Item::ClearLoop.label(a), &focus),
                        t,
                    )
                    .child(kit::menu_label(
                        Glyph::Repeat,
                        a.label("A-B 循环", "A-B loop"),
                        t,
                    ))
                    .child(kit::menu_value(caption, t))
                    .child(kit::menu_value(a.label("清除", "Clear"), t).font_family(t.font_ui)),
                )
        });

        let lost = self.output_lost();
        let output = focus(Item::Output).map(|focus| {
            let label = output_label(lost, a);
            kit::menu_line(control(Item::Output, label, &focus), t)
                .when(lost, |v| v.text_color(t.danger))
                .child(kit::menu_label(Item::Output.glyph(), label, t))
        });

        let anchor = self.more.anchor.get();
        let view = window.viewport_size();
        let width = WIDTH * t.ui_scale.max(1.);
        let gap = px(8.);
        let right = (view.width - anchor.right()).max(gap);
        let right = right.min((view.width - px(width) - gap).max(gap));
        let bottom = (view.height - anchor.top() + gap).max(gap);
        let height = f32::from(view.height - bottom - gap).max(120.);
        let weak = cx.weak_entity();
        let has_folded = !folded.is_empty();
        let menu = kit::menu_panel("more-panel", width, height, &panel.scroll, t)
            .right(right)
            .bottom(bottom)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .aria_label(a.label("更多", "More"))
            .font_family(t.font_ui)
            .text_color(t.text)
            .children(folded)
            .when(has_folded, |v| v.child(kit::menu_divider(t)))
            .when_some(picture, |v, picture| {
                v.child(picture).child(kit::menu_divider(t))
            })
            .children(row(Item::Screenshot, None))
            .children(row(Item::Jump, None))
            .children(chapters)
            .children(interval)
            .children(output)
            .children(row(Item::Notes, None))
            .children(row(Item::Info, None))
            .when(focus(Item::Color).is_some(), |v| {
                v.child(kit::menu_divider(t))
                    .children(row(Item::Color, None))
                    .children(row(Item::Decode, None))
            });
        Some(
            kit::menu_backdrop("more-backdrop", move |window, cx| {
                let _ = weak.update(cx, |view, cx| view.more.dismiss(window, cx));
            })
            .child(menu),
        )
    }
}

fn output_label(lost: bool, a: Appearance) -> &'static str {
    if lost {
        a.label(
            "音频输出失效，请重新选择设备",
            "Audio output lost. Choose a device",
        )
    } else {
        Item::Output.label(a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_row_has_its_own_identity_and_a_single_way_to_run() {
        let ids: HashSet<_> = Item::ALL.into_iter().map(Item::id).collect();
        assert_eq!(ids.len(), Item::ALL.len());
        for item in Item::ALL {
            assert!(
                item.action().is_none() || item.command().is_none(),
                "{item:?}"
            );
        }
    }
}
