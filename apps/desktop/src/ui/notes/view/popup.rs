//! Menus and short lists that lie over the view.
use super::{NotesView, keys, progress::Job, strip::focus};
use crate::ui::{
    context_menu::{ContextMenuKey, ContextMenuState, MenuEntry, render_context_menu},
    kit::{self, Button, ListRowStyle, RowDensity},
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
    /// For one tab, or for the view as a whole.
    Menu(ContextMenuState<Option<u64>>),
    Outline {
        selected: usize,
    },
    Originals {
        rows: Vec<(String, Arc<Original>)>,
        selected: usize,
    },
}

impl NotesView {
    pub(super) fn open_menu(
        &mut self,
        at: Point<Pixels>,
        tab: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let a = self.appearance;
        let mut entries = Vec::new();
        if let Some(tab) = tab.and_then(|id| self.tab(id)) {
            let changed = tab
                .saved_text
                .as_deref()
                .is_some_and(|saved| saved != tab.editor.read(cx).text());
            entries.extend([
                MenuEntry::action("note-save", a.label("保存", "Save").to_owned())
                    .shortcut(keys::main_hint("S"))
                    .enabled(tab.progress.dirty()),
                MenuEntry::action(
                    "note-revert",
                    a.label("恢复到上次保存的内容", "Go back to the saved text")
                        .to_owned(),
                )
                .enabled(changed),
                MenuEntry::action("note-export", a.label("导出 ZIP", "Export ZIP").to_owned())
                    .enabled(!tab.reading.title.is_empty()),
                MenuEntry::action("note-close", a.label("关闭", "Close").to_owned())
                    .shortcut(keys::main_hint("W")),
                MenuEntry::Separator,
            ]);
        }
        entries.extend([
            MenuEntry::action("note-new", a.label("新建笔记", "New note").to_owned())
                .shortcut(keys::main_hint("N")),
            MenuEntry::action(
                "note-originals",
                a.label("找回原文", "Recover lost text").to_owned(),
            ),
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
                tab.editor.clone().update(cx, |editor, cx| {
                    editor.select(Selection::caret(offset), window, cx);
                });
            }
        });
        self.focus_editor(cx);
    }

    fn pick(&mut self, at: usize, cx: &mut Context<Self>) {
        match self.popup.take() {
            Some(Popup::Outline { .. }) => {
                let offset = self
                    .active()
                    .and_then(|tab| tab.reading.outline.get(at))
                    .map(|heading| heading.offset);
                if let Some(offset) = offset {
                    self.go_to(offset, cx);
                }
            }
            Some(Popup::Originals { mut rows, .. }) if at < rows.len() => {
                self.recover(rows.swap_remove(at).1, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// An open popup keeps every key away from the text below it.
    pub(super) fn popup_key(
        &mut self,
        key: &str,
        held: keys::Held,
        cx: &mut Context<Self>,
    ) -> bool {
        let headings = self.active().map_or(0, |tab| tab.reading.outline.len());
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
            Popup::Originals { rows, selected } => (rows.len(), selected),
        };
        match key {
            "escape" => self.popup = None,
            "enter" | "space" => {
                let at = *selected;
                self.pick(at, cx);
            }
            "up" => *selected = selected.saturating_sub(1),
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
        let a = self.appearance;
        let t = a.tokens();
        let viewport = window.viewport_size();
        let weak = cx.weak_entity();
        let dismiss = {
            let weak = weak.clone();
            move |_: &mut Window, cx: &mut gpui::App| {
                let _ = weak.update(cx, |view, cx| {
                    view.popup = None;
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
                move |id, _, cx| {
                    let _ = weak.update(cx, |view, cx| view.choose(id, cx));
                },
                dismiss,
            ),
            Popup::Outline { .. } | Popup::Originals { .. } => {
                let (name, rows, selected): (_, Vec<(SharedString, u8)>, _) = match popup {
                    Popup::Originals { rows, selected } => (
                        a.label("找回原文", "Recover lost text"),
                        rows.iter()
                            .map(|(title, _)| (self.named(title), 1))
                            .collect(),
                        *selected,
                    ),
                    _ => (
                        a.label("大纲", "Outline"),
                        self.active().map_or_else(Vec::new, |tab| {
                            tab.reading
                                .outline
                                .iter()
                                .map(|heading| (heading.text.clone().into(), heading.level))
                                .collect()
                        }),
                        match popup {
                            Popup::Outline { selected } => *selected,
                            _ => 0,
                        },
                    ),
                };
                let rows = rows
                    .into_iter()
                    .enumerate()
                    .map(|(at, (label, level))| {
                        let id = ("notes-popup-row", at);
                        let row = Button::surface(id, label.clone(), None, None, t)
                            .accessibility_id(format!("notes-popup-row-{at}"))
                            .focus_handle(&focus(window, id, cx))
                            .on_activate(cx, move |view, _, cx| view.pick(at, cx));
                        kit::style_list_row(
                            row,
                            ListRowStyle::new(RowDensity::Standard).selected(at == selected),
                            t,
                        )
                        .pl(indent(level))
                        .child(kit::ellipsis_text(label).flex_1())
                    })
                    .collect::<Vec<_>>();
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
                            .top(t.titlebar_h + t.control_h_md)
                            .right(px(8.))
                            .w(px(LIST_W * t.ui_scale.max(1.)))
                            .max_h(px(LIST_H).min(viewport.height * 0.7))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .p(px(4.))
                            .child(kit::section_label(name, t).px(px(10.)).py(t.sp_1))
                            .children(rows),
                    )
                    .into_any_element()
            }
        };
        // Window coordinates, wherever the view itself is placed.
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
            self.appearance
                .label("未命名", "Untitled")
                .to_owned()
                .into()
        } else {
            title.to_owned().into()
        }
    }
}

/// Deeper headings stand further in.
pub(super) fn indent(level: u8) -> Pixels {
    px(10. + 14. * f32::from(level.saturating_sub(1).min(5)))
}
