//! Menus and short lists that lie over the view.
use super::super::{NotesEvent, Spot};
use super::{
    NotesView, keys,
    parts::{head_height, section_head},
    progress::Job,
};
use crate::ui::{
    context_menu::{ContextMenuKey, ContextMenuState, MenuEntry, render_context_menu},
    kit,
};
use gpui::{
    AnyElement, Context, Pixels, Point, Role, SharedString, Window, anchored, deferred, div, point,
    prelude::*, px,
};
use iris_data::annotations::Original;
use iris_editor::Selection;
use std::sync::Arc;

const LIST_W: f32 = 260.;
const LIST_H: f32 = 340.;

pub(super) enum Popup {
    Menu(ContextMenuState<Option<u64>>),
    Outline {
        selected: usize,
    },
    Related {
        selected: usize,
    },
    Originals {
        rows: Vec<(String, Arc<Original>)>,
        selected: usize,
    },
}

impl NotesView {
    pub(super) fn open_menu(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let tab = self.active;
        let (a, mut entries) = (self.appearance, Vec::new());
        let item = |id, zh, en| MenuEntry::action(id, a.label(zh, en).to_owned());
        if let Some(tab) = tab.and_then(|id| self.tab(id)) {
            let changed = tab
                .saved_text
                .as_deref()
                .is_some_and(|s| s != tab.editor.read(cx).committed_text());
            entries.extend([
                item("note-save", "保存", "Save")
                    .shortcut(keys::main_hint("S"))
                    .enabled(tab.progress.dirty()),
                item(
                    "note-revert",
                    "恢复到上次保存的内容",
                    "Go back to the saved text",
                )
                .enabled(changed),
                item("note-export", "导出 ZIP", "Export ZIP")
                    .enabled(!tab.reading.title.is_empty()),
                item("note-close", "关闭", "Close").shortcut(keys::main_hint("W")),
                MenuEntry::Separator,
            ]);
        }
        let (headings, linked) = (
            self.active().map_or(0, |tab| tab.reading.outline.len()),
            self.related.len(),
        );
        if tab.is_some() {
            entries.extend([
                item("note-outline", "大纲", "Outline").enabled(headings > 0),
                item("note-related", "关联内容", "Linked files").enabled(linked > 0),
                MenuEntry::toggle(
                    "note-split",
                    a.label("显示预览", "Show the preview"),
                    self.split,
                ),
            ]);
        }
        if !self.docked && self.media.is_some() {
            let label = a.label("只跟随这个播放窗口", "Follow only this player");
            entries.push(MenuEntry::toggle("note-fix", label, self.fixed));
        }
        if !entries.is_empty() {
            entries.push(MenuEntry::Separator);
        }
        entries.extend([
            item("note-new", "新建笔记", "New note").shortcut(keys::main_hint("N")),
            item("note-originals", "找回原文", "Recover lost text"),
        ]);
        self.popup = Some(Popup::Menu(ContextMenuState::new(
            [at.x.into(), at.y.into()],
            entries,
            tab,
        )));
        cx.notify();
    }

    fn choose(&mut self, action: &str, cx: &mut Context<Self>) {
        let target = match self.popup.take() {
            Some(Popup::Menu(menu)) => menu.target,
            _ => None,
        };
        cx.notify();
        match (action, target) {
            ("note-new", _) => self.new_note(cx),
            ("note-originals", _) => self.find_originals(cx),
            ("note-outline", _) => {
                let selected = self.section(cx).unwrap_or(0);
                self.popup = Some(Popup::Outline { selected });
            }
            ("note-related", _) => self.popup = Some(Popup::Related { selected: 0 }),
            ("note-split", _) => self.set_split(!self.split, cx),
            ("note-fix", _) => cx.emit(NotesEvent::Fix),
            ("note-save", Some(id)) => self.want(id, Job::Save, cx),
            ("note-revert", Some(id)) => self.revert(id, cx),
            ("note-export", Some(id)) => self.export(id, cx),
            ("note-close", Some(id)) => self.close_tab(id, cx),
            _ => {}
        }
    }

    pub(super) fn go_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.later(cx, move |view, window, cx| {
            if let Some(tab) = view.active() {
                tab.editor
                    .clone()
                    .update(cx, |e, cx| e.select(Selection::caret(offset), window, cx));
            }
        });
        self.focus_editor(cx);
    }

    fn pick(&mut self, at: usize, cx: &mut Context<Self>) {
        match self.popup.take() {
            Some(Popup::Outline { .. }) => {
                if let Some(offset) = self
                    .active()
                    .and_then(|t| t.reading.outline.get(at))
                    .map(|h| h.offset)
                {
                    self.go_to(offset, cx);
                }
            }
            Some(Popup::Related { .. }) => {
                if let Some(place) = self.related.get(at).cloned() {
                    self.jump(place, Spot::Start, cx);
                }
            }
            Some(Popup::Originals { mut rows, .. }) if at < rows.len() => {
                self.recover(rows.swap_remove(at).1, cx)
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn popup_key(
        &mut self,
        key: &str,
        held: keys::Held,
        cx: &mut Context<Self>,
    ) -> bool {
        let headings = self.active().map_or(0, |tab| tab.reading.outline.len());
        let linked = self.related.len();
        let Some(popup) = &mut self.popup else {
            return false;
        };
        if keys::command(key, held).is_some() {
            self.popup = None;
            cx.notify();
            return false;
        }
        let (count, selected) = match popup {
            Popup::Menu(menu) => {
                match menu.handle_key(key) {
                    ContextMenuKey::Activate(id) => self.choose(id, cx),
                    ContextMenuKey::Dismiss => self.popup = None,
                    ContextMenuKey::Moved | ContextMenuKey::Ignore => {}
                }
                cx.notify();
                return true;
            }
            Popup::Outline { selected } => (headings, selected),
            Popup::Related { selected } => (linked, selected),
            Popup::Originals { rows, selected } => (rows.len(), selected),
        };
        match key {
            "escape" => self.popup = None,
            "enter" | "space" if count > 0 => {
                let at = (*selected).min(count - 1);
                self.pick(at, cx);
            }
            "up" => *selected = (*selected).min(count.saturating_sub(1)).saturating_sub(1),
            "down" => *selected = (*selected + 1).min(count.saturating_sub(1)),
            _ => {}
        }
        cx.notify();
        true
    }

    pub(super) fn render_popup(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popup = self.popup.as_ref()?;
        let (a, viewport, weak) = (self.appearance, window.viewport_size(), cx.weak_entity());
        let t = a.tokens();
        let dismiss = {
            let weak = weak.clone();
            move |_: &mut Window, cx: &mut gpui::App| {
                _ = weak.update(cx, |v, cx| {
                    v.popup = None;
                    cx.notify();
                });
            }
        };
        let layer = match popup {
            Popup::Menu(menu) => render_context_menu(
                "notes-menu",
                menu.origin,
                &menu.entries,
                menu.selected,
                a,
                [viewport.width.into(), viewport.height.into()],
                move |id, _, cx| _ = weak.update(cx, |v, cx| v.choose(id, cx)),
                dismiss,
            ),
            Popup::Outline { selected }
            | Popup::Related { selected }
            | Popup::Originals { selected, .. } => {
                let (name, rows): (_, Vec<(SharedString, u8)>) = match popup {
                    Popup::Originals { rows, .. } => (
                        a.label("找回原文", "Recover lost text"),
                        rows.iter().map(|(t, _)| (self.named(t), 1)).collect(),
                    ),
                    Popup::Related { .. } => (
                        a.label("关联内容", "Linked files"),
                        self.related
                            .iter()
                            .map(|place| (place.title.clone().into(), 1))
                            .collect(),
                    ),
                    _ => (
                        a.label("大纲", "Outline"),
                        self.active().map_or_else(Vec::new, |tab| {
                            tab.reading
                                .outline
                                .iter()
                                .map(|h| (h.text.clone().into(), h.level))
                                .collect()
                        }),
                    ),
                };
                div()
                    .absolute()
                    .inset_0()
                    .child(kit::menu_backdrop("notes-popup-backdrop", dismiss))
                    .child(
                        kit::floating_surface(t)
                            .id("notes-popup")
                            .accessibility_id("notes-popup")
                            .role(Role::List)
                            .aria_label(name)
                            .absolute()
                            .top(if self.docked {
                                self.area.get().top()
                            } else {
                                px(head_height(t))
                            })
                            .right(px(12.))
                            .w(px(LIST_W * t.ui_scale.max(1.)))
                            .max_h(px(LIST_H).min(viewport.height * 0.7))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .p(px(4.))
                            .child(section_head(name, t))
                            .children(rows.into_iter().enumerate().map(|(at, (label, level))| {
                                self.list_row(
                                    ("notes-popup-row", Some(at)),
                                    label.clone(),
                                    at == *selected,
                                    window,
                                    cx,
                                    move |v, _, cx| v.pick(at, cx),
                                )
                                .pl(indent(level))
                                .child(kit::ellipsis_text(label).flex_1())
                            })),
                    )
                    .into_any_element()
            }
        };
        Some(
            deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .relative()
                        .w(viewport.width)
                        .h(viewport.height)
                        .font_family(SharedString::from(a.ui_font_name().to_owned()))
                        .text_color(t.text)
                        .child(layer),
                ),
            )
            .into_any_element(),
        )
    }

    pub(super) fn named(&self, title: &str) -> SharedString {
        if title.is_empty() {
            self.appearance.label("未命名", "Untitled").into()
        } else {
            title.to_owned().into()
        }
    }
}

pub(super) fn indent(level: u8) -> Pixels {
    px(10. + 14. * f32::from(level.saturating_sub(1).min(5)))
}
