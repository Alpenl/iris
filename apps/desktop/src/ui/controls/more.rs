//! The playback menu holds every action that does not earn a place in the
//! dock. It also takes in the dock buttons that a narrow window cannot fit.
use super::{Desktop, DockVisibility, audio, chapters, command_button};
use crate::ui::{
    kit::{self, Appearance, ButtonSize, ButtonStyle, ButtonVariant, Glyph, MenuLine, MenuScroll},
    video,
};
use gpui::{Context, FocusHandle, KeyDownEvent, Role, SharedString, Window, div, prelude::*, px};
use iris_app::{AbLoop, Action, LoadId, VideoAction, shortcuts::Command};
use iris_media::VideoAspect;
use std::rc::Rc;

pub(in crate::ui) struct More {
    button: FocusHandle,
    panel: Option<Rc<Panel>>,
}

struct Panel {
    owner: LoadId,
    rows: Vec<(Item, FocusHandle)>,
    scroll: MenuScroll,
}

impl More {
    pub(in crate::ui) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            button: cx.focus_handle().tab_index(6).tab_stop(true),
            panel: None,
        }
    }

    pub(in crate::ui) fn is_open(&self) -> bool {
        self.panel.is_some()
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
    Info,
    Frameless,
    Color,
    Decode,
}

impl Item {
    /// The keyboard visits these in the order in which they are drawn.
    const ALL: [Self; 20] = [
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
        Self::Info,
        Self::Frameless,
        Self::Color,
        Self::Decode,
    ];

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

    fn command(self) -> Option<Command> {
        match self {
            Self::Screenshot => Some(Command::TakeScreenshot),
            Self::Jump => Some(Command::JumpToTime),
            Self::Info => Some(Command::ToggleInfo),
            Self::Frameless => Some(Command::ToggleWindowFrame),
            _ => None,
        }
    }

    fn glyph(self) -> Glyph {
        match self {
            Self::Subtitles => Glyph::Subtitles,
            Self::Audio => Glyph::Audio,
            Self::Speed | Self::Color => Glyph::Sliders,
            Self::Screenshot => Glyph::Camera,
            Self::Jump => Glyph::Next,
            Self::Info => Glyph::Info,
            Self::Frameless => Glyph::Frameless,
            _ => Glyph::Video,
        }
    }

    fn meta(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Subtitles => ("more-subtitles", "字幕", "Subtitles"),
            Self::Audio => ("more-audio", "音轨", "Audio track"),
            Self::Speed => ("more-speed", "倍速", "Speed"),
            Self::Aspect(aspect) => aspect_meta(aspect),
            Self::Rotate => ("video-rotate", "旋转 90°", "Rotate 90°"),
            Self::FlipHorizontal => ("video-flip-horizontal", "水平翻转", "Flip H"),
            Self::FlipVertical => ("video-flip-vertical", "垂直翻转", "Flip V"),
            Self::Screenshot => ("take-screenshot", "截图", "Screenshot"),
            Self::Jump => ("more-jump", "跳转到时间", "Jump to time"),
            Self::PrevChapter => ("prev-chapter", "上一章", "Previous chapter"),
            Self::NextChapter => ("next-chapter", "下一章", "Next chapter"),
            Self::ClearLoop => ("ab-loop-action", "清除 A-B 循环", "Clear A-B loop"),
            Self::Info => ("media-info", "媒体信息", "Media info"),
            Self::Frameless => ("more-frameless", "无边框窗口", "Frameless window"),
            Self::Color => ("video-color", "画面调节", "Picture adjustments"),
            Self::Decode => (
                "video-decode",
                "解码与隔行修复",
                "Decoding and deinterlacing",
            ),
        }
    }

    fn id(self) -> &'static str {
        self.meta().0
    }

    fn label(self, a: Appearance) -> &'static str {
        let (_, zh, en) = self.meta();
        a.label(zh, en)
    }
}

fn aspect_meta(aspect: VideoAspect) -> (&'static str, &'static str, &'static str) {
    match aspect {
        VideoAspect::Original => ("aspect-original", "原始", "Original"),
        VideoAspect::Ratio16x9 => ("aspect-16x9", "16:9", "16:9"),
        VideoAspect::Ratio4x3 => ("aspect-4x3", "4:3", "4:3"),
        VideoAspect::Ratio21x9 => ("aspect-21x9", "21:9", "21:9"),
        VideoAspect::FillCrop => ("aspect-crop", "裁剪", "Crop"),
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
            Item::Frameless => {
                self.video.layout().is_some() && available(Command::ToggleWindowFrame)
            }
            Item::PrevChapter | Item::NextChapter => state.chapter.is_some(),
            Item::ClearLoop => state.ab_loop != AbLoop::Off,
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
        self.prepare_dock_overlay(cx);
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
        self.more.panel = Some(Rc::new(Panel {
            owner,
            rows,
            scroll: MenuScroll::default(),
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
        let dock = self.dock_visibility(window, cx);
        let rows: Vec<_> = panel
            .rows
            .iter()
            .filter(|(item, _)| {
                self.more_item_visible(*item, dock) && self.more_item_disabled(*item).is_none()
            })
            .map(|(_, focus)| focus)
            .collect();
        self.dock_menu_step(
            &rows,
            event,
            |view, window, cx| view.more.dismiss(window, cx),
            window,
            cx,
        );
    }

    pub(super) fn more_button(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let owner = self.media.as_ref().map(|media| media.id());
        let open = self.more.is_open();
        // A narrow dock has moved the audio button in here, warning and all.
        let lost = self.output_lost() && !self.dock_visibility(window, cx).audio;
        let label = a.label("更多", "More");
        let tip = if lost { audio::lost_label(a) } else { label };
        let button = command_button(
            "more",
            label,
            &self.more.button,
            cx,
            move |view, window, cx| view.show_more(owner, window, cx),
        )
        .aria_expanded(open)
        .when(lost, |v| v.aria_description(tip));
        kit::style_icon_button(button, Glyph::More, false, open, false, t)
            .when(lost, |v| v.border_color(t.danger))
            .when(!open, |v| v.tooltip(kit::tooltip_view(t, tip, None)))
    }

    pub(in crate::ui) fn more_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let panel = self.more.panel.as_ref()?;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let dock = self.dock_visibility(window, cx);
        let state = self.player.state();
        let lost = self.output_lost();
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
        let focused = |items: &[Item]| {
            panel
                .rows
                .iter()
                .any(|(item, focus)| items.contains(item) && focus.is_focused(window))
        };
        let row = |item: Item, value: Option<SharedString>| -> Option<MenuLine> {
            let focus = focus(item)?;
            let label = item.label(a);
            let hint = item.command().and_then(|command| self.key_hint(command));
            let line = kit::menu_line(control(item, label, &focus), t)
                .when(lost && item == Item::Audio, |v| {
                    v.text_color(t.danger)
                        .aria_description(audio::lost_label(a))
                })
                .when_some(hint.clone(), |v, keys| v.aria_keyshortcuts(keys))
                .child(kit::menu_label(item.glyph(), label, t))
                .when_some(value, |v, value| v.child(kit::menu_value(value, t)))
                .when_some(hint, |v, keys| v.child(kit::menu_value(keys, t)));
            Some((focus.is_focused(window), line.into_any_element()))
        };
        let rule = || (false, kit::menu_divider(t).into_any_element());
        let strip = || div().flex_none().w_full().px(px(11.)).pb(px(6.));
        let mut lines: Vec<MenuLine> = Vec::new();

        let audio_val = state
            .audio
            .filter(|tr| tr.count > 1)
            .map(|tr| format!("{}/{}", tr.ordinal, tr.count).into());
        lines.extend(row(Item::Subtitles, None));
        lines.extend(row(Item::Audio, audio_val));
        lines.extend(row(
            Item::Speed,
            Some(super::rate_label(state.speed_percent).into()),
        ));
        if !lines.is_empty() {
            lines.push(rule());
        }

        if let Some(layout) = self
            .video
            .layout()
            .filter(|_| focus(Item::Rotate).is_some())
        {
            let title = kit::menu_group(t)
                .child(kit::ellipsis_text(a.label("画面比例", "Aspect ratio")).flex_1())
                .when_some(video::status(layout, a), |v, s| {
                    v.child(
                        kit::menu_value(s.clone(), t)
                            .id("video-geometry")
                            .accessibility_id("video-geometry")
                            .role(Role::Status)
                            .aria_label(s),
                    )
                });
            lines.push((false, title.into_any_element()));

            use VideoAspect::{FillCrop, Original, Ratio4x3, Ratio16x9, Ratio21x9};
            let aspects = [Original, Ratio16x9, Ratio4x3, Ratio21x9, FillCrop].map(Item::Aspect);
            let segments = aspects.into_iter().filter_map(|item| {
                let (focus, label) = (focus(item)?, item.label(a));
                let active = item == Item::Aspect(layout.aspect());
                Some(
                    kit::style_segment(
                        control(item, label, &focus).aria_selected(active),
                        active,
                        false,
                        t,
                    )
                    .px(px(6.))
                    .child(label),
                )
            });
            lines.push((
                focused(&aspects),
                strip()
                    .child(kit::segmented_bar(t).children(segments))
                    .into_any_element(),
            ));

            let (horizontal, vertical) = layout.mirrors();
            let turns = [
                (Item::Rotate, layout.rotation() != 0),
                (Item::FlipHorizontal, horizontal),
                (Item::FlipVertical, vertical),
            ];
            let buttons = turns.into_iter().filter_map(|(item, active)| {
                let (focus, label) = (focus(item)?, item.label(a));
                let st =
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm).selected(active);
                Some(
                    kit::style_button(control(item, label, &focus).aria_selected(active), st, t)
                        .flex_auto()
                        .px(px(6.))
                        .child(label),
                )
            });
            lines.push((
                focused(&turns.map(|(i, _)| i)),
                strip()
                    .flex()
                    .gap(px(6.))
                    .children(buttons)
                    .into_any_element(),
            ));
            lines.push(rule());
        }

        lines.extend(row(Item::Screenshot, None));
        lines.extend(row(Item::Jump, None));
        if let Some(chapter) = state.chapter {
            let (announced, shown) = chapters::position_label(chapter, a);
            let step = |item: Item, glyph: Glyph| {
                let (focus, label, reason) =
                    (focus(item)?, item.label(a), self.more_item_disabled(item));
                let focus = focus.tab_stop(reason.is_none());
                let btn = kit::style_icon_button(
                    control(item, label, &focus),
                    glyph,
                    true,
                    false,
                    reason.is_some(),
                    t,
                );
                Some(
                    btn.tooltip(kit::tooltip_view(t, label, None))
                        .when_some(reason, |v, r| {
                            v.aria_description(r)
                                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                        }),
                )
            };
            let pos = kit::menu_value(shown, t)
                .id("chapter-position")
                .accessibility_id("chapter-position")
                .role(Role::Status)
                .aria_label(announced);
            let line = kit::menu_group(t)
                .id("more-chapters")
                .child(kit::menu_label(Glyph::Menu, a.label("章节", "Chapter"), t))
                .child(pos)
                .children(step(Item::PrevChapter, Glyph::Prev))
                .children(step(Item::NextChapter, Glyph::Next));
            lines.push((
                focused(&[Item::PrevChapter, Item::NextChapter]),
                line.into_any_element(),
            ));
        }
        if let Some(focus) = focus(Item::ClearLoop) {
            let (caption, ab) = (
                chapters::caption(state.ab_loop),
                a.label("A-B 循环", "A-B loop"),
            );
            let btn = kit::menu_line(
                control(Item::ClearLoop, Item::ClearLoop.label(a), &focus),
                t,
            )
            .child(kit::menu_label(Glyph::Repeat, ab, t))
            .child(kit::menu_value(caption.clone(), t))
            .child(kit::menu_value(a.label("清除", "Clear"), t).font_family(t.font_ui));
            let line = div()
                .id("ab-loop")
                .accessibility_id("ab-loop")
                .role(Role::Status)
                .aria_label(format!("{ab} {caption}"))
                .flex_none()
                .child(btn);
            lines.push((focus.is_focused(window), line.into_any_element()));
        }
        lines.extend(row(Item::Info, None));
        lines.extend(row(
            Item::Frameless,
            self.frameless().then(|| a.label("已开启", "On").into()),
        ));
        if focus(Item::Color).is_some() {
            lines.push(rule());
            lines.extend(row(Item::Color, None));
            lines.extend(row(Item::Decode, None));
        }

        Some(self.dock_menu(
            ["more-panel", a.label("更多", "More")],
            &panel.scroll,
            lines,
            |view, window, cx| view.more.dismiss(window, cx),
            window,
            cx,
        ))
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
