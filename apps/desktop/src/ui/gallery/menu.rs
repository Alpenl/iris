//! The sidebar header, and the two menus that open from it. Every view of the
//! sidebar shares them, so a setting has one place wherever the user is.
use super::{CONTROLS, Command, Filter, Head, Panel};
use crate::ui::{
    Desktop,
    controls::{command_button, playback_mode_glyph, playback_mode_label},
    kit::{self, Appearance, Glyph, IconSize, MenuLine, MenuScroll},
};
use gpui::{
    Bounds, Context, Div, FocusHandle, KeyDownEvent, Pixels, Role, Stateful, Toggled, Window, div,
    prelude::*, px,
};
use iris_app::{PlaybackMode, shortcuts::Command as Shortcut};
use std::{cell::Cell, rc::Rc};

const WIDTH: f32 = 236.;
const MODES: [PlaybackMode; 5] = [
    PlaybackMode::Pause,
    PlaybackMode::Next,
    PlaybackMode::RepeatAll,
    PlaybackMode::Loop,
    PlaybackMode::Shuffle,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Mode(PlaybackMode),
    Open(Shortcut),
    Run(Command),
}

/// The keyboard visits these in the order in which they are drawn.
const MORE: [Item; 14] = [
    Item::Open(Shortcut::OpenFile),
    Item::Open(Shortcut::OpenFolder),
    Item::Open(Shortcut::OpenUrl),
    Item::Run(Command::Add),
    Item::Run(Command::Collection),
    Item::Run(Command::Filmstrip),
    Item::Run(Command::Filter(Filter::All)),
    Item::Run(Command::Filter(Filter::Photos)),
    Item::Run(Command::Filter(Filter::Media)),
    Item::Run(Command::Compact(true)),
    Item::Run(Command::Compact(false)),
    Item::Run(Command::Right(false)),
    Item::Run(Command::Right(true)),
    Item::Run(Command::Hover),
];

impl Item {
    fn id(self) -> &'static str {
        match self {
            Self::Mode(PlaybackMode::Pause) => "queue-end-pause",
            Self::Mode(PlaybackMode::Next) => "queue-end-next",
            Self::Mode(PlaybackMode::RepeatAll) => "queue-end-repeat",
            Self::Mode(PlaybackMode::Loop) => "queue-end-loop",
            Self::Mode(PlaybackMode::Shuffle) => "queue-end-shuffle",
            Self::Open(Shortcut::OpenFile) => "gallery-open-file",
            Self::Open(Shortcut::OpenFolder) => "gallery-open-folder",
            Self::Open(_) => "gallery-open-url",
            Self::Run(command) => command.id(),
        }
    }

    fn label(self, a: Appearance) -> &'static str {
        match self {
            Self::Mode(mode) => playback_mode_label(mode, a),
            Self::Open(Shortcut::OpenFile) => a.label("打开文件", "Open file"),
            Self::Open(Shortcut::OpenFolder) => a.label("打开文件夹", "Open folder"),
            Self::Open(_) => a.label("打开网址", "Open URL"),
            Self::Run(command) => command.label(a),
        }
    }

    fn glyph(self) -> Glyph {
        match self {
            Self::Mode(mode) => playback_mode_glyph(mode),
            Self::Open(Shortcut::OpenFile) => Glyph::FolderOpen,
            Self::Open(Shortcut::OpenUrl) => Glyph::Globe,
            Self::Run(Command::Add) => Glyph::Plus,
            Self::Run(Command::Collection) => Glyph::Star,
            Self::Run(Command::Filmstrip) => Glyph::Filmstrip,
            _ => Glyph::Folder,
        }
    }
}

impl Command {
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Lists => "gallery-playlists",
            Self::Files => "gallery-files",
            Self::Close => "gallery-close",
            Self::Cancel => "gallery-cancel",
            Self::Add => "gallery-add",
            Self::Collection => "gallery-library",
            Self::Filmstrip => "gallery-filmstrip",
            Self::Filter(Filter::All) => "gallery-all",
            Self::Filter(Filter::Photos) => "gallery-photos",
            Self::Filter(Filter::Media) => "gallery-media",
            Self::Compact(true) => "gallery-rows",
            Self::Compact(false) => "gallery-covers",
            Self::Right(false) => "gallery-left",
            Self::Right(true) => "gallery-right",
            Self::Hover => "gallery-hover",
        }
    }

    pub(super) fn label(self, a: Appearance) -> &'static str {
        match self {
            Self::Lists => a.label("播放列表", "Playlists"),
            Self::Files => a.label("文件", "Files"),
            Self::Close => a.label("收起侧栏", "Close sidebar"),
            Self::Cancel => a.label("取消扫描", "Cancel scan"),
            Self::Add => a.label("添加目录到资料库", "Add folder to library"),
            Self::Collection => a.label("资料库", "Library"),
            Self::Filmstrip => a.label("胶片条", "Filmstrip"),
            Self::Filter(Filter::All) => a.label("全部", "All"),
            Self::Filter(Filter::Photos) => a.label("图片", "Photos"),
            Self::Filter(Filter::Media) => a.label("影音", "A/V"),
            Self::Compact(true) => a.label("列表", "List"),
            Self::Compact(false) => a.label("封面", "Covers"),
            Self::Right(false) => a.label("左", "Left"),
            Self::Right(true) => a.label("右", "Right"),
            Self::Hover => a.label("移到窗口边缘时展开", "Open at window edge"),
        }
    }
}

#[derive(Default)]
pub(super) struct Menus {
    /// The header strip. Both menus hang from it.
    anchor: Rc<Cell<Bounds<Pixels>>>,
    open: Option<Rc<Menu>>,
}

struct Menu {
    head: Head,
    rows: Vec<(Item, FocusHandle)>,
    scroll: MenuScroll,
}

impl Menus {
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(super) fn clear(&mut self) {
        self.open = None;
    }
}

impl Desktop {
    fn gallery_item_on(&self, item: Item) -> bool {
        let gallery = &self.gallery;
        match item {
            Item::Mode(mode) => self.player.playback_mode() == mode,
            Item::Run(Command::Filter(filter)) => gallery.rows.filter == filter,
            Item::Run(Command::Compact(compact)) => gallery.rows.compact == compact,
            Item::Run(Command::Right(right)) => gallery.dock.right == right,
            Item::Run(Command::Hover) => gallery.hover,
            _ => false,
        }
    }

    fn gallery_item_visible(&self, item: Item) -> bool {
        let gallery = &self.gallery;
        let files = gallery.files();
        match item {
            Item::Mode(_) => self.playback_mode_available(),
            Item::Open(command) => self.command_available(command, self.command_owner()),
            Item::Run(Command::Add | Command::Collection) => {
                self.library_available()
                    && !self.library_scanning()
                    && (item == Item::Run(Command::Add) || gallery.collection.is_none())
            }
            Item::Run(Command::Filmstrip) => files && self.filmstrip_available(),
            Item::Run(Command::Filter(_)) => files && gallery.rows.filterable(),
            Item::Run(Command::Compact(_)) => files && gallery.rows.has_covers,
            Item::Run(_) => true,
        }
    }

    fn playback_mode_available(&self) -> bool {
        self.player.queue_target().is_some()
            && !self.player.state().still_image
            && !self.live_playback()
    }

    fn show_gallery_menu(
        &mut self,
        head: Head,
        origin: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.gallery_enabled() || self.gallery.confirming() {
            return;
        }
        let Some(panel) = &mut self.gallery.panel else {
            return;
        };
        if &panel.head[head as usize] != origin {
            return;
        }
        panel.preview = false;
        self.gallery.cancel_drag(cx);
        let items: Vec<_> = match head {
            Head::Mode => MODES.into_iter().map(Item::Mode).collect(),
            _ => MORE.to_vec(),
        };
        let rows: Vec<_> = items
            .into_iter()
            .filter(|item| self.gallery_item_visible(*item))
            .map(|item| (item, cx.focus_handle()))
            .collect();
        let start = rows
            .iter()
            .find(|(item, _)| head == Head::Mode && self.gallery_item_on(*item))
            .or(rows.first());
        let Some((_, focus)) = start else {
            return;
        };
        window.focus(focus, cx);
        self.message = None;
        self.gallery.menus.open = Some(Rc::new(Menu {
            head,
            rows,
            scroll: MenuScroll::default(),
        }));
        cx.notify();
    }

    fn dismiss_gallery_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.gallery.menus.open.take() {
            if menu.rows.iter().any(|(_, focus)| focus.is_focused(window))
                && let Some(panel) = &self.gallery.panel
            {
                window.focus(&panel.head[menu.head as usize], cx);
            }
            cx.notify();
        }
    }

    fn gallery_item(
        &mut self,
        item: Item,
        origin: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .gallery
            .menus
            .open
            .as_ref()
            .is_some_and(|menu| menu.rows.iter().any(|(_, focus)| focus == origin))
            || !self.gallery_item_visible(item)
        {
            return;
        }
        // The next panel remembers the current focus as the place to return to.
        self.dismiss_gallery_menu(window, cx);
        match item {
            Item::Mode(mode) => {
                self.player.set_playback_mode(mode);
                let value = crate::ui::windows::playback_mode_to_str(mode);
                self.save_preference(iris_data::config::Change::EndBehavior(value.to_owned()), cx);
            }
            Item::Open(command) => {
                self.execute_command(command, self.command_owner(), window, cx);
            }
            Item::Run(command) => {
                self.gallery_command(&self.gallery.mount.clone(), command, window, cx);
            }
        }
    }

    pub(in crate::ui) fn gallery_menu_open(&self) -> bool {
        self.gallery.menus.is_open()
    }

    pub(in crate::ui) fn gallery_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.gallery.menus.open.clone() else {
            return;
        };
        if event.keystroke.key == "escape" {
            self.dismiss_gallery_menu(window, cx);
        } else {
            let rows: Vec<_> = menu
                .rows
                .iter()
                .filter(|(item, _)| self.gallery_item_visible(*item))
                .map(|(_, focus)| focus)
                .collect();
            if !kit::menu_step(&rows, &event.keystroke, window, cx) {
                return;
            }
            cx.notify();
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn gallery_control(
        &self,
        panel: &Panel,
        head: Head,
        a: Appearance,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let command = CONTROLS[head as usize];
        let mount = self.gallery.mount.clone();
        command_button(
            command.id(),
            command.label(a),
            &panel.head[head as usize],
            cx,
            move |view, window, cx| view.gallery_command(&mount, command, window, cx),
        )
    }

    /// Two views on the left. What happens at the end of an item, the menu and
    /// Close on the right.
    pub(super) fn gallery_header(
        &self,
        panel: &Panel,
        width: f32,
        a: Appearance,
        cx: &Context<Self>,
    ) -> Div {
        let t = a.tokens();
        let gallery = &self.gallery;
        let open = gallery.menus.open.as_ref().map(|menu| menu.head);
        let tab = |head: Head, active: bool| {
            let label = CONTROLS[head as usize].label(a);
            self.gallery_control(panel, head, a, cx)
                .aria_selected(active)
                .flex_none()
                .h_full()
                .px(px(3.))
                .flex()
                .items_center()
                .border_1()
                .border_color(gpui::rgba(0))
                .relative()
                .cursor_pointer()
                .whitespace_nowrap()
                .text_size(t.text_md)
                .text_color(if active { t.text } else { t.text_dim })
                .when(!active, |el| el.hover(move |s| s.text_color(t.text)))
                .focus_visible(move |s| s.border_color(t.accent))
                .child(label)
                .when(active, |el| {
                    el.child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .h(px(2.))
                            .bg(t.accent),
                    )
                })
        };
        let menu = |head: Head, id: &'static str, label: &'static str| {
            let focus = &panel.head[head as usize];
            let origin = focus.clone();
            command_button(id, label, focus, cx, move |view, window, cx| {
                view.show_gallery_menu(head, &origin, window, cx)
            })
            .aria_expanded(open == Some(head))
        };
        let mode = self.playback_mode_available().then(|| {
            let mode = self.player.playback_mode();
            let caption = playback_mode_label(mode, a);
            let button = menu(Head::Mode, "queue-end", a.label("播完后", "When it ends"))
                .aria_description(caption);
            let selected = open == Some(Head::Mode);
            // Name the setting only where both tabs still fit beside it.
            if width >= (if a.english() { 328. } else { 264. }) * t.ui_scale.max(1.) {
                kit::style_mono_button(button, selected, false, t)
                    .font_family(t.font_ui)
                    .px(px(6.))
                    .gap(px(6.))
                    .child(kit::icons::muted(
                        playback_mode_glyph(mode),
                        IconSize::Sm,
                        t,
                    ))
                    .child(caption)
            } else {
                kit::style_icon_button(button, playback_mode_glyph(mode), true, selected, false, t)
                    .when(!selected, |v| {
                        v.tooltip(kit::tooltip_view(t, caption, None))
                    })
            }
        });
        let more = a.label("更多", "More");
        let close = Command::Close.label(a);
        let anchor = gallery.menus.anchor.clone();
        div()
            .flex_none()
            .w_full()
            .h(t.titlebar_h)
            .border_b_1()
            .border_color(t.line)
            .on_children_prepainted(move |children, _, _| {
                if let Some(row) = children.first() {
                    anchor.set(*row);
                }
            })
            .child(
                div()
                    .size_full()
                    .pl(px(8.))
                    .pr(px(6.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .h_full()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .when(self.library_available() && !self.library_scanning(), |el| {
                                el.child(tab(Head::Lists, gallery.lists.view.is_some()))
                            })
                            .child(tab(Head::Files, gallery.files())),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .children(mode)
                            .child(
                                kit::style_icon_button(
                                    menu(Head::More, "gallery-more", more),
                                    Glyph::More,
                                    true,
                                    open == Some(Head::More),
                                    false,
                                    t,
                                )
                                .when(open != Some(Head::More), |v| {
                                    v.tooltip(kit::tooltip_view(t, more, None))
                                }),
                            )
                            .child(
                                kit::style_icon_button(
                                    self.gallery_control(panel, Head::Close, a, cx),
                                    Glyph::Close,
                                    true,
                                    false,
                                    false,
                                    t,
                                )
                                .tooltip(kit::tooltip_view(t, close, None)),
                            ),
                    ),
            )
    }

    pub(in crate::ui) fn gallery_menu_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let menu = self.gallery.menus.open.as_ref()?;
        self.gallery.panel.as_ref()?;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let rows: Vec<_> = menu
            .rows
            .iter()
            .filter(|(item, _)| self.gallery_item_visible(*item))
            .collect();
        let control = |item: Item, focus: &FocusHandle| {
            let origin = focus.clone();
            command_button(
                item.id(),
                item.label(a),
                focus,
                cx,
                move |view, window, cx| view.gallery_item(item, &origin, window, cx),
            )
        };
        let toggled = |on| if on { Toggled::True } else { Toggled::False };
        let line = |item: Item| -> Option<MenuLine> {
            let (_, focus) = rows.iter().find(|(row, _)| *row == item)?;
            let on = self.gallery_item_on(item);
            let label = item.label(a);
            let control = control(item, focus);
            let line = match item {
                Item::Mode(_) => kit::menu_line(control.aria_toggled(toggled(on)), t)
                    .when(on, |el| el.bg(t.selected))
                    .child(kit::menu_label(item.glyph(), label, t))
                    .when(on, |el| {
                        el.child(kit::icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
                    }),
                Item::Run(Command::Hover) => {
                    kit::menu_switch(control.aria_toggled(toggled(on)), label, None, on, t)
                }
                _ => {
                    let hint = match item {
                        Item::Open(command) => self.key_hint(command),
                        _ => None,
                    };
                    kit::menu_line(control, t)
                        .when_some(hint.clone(), |el, keys| el.aria_keyshortcuts(keys))
                        .child(kit::menu_label(item.glyph(), label, t))
                        .when_some(hint, |el, keys| el.child(kit::menu_value(keys, t)))
                }
            };
            Some((focus.is_focused(window), line.into_any_element()))
        };
        let choice = |caption: &'static str, pick: fn(Command) -> bool| -> Option<MenuLine> {
            let mut focused = false;
            let segments: Vec<_> = rows
                .iter()
                .filter(|(item, _)| matches!(item, Item::Run(command) if pick(*command)))
                .enumerate()
                .map(|(index, (item, focus))| {
                    focused |= focus.is_focused(window);
                    let on = self.gallery_item_on(*item);
                    kit::style_segment(
                        control(*item, focus).aria_toggled(toggled(on)),
                        index,
                        on,
                        false,
                        t,
                    )
                    .child(item.label(a))
                })
                .collect();
            (!segments.is_empty()).then(|| {
                let line = kit::menu_group(t)
                    .py(px(3.))
                    .child(kit::ellipsis_text(caption).flex_1())
                    .child(
                        kit::segmented_bar(t)
                            .flex_none()
                            .w_auto()
                            .children(segments),
                    );
                (focused, line.into_any_element())
            })
        };
        let anchor = self.gallery.menus.anchor.get();
        let view = window.viewport_size();
        let gap = px(6.);
        let width = (WIDTH * t.ui_scale.max(1.))
            .min(f32::from(view.width - gap * 2.))
            .max(160.);
        let right = (view.width - anchor.right() + gap)
            .min(view.width - px(width) - gap)
            .max(gap);
        let top = anchor.bottom() + px(4.);
        let height = f32::from(view.height - top - gap).max(120.);
        let title = match menu.head {
            Head::Mode => a.label("播完后", "When it ends"),
            _ => a.label("更多", "More"),
        };
        let lines: Vec<_> = if menu.head == Head::Mode {
            let caption = div()
                .flex_none()
                .px(px(11.))
                .py(px(4.))
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(title);
            [(false, caption.into_any_element())]
                .into_iter()
                .chain(MODES.into_iter().filter_map(|mode| line(Item::Mode(mode))))
                .collect()
        } else {
            MORE[..6]
                .iter()
                .filter_map(|item| line(*item))
                .chain([(false, kit::menu_divider(t).into_any_element())])
                .chain(choice(a.label("只看", "Show"), |command| {
                    matches!(command, Command::Filter(_))
                }))
                .chain(choice(a.label("显示", "View"), |command| {
                    matches!(command, Command::Compact(_))
                }))
                .chain(choice(a.label("停靠", "Dock"), |command| {
                    matches!(command, Command::Right(_))
                }))
                .chain(MORE[13..].iter().filter_map(|item| line(*item)))
                .collect()
        };
        let panel = kit::menu_panel("gallery-menu", width, height, &menu.scroll, lines, t)
            .right(right)
            .top(top)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .aria_label(title)
            .font_family(t.font_ui)
            .text_color(t.text);
        let weak = cx.weak_entity();
        Some(
            kit::menu_backdrop("gallery-menu-backdrop", move |window, cx| {
                let _ = weak.update(cx, |view, cx| view.dismiss_gallery_menu(window, cx));
            })
            .child(panel),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_menu_row_has_a_unique_public_identity() {
        let items: Vec<_> = MODES.into_iter().map(Item::Mode).chain(MORE).collect();
        let ids: HashSet<_> = items.iter().map(|item| item.id()).collect();
        assert_eq!(ids.len(), items.len());
    }
}
