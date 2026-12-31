//! What lies below the text: other notes, buttons that ask the player for
//! something, messages, and the status line.
use super::super::{Insert, NotesEvent};
use super::{
    NotesView, keys,
    strip::focus,
    tabs::note_of,
    text::{clock, grouped},
};
use crate::ui::kit::{self, BannerTone, Button, ThemeTokens};
use gpui::{AnyElement, Context, Div, SharedString, Window, div, prelude::*, px};
use iris_plugin_host::highlights::NoteTarget;

const RECENT: usize = 6;

impl NotesView {
    fn insert_button(
        &self,
        insert: Insert,
        plain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let a = self.appearance;
        let t = a.tokens();
        let (id, label) = match insert {
            Insert::Time => ("notes-insert-time", a.label("时间", "Time")),
            Insert::Frame => ("notes-insert-frame", a.label("画面", "Frame")),
            Insert::Caption => ("notes-insert-caption", a.label("字幕", "Caption")),
            Insert::Point => ("notes-insert-point", a.label("标记位置", "Mark a point")),
        };
        let button = if plain {
            Button::ghost(id, label, t)
        } else {
            Button::secondary(id, label, t)
        };
        button
            .accessibility_id(id)
            .focus_handle(&focus(window, id, cx))
            .on_activate(cx, move |_, _, cx| cx.emit(NotesEvent::Insert(insert)))
            .children(keys::insert_hint(insert).map(|hint| {
                div()
                    .flex_none()
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(hint)
            }))
            .into_any_element()
    }

    fn insert_buttons(
        &self,
        plain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let kinds = self.media.as_ref().map(|media| keys::inserts(media.kind));
        kinds
            .unwrap_or_default()
            .iter()
            .map(|insert| self.insert_button(*insert, plain, window, cx))
            .collect()
    }

    /// The row of buttons beside a player.
    pub(super) fn render_inserts(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let t = self.appearance.tokens();
        let buttons = self.insert_buttons(false, window, cx);
        (!buttons.is_empty()).then(|| {
            div()
                .flex_none()
                .w_full()
                .px(t.sp_2)
                .py(t.sp_2)
                .flex()
                .flex_wrap()
                .gap(t.sp_2)
                .border_t_1()
                .border_color(t.line)
                .children(buttons)
        })
    }

    pub(super) fn render_notice(&self, t: ThemeTokens) -> Option<Div> {
        let (message, tone) = self.notice.clone()?;
        Some(
            div()
                .flex_none()
                .w_full()
                .px(t.sp_3)
                .py(t.sp_2)
                .border_t_1()
                .border_color(t.line)
                .bg(t.surface_raised)
                .child(kit::status_banner("notes-notice", message, tone, t)),
        )
    }

    /// The saved file cannot be replaced, and only the user decides on a copy.
    pub(super) fn render_damaged(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let tab = self.active().filter(|tab| tab.damaged)?;
        let (a, id) = (self.appearance, tab.id);
        let t = a.tokens();
        let name = "notes-save-copy";
        Some(
            div()
                .flex_none()
                .w_full()
                .px(t.sp_3)
                .py(t.sp_2)
                .flex()
                .items_center()
                .gap(t.sp_2)
                .border_t_1()
                .border_color(t.line)
                .bg(t.surface_raised)
                .child(
                    kit::status_banner(
                        "notes-damaged",
                        a.label(
                            "这篇笔记的原文件损坏或不见了，没有覆盖它。你写的内容还在这里。",
                            "The original file of this note is damaged or missing and was left alone. Your text is still here.",
                        ),
                        BannerTone::Danger,
                        t,
                    )
                    .flex_1()
                    .min_w_0(),
                )
                .child(
                    Button::secondary(name, a.label("另存为副本", "Save as a copy"), t)
                        .accessibility_id(name)
                        .focus_handle(&focus(window, name, cx))
                        .disabled(!tab.progress.idle())
                        .on_activate(cx, move |view, _, cx| view.save_copy(id, cx)),
                ),
        )
    }

    pub(super) fn render_status(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let a = self.appearance;
        let t = a.tokens();
        let english = a.english();
        let mut place = None;
        let mut facts: Vec<SharedString> = Vec::new();
        if let Some(media) = self.media.as_ref().filter(|_| !self.docked) {
            facts.push(match self.position {
                Some(at) => format!("{} {}", media.title, clock(at)).into(),
                None => media.title.clone().into(),
            });
        }
        let mut state = None;
        if let Some(tab) = self.active() {
            let editor = tab.editor.read(cx);
            let (line, carets) = (editor.line(), editor.selections().len());
            place = Some(match (english, carets) {
                (true, 1) => format!("Line {line}"),
                (true, n) => format!("Line {line}, {n} cursors"),
                (false, 1) => format!("第 {line} 行"),
                (false, n) => format!("第 {line} 行，{n} 个光标"),
            });
            let words = grouped(tab.reading.words);
            facts.push(if english {
                format!("{words} characters").into()
            } else {
                format!("{words} 字").into()
            });
            state = if tab.progress.failed {
                Some((a.label("保存失败", "Not saved"), true))
            } else if tab.progress.dirty() {
                Some((a.label("有未保存的修改", "Unsaved changes"), false))
            } else if tab.saved_text.is_some() {
                Some((a.label("已保存", "Saved"), false))
            } else {
                None
            };
        }
        let last = facts.pop();
        div()
            .flex_none()
            .w_full()
            .h(t.row_h)
            .px(t.sp_3)
            .flex()
            .items_center()
            .gap(t.sp_3)
            .border_t_1()
            .border_color(t.line)
            .bg(t.sidebar_bg)
            .text_size(t.text_xs)
            .text_color(t.text_dim)
            .whitespace_nowrap()
            .children(place.map(|text| div().flex_none().child(text)))
            .when(!self.docked, |v| {
                v.children(self.insert_buttons(true, window, cx))
            })
            .child(div().flex_1())
            // Only the file name may be cut short.
            .children(facts.into_iter().map(kit::ellipsis_text))
            .children(last.map(|text| {
                if self.active.is_some() {
                    div().flex_none().child(text)
                } else {
                    kit::ellipsis_text(text)
                }
            }))
            .children(state.map(|(text, failed)| {
                div()
                    .flex_none()
                    .when(failed, |v| v.text_color(t.danger))
                    .child(text)
            }))
    }

    /// Notes besides the open one that mention what is playing.
    pub(super) fn render_mentions(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let t = self.appearance.tokens();
        let open = self.active()?.note;
        let rows = self
            .mentions
            .iter()
            .enumerate()
            .filter(|(_, row)| note_of(row.key) != open)
            .map(|(at, row)| self.note_row("note-mention", at, row, window, cx))
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return None;
        }
        Some(
            div()
                .id("notes-mentions")
                .flex_none()
                .w_full()
                .max_h(t.row_h * 5.)
                .overflow_y_scroll()
                .px(t.sp_1)
                .py(t.sp_1)
                .border_t_1()
                .border_color(t.line)
                .child(
                    kit::section_label(
                        self.appearance
                            .label("其他提到它的笔记", "Other notes that mention this")
                            .to_owned(),
                        t,
                    )
                    .px(px(10.))
                    .py(t.sp_1),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    pub(super) fn render_empty(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let a = self.appearance;
        let t = a.tokens();
        let mut ways = Vec::new();
        if let Some(media) = &self.media {
            let key = media.key;
            let label = if a.english() {
                format!("Write about “{}”", media.title)
            } else {
                format!("为《{}》记一篇", media.title)
            };
            let row = Button::surface("notes-write-media", label.clone(), None, None, t)
                .accessibility_id("notes-write-media")
                .focus_handle(&focus(window, "notes-write-media", cx))
                .on_activate(cx, move |view, _, cx| {
                    view.create(NoteTarget::Media(key), String::new(), cx);
                });
            ways.push(way(row, label.into(), None, t));
        }
        let label = a.label("新建笔记", "New note");
        let row = Button::surface("notes-write", label, None, None, t)
            .accessibility_id("notes-write")
            .focus_handle(&focus(window, "notes-write", cx))
            .on_activate(cx, |view, _, cx| view.new_note(cx));
        ways.push(way(row, label.into(), Some(keys::main_hint("N")), t));

        let (heading, rows, name) = if self.mentions.is_empty() {
            (
                a.label("最近的笔记", "Recent notes"),
                &self.listing.rows,
                "note-recent",
            )
        } else {
            (
                a.label("提到它的笔记", "Notes that mention this"),
                &self.mentions,
                "note-mention",
            )
        };
        // A search in the sidebar is not a list of recent notes.
        let searching = !self.search.read(cx).text().trim().is_empty();
        let rows = if self.mentions.is_empty() && searching {
            Vec::new()
        } else {
            rows.iter()
                .take(RECENT)
                .enumerate()
                .map(|(at, row)| self.note_row(name, at, row, window, cx))
                .collect::<Vec<_>>()
        };
        div()
            .id("notes-empty")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .px(t.sp_4)
            .py(px(48.))
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(360. * t.ui_scale.max(1.)))
                    .flex()
                    .flex_col()
                    .children(ways)
                    .when(!rows.is_empty(), |v| {
                        v.child(
                            kit::section_label(heading, t)
                                .px(px(10.))
                                .pt(t.sp_4)
                                .pb(t.sp_1),
                        )
                        .children(rows)
                    }),
            )
            .into_any_element()
    }
}

fn way(
    row: gpui::Stateful<Div>,
    label: SharedString,
    hint: Option<SharedString>,
    t: ThemeTokens,
) -> AnyElement {
    kit::style_list_row(row, kit::ListRowStyle::new(kit::RowDensity::Standard), t)
        .text_color(t.accent)
        .hover(move |v| v.bg(t.hover))
        .child(kit::ellipsis_text(label).flex_1())
        .children(hint.map(|hint| {
            div()
                .flex_none()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child(hint)
        }))
        .into_any_element()
}
