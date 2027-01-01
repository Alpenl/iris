//! The menu of the window holds every action that does not earn a place among
//! the controls. It also takes in the controls that a narrow picture cannot fit.
use super::{Desktop, DockVisibility, audio, chapters, command_button};
use crate::ui::{
    kit::{self, Appearance, ButtonSize, ButtonStyle, ButtonVariant, Glyph, MenuLine, MenuScroll},
    titlebar::top_row_height,
    video,
};
use gpui::{
    AnyElement, Context, FocusHandle, KeyDownEvent, Role, SharedString, Window, div, prelude::*, px,
};
use iris_app::{AbLoop, Action, LoadId, VideoAction, shortcuts::Command};
use iris_media::VideoAspect;
use std::rc::Rc;

pub(in crate::ui) struct More {
    button: FocusHandle,
    panel: Option<Rc<Panel>>,
}

/// Space between two groups of lines.
const GROUP_GAP: f32 = 8.;
const MENU_W: f32 = 260.;

struct Panel {
    owner: Option<LoadId>,
    rows: Vec<(Item, FocusHandle)>,
    /// The presets take the place of the lines once they were asked for.
    presets: Option<Vec<(String, FocusHandle)>>,
    scroll: MenuScroll,
}

impl More {
    pub(in crate::ui) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            button: cx.focus_handle().tab_index(23).tab_stop(true),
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
    Color,
    Decode,
    Favorite,
    Info,
    Preset,
    Frameless,
    OpenFile,
    OpenFolder,
    Sources,
    Palette,
    Settings,
}

impl Item {
    /// The keyboard visits these in the order in which they are drawn.
    const ALL: [Self; 27] = [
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
        Self::Color,
        Self::Decode,
        Self::Favorite,
        Self::Info,
        Self::Preset,
        Self::Frameless,
        Self::OpenFile,
        Self::OpenFolder,
        Self::Sources,
        Self::Palette,
        Self::Settings,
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
            Self::Info => "media-info",
            Self::Frameless => "more-frameless",
            Self::Color => "video-color",
            Self::Decode => "video-decode",
            Self::Favorite => "more-favorite",
            Self::Preset => "more-preset",
            Self::OpenFile => "more-open-file",
            Self::OpenFolder => "more-open-folder",
            Self::Sources => "more-sources",
            Self::Palette => "more-palette",
            Self::Settings => "settings",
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
            Self::Info => a.label("媒体信息", "Media info"),
            Self::Frameless => a.label("无边框窗口", "Frameless window"),
            Self::Color => a.label("画面调节", "Picture adjustments"),
            Self::Decode => a.label("解码与隔行修复", "Decoding and deinterlacing"),
            Self::Favorite => a.label("收藏", "Favorite"),
            Self::Preset => a.label("画面预设", "Picture preset"),
            Self::OpenFile => a.label("打开文件", "Open file"),
            Self::OpenFolder => a.label("打开文件夹", "Open folder"),
            Self::Sources => a.label("管理来源", "Manage sources"),
            Self::Palette => a.label("命令面板", "Command palette"),
            Self::Settings => a.label("设置", "Settings"),
        }
    }

    fn command(self) -> Option<Command> {
        match self {
            Self::Screenshot => Some(Command::TakeScreenshot),
            Self::Jump => Some(Command::JumpToTime),
            Self::Info => Some(Command::ToggleInfo),
            Self::Frameless => Some(Command::ToggleWindowFrame),
            Self::OpenFile => Some(Command::OpenFile),
            Self::OpenFolder => Some(Command::OpenFolder),
            Self::Palette => Some(Command::OpenPalette),
            Self::Settings => Some(Command::OpenSettings),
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
        let playing = self.command_owner().is_some() && !state.still_image;
        let available = |command| self.command_available(command, self.command_owner());
        match item {
            Item::Subtitles => playing && !dock.subtitles,
            Item::Audio => playing && !dock.audio,
            Item::Speed => playing && !dock.speed,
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
            Item::Favorite => self.current_favorite_uri().is_some(),
            Item::Sources => self.mode == crate::startup::Mode::Normal,
            Item::Preset | Item::OpenFile | Item::OpenFolder | Item::Palette | Item::Settings => {
                true
            }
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

    /// The end of the top row, or of the column while nothing is played.
    pub(in crate::ui) fn more_focus(&self) -> &FocusHandle {
        &self.more.button
    }

    pub(in crate::ui) fn show_more(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing {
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
            owner: self.command_owner(),
            rows,
            presets: None,
            scroll: MenuScroll::default(),
        }));
        cx.notify();
    }

    fn show_presets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.presets_snapshot(self.appearance).items;
        let rows: Vec<_> = items
            .iter()
            .map(|item| (item.id.clone(), cx.focus_handle()))
            .collect();
        let at = items.iter().position(|item| item.active).unwrap_or(0);
        if let Some((_, focus)) = rows.get(at) {
            window.focus(focus, cx);
        }
        self.more.panel = Some(Rc::new(Panel {
            owner: self.command_owner(),
            rows: Vec::new(),
            presets: Some(rows),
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
                && panel.owner == self.command_owner()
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
        if item == Item::Preset {
            return self.show_presets(window, cx);
        }
        // The next panel remembers the current focus as the place to return to.
        window.focus(&self.more.button, cx);
        self.more.panel = None;
        cx.notify();
        let owner = panel.owner;
        match item {
            Item::Subtitles => self.show_subtitles(self.subtitle_owner(), window, cx),
            Item::Audio => self.show_audio(window, cx),
            Item::Speed => self.show_speed(owner, window, cx),
            Item::Color => self.begin_color(window, cx),
            Item::Decode => self.begin_decode(window, cx),
            Item::Favorite => self.toggle_current_favorite(cx),
            Item::Sources => self.begin_sources(window, cx),
            Item::OpenFile => self.activate_open(false, window, cx),
            Item::OpenFolder => self.activate_open(true, window, cx),
            Item::Palette => self.begin_palette(window, cx),
            Item::Settings => self.open_settings(window, cx),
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
                    .chain(panel.presets.iter().flatten().map(|(_, focus)| focus))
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

    pub(in crate::ui) fn more_button(
        &self,
        a: Appearance,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let t = a.tokens();
        let open = self.more.is_open();
        // A narrow picture has moved the audio button in here, warning and all.
        let lost = self.output_lost() && !self.dock_visibility(window, cx).audio;
        let label = a.label("更多", "More");
        let tip = if lost { audio::lost_label(a) } else { label };
        let button = command_button("more", label, &self.more.button, cx, |view, window, cx| {
            view.show_more(window, cx)
        })
        .aria_expanded(open)
        .when(lost, |v| v.aria_description(tip));
        kit::style_round_button(button, Glyph::More, t)
            .when(lost, |v| v.border_color(t.danger))
            .when(!open, |v| v.tooltip(kit::tooltip_view(t, tip, None)))
    }

    /// The menu hangs below its button, in the corner of the picture or of the
    /// column.
    fn more_panel(
        &self,
        lines: Vec<MenuLine>,
        scroll: &MenuScroll,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let view = window.viewport_size();
        let room = if self.at_home() {
            f32::from(view.width)
        } else {
            self.tools.room(window)[0]
        };
        let width = (MENU_W * t.ui_scale.max(1.)).round();
        let right = (f32::from(view.width) - room + 12.)
            .min(f32::from(view.width) - width - 8.)
            .max(8.);
        let top = top_row_height(t);
        let height = (f32::from(view.height) - top - 12.).max(120.);
        let weak = cx.weak_entity();
        kit::menu_backdrop("more-backdrop", move |window, cx| {
            let _ = weak.update(cx, |view, cx| view.more.dismiss(window, cx));
        })
        .child(
            kit::menu_panel("more-panel", width, height, scroll, lines, t)
                .top(px(top))
                .right(px(right))
                .role(Role::Dialog)
                .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                .aria_label(a.label("更多", "More"))
                .font_family(t.font_ui)
                .text_color(t.text),
        )
        .into_any_element()
    }

    fn preset_lines(
        &self,
        rows: &[(String, FocusHandle)],
        a: Appearance,
        window: &Window,
        cx: &Context<Self>,
    ) -> Vec<MenuLine> {
        let t = a.tokens();
        let items = self.presets_snapshot(a).items;
        rows.iter()
            .filter_map(|(id, focus)| {
                let item = items.iter().find(|item| item.id == *id)?;
                let chosen = id.clone();
                let button = command_button(
                    SharedString::from(format!("preset-{id}")),
                    item.label.clone(),
                    focus,
                    cx,
                    move |view, window, cx| {
                        view.more.dismiss(window, cx);
                        view.select_preset_id(&chosen, window, cx);
                    },
                )
                .when(!item.desc.is_empty(), |v| {
                    v.aria_description(item.desc.clone())
                });
                let line = kit::menu_choice(button, item.label.clone(), item.active, t);
                Some((focus.is_focused(window), line.into_any_element()))
            })
            .collect()
    }

    pub(in crate::ui) fn more_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let panel = self.more.panel.as_ref()?;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        if let Some(rows) = &panel.presets {
            let lines = self.preset_lines(rows, a, window, cx);
            return Some(self.more_panel(lines, &panel.scroll, window, cx));
        }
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
                .child(kit::ellipsis_text(label).flex_1())
                .when_some(value, |v, value| v.child(kit::menu_value(value, t)))
                .when_some(hint, |v, keys| v.child(kit::menu_value(keys, t)));
            Some((focus.is_focused(window), line.into_any_element()))
        };
        let gap = || {
            let gap = div().flex_none().h(px(GROUP_GAP));
            (false, gap.into_any_element())
        };
        let strip = || div().flex_none().w_full().px(px(11.)).pb(px(6.));
        let mut lines: Vec<MenuLine> = Vec::new();

        lines.extend(row(Item::Subtitles, None));
        lines.extend(row(
            Item::Audio,
            state
                .audio
                .filter(|track| track.count > 1)
                .map(|track| format!("{}/{}", track.ordinal, track.count).into()),
        ));
        lines.extend(row(
            Item::Speed,
            Some(super::rate_label(state.speed_percent).into()),
        ));
        if !lines.is_empty() {
            lines.push(gap());
        }

        if let Some(layout) = self
            .video
            .layout()
            .filter(|_| focus(Item::Rotate).is_some())
        {
            let title = kit::menu_group(t)
                .child(kit::ellipsis_text(a.label("画面比例", "Aspect ratio")).flex_1())
                .when_some(video::status(layout, a), |v, status| {
                    v.child(
                        kit::menu_value(status.clone(), t)
                            .id("video-geometry")
                            .accessibility_id("video-geometry")
                            .role(Role::Status)
                            .aria_label(status),
                    )
                });
            lines.push((false, title.into_any_element()));

            let aspects: Vec<_> = Item::ALL
                .into_iter()
                .filter_map(|item| match item {
                    Item::Aspect(aspect) => Some((item, aspect == layout.aspect())),
                    _ => None,
                })
                .collect();
            let held = focused(&aspects.iter().map(|(item, _)| *item).collect::<Vec<_>>());
            let segments = aspects.into_iter().filter_map(|(item, active)| {
                let focus = focus(item)?;
                let label = item.label(a);
                let control = control(item, label, &focus).aria_selected(active);
                // Five English labels must share one row.
                Some(
                    kit::style_segment(control, active, false, t)
                        .px(px(6.))
                        .child(label),
                )
            });
            let bar = strip().child(kit::segmented_bar(t).children(segments));
            lines.push((held, bar.into_any_element()));

            // These three combine, so they are not segments of one choice.
            let (horizontal, vertical) = layout.mirrors();
            let turns = [
                (Item::Rotate, layout.rotation() != 0),
                (Item::FlipHorizontal, horizontal),
                (Item::FlipVertical, vertical),
            ];
            let held = focused(&turns.map(|(item, _)| item));
            let buttons = turns.into_iter().filter_map(|(item, active)| {
                let focus = focus(item)?;
                let label = item.label(a);
                Some(
                    kit::style_button(
                        control(item, label, &focus).aria_selected(active),
                        ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm).selected(active),
                        t,
                    )
                    .flex_auto()
                    .px(px(6.))
                    .child(label),
                )
            });
            let bar = strip().flex().gap(px(6.)).children(buttons);
            lines.push((held, bar.into_any_element()));
            lines.push(gap());
        }

        lines.extend(row(Item::Screenshot, None));
        lines.extend(row(Item::Jump, None));
        if let Some(chapter) = state.chapter {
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
            let line = kit::menu_group(t)
                .id("more-chapters")
                .child(kit::ellipsis_text(a.label("章节", "Chapter")).flex_1())
                .child(
                    kit::menu_value(shown, t)
                        .id("chapter-position")
                        .accessibility_id("chapter-position")
                        .role(Role::Status)
                        .aria_label(announced),
                )
                .children(step(Item::PrevChapter, Glyph::Prev))
                .children(step(Item::NextChapter, Glyph::Next));
            lines.push((
                focused(&[Item::PrevChapter, Item::NextChapter]),
                line.into_any_element(),
            ));
        }
        if let Some(focus) = focus(Item::ClearLoop) {
            let caption = chapters::caption(state.ab_loop);
            let label = Item::ClearLoop.label(a);
            let line = div()
                .id("ab-loop")
                .accessibility_id("ab-loop")
                .role(Role::Status)
                .aria_label(format!("{} {caption}", a.label("A-B 循环", "A-B loop")))
                .flex_none()
                .child(
                    kit::menu_line(control(Item::ClearLoop, label, &focus), t)
                        .child(kit::ellipsis_text(a.label("A-B 循环", "A-B loop")).flex_1())
                        .child(kit::menu_value(caption, t))
                        .child(kit::menu_value(a.label("清除", "Clear"), t).font_family(t.font_ui)),
                );
            lines.push((focus.is_focused(window), line.into_any_element()));
        }
        lines.extend(row(Item::Color, None));
        lines.extend(row(Item::Decode, None));
        if !lines.is_empty() {
            lines.push(gap());
        }
        let on = || a.label("已开启", "On").into();
        let favorite = self
            .current_favorite_uri()
            .is_some_and(|uri| self.is_favorite_uri(&uri, cx));
        lines.extend(row(
            Item::Favorite,
            favorite.then(|| a.label("已收藏", "Added").into()),
        ));
        lines.extend(row(Item::Info, None));
        lines.extend(row(
            Item::Preset,
            Some(self.active_preset_label(a).0.into()),
        ));
        lines.extend(row(Item::Frameless, self.frameless().then(on)));
        lines.push(gap());
        for item in [
            Item::OpenFile,
            Item::OpenFolder,
            Item::Sources,
            Item::Palette,
            Item::Settings,
        ] {
            lines.extend(row(item, None));
        }
        Some(self.more_panel(lines, &panel.scroll, window, cx))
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
