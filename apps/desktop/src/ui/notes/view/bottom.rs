//! What lies below the text: other notes, insert buttons, notices, status line.
use super::super::{Insert, NotesEvent};
use super::{
    NotesView, keys,
    strip::{badge, bar, focus, section_head, vcol},
    tabs::note_of,
    text::grouped,
};
use crate::ui::kit::{self, BannerTone, Button, ThemeTokens};
use gpui::{AnyElement, Context, Div, SharedString, Window, div, prelude::*, px};
use iris_app::resume::clock;

const RECENT: usize = 6;

impl NotesView {
    fn insert_buttons(
        &self,
        plain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let a = self.appearance;
        let t = a.tokens();
        let kinds = self
            .media
            .as_ref()
            .map_or(&[][..], |m| keys::inserts(m.kind));
        kinds
            .iter()
            .map(|&insert| {
                let (id, zh, en) = match insert {
                    Insert::Time => ("notes-insert-time", "时间", "Time"),
                    Insert::Frame => ("notes-insert-frame", "画面", "Frame"),
                    Insert::Caption => ("notes-insert-caption", "字幕", "Caption"),
                    Insert::Point => ("notes-insert-point", "标记位置", "Mark a point"),
                };
                let label = a.label(zh, en);
                let btn = if plain {
                    Button::ghost(id, label, t)
                } else {
                    Button::secondary(id, label, t)
                };
                btn.accessibility_id(id)
                    .focus_handle(&focus(window, id, cx))
                    .on_activate(cx, move |_, _, cx| cx.emit(NotesEvent::Insert(insert)))
                    .child(badge(keys::insert_hint(insert), t.text_faint, t))
                    .into_any_element()
            })
            .collect()
    }

    pub(super) fn render_inserts(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let t = self.appearance.tokens();
        let buttons = self.insert_buttons(false, window, cx);
        (!buttons.is_empty()).then(|| {
            bar(t)
                .p(t.sp_2)
                .flex()
                .flex_wrap()
                .gap(t.sp_2)
                .children(buttons)
        })
    }

    pub(super) fn render_notice(&self, t: ThemeTokens) -> Option<Div> {
        let (message, tone) = self.notice.clone()?;
        Some(banner_strip(t).child(kit::status_banner("notes-notice", message, tone, t)))
    }

    pub(super) fn render_damaged(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let tab = self.active().filter(|tab| tab.damaged)?;
        let (a, id, name) = (self.appearance, tab.id, "notes-save-copy");
        let t = a.tokens();
        Some(
            banner_strip(t)
                .flex()
                .items_center()
                .gap(t.sp_2)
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
                        .on_activate(cx, move |v, _, cx| v.save_copy(id, cx)),
                ),
        )
    }

    pub(super) fn render_status(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let a = self.appearance;
        let (t, english) = (a.tokens(), a.english());
        let media_fact: Option<SharedString> =
            self.media
                .as_ref()
                .filter(|_| !self.docked)
                .map(|m| match self.position {
                    Some(at) => format!("{} {}", m.title, clock(at)).into(),
                    None => m.title.clone().into(),
                });
        let (place, words, state) = match self.active() {
            Some(tab) => {
                let editor = tab.editor.read(cx);
                let (line, carets) = (editor.line(), editor.selections().len());
                let place = match (english, carets) {
                    (true, 1) => format!("Line {line}"),
                    (true, n) => format!("Line {line}, {n} cursors"),
                    (false, 1) => format!("第 {line} 行"),
                    (false, n) => format!("第 {line} 行，{n} 个光标"),
                };
                let words = format!(
                    "{}{}",
                    grouped(tab.reading.words),
                    a.label(" 字", " characters")
                );
                let state = if tab.progress.failed {
                    Some((a.label("保存失败", "Not saved"), true))
                } else if tab.progress.dirty() {
                    Some((a.label("有未保存的修改", "Unsaved changes"), false))
                } else {
                    tab.saved_text
                        .is_some()
                        .then(|| (a.label("已保存", "Saved"), false))
                };
                (Some(place), Some(words), state)
            }
            None => (None, None, None),
        };
        bar(t)
            .h(t.row_h)
            .px(t.sp_3)
            .flex()
            .items_center()
            .gap(t.sp_3)
            .bg(t.sidebar_bg)
            .text_size(t.text_xs)
            .text_color(t.text_dim)
            .whitespace_nowrap()
            .children(place.map(|text| div().flex_none().child(text)))
            .when(!self.docked, |v| {
                v.children(self.insert_buttons(true, window, cx))
            })
            .child(div().flex_1())
            .children(media_fact.map(kit::ellipsis_text))
            .children(words.map(|text| div().flex_none().child(text)))
            .children(state.map(|(text, failed)| {
                div()
                    .flex_none()
                    .when(failed, |v| v.text_color(t.danger))
                    .child(text)
            }))
    }

    pub(super) fn render_mentions(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (t, open) = (self.appearance.tokens(), self.active()?.note);
        let rows: Vec<_> = self
            .mentions
            .iter()
            .enumerate()
            .filter(|(_, r)| note_of(r.key) != open)
            .map(|(at, r)| self.note_row("note-mention", at, r, window, cx))
            .collect();
        (!rows.is_empty()).then(|| {
            bar(t)
                .id("notes-mentions")
                .max_h(t.row_h * 5.)
                .overflow_y_scroll()
                .p(t.sp_1)
                .child(section_head(
                    self.appearance
                        .label("其他提到它的笔记", "Other notes that mention this"),
                    t,
                ))
                .children(rows)
                .into_any_element()
        })
    }

    fn way_row(
        &self,
        id: &'static str,
        label: SharedString,
        hint: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> AnyElement {
        let t = self.appearance.tokens();
        self.list_row((id, None), label.clone(), false, window, cx, act)
            .text_color(t.accent)
            .hover(move |v| v.bg(t.hover))
            .child(kit::ellipsis_text(label).flex_1())
            .children(hint.map(|h| badge(h, t.text_faint, t)))
            .into_any_element()
    }

    pub(super) fn render_empty(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (a, t) = (self.appearance, self.appearance.tokens());
        let media_way = self.media.as_ref().map(|m| {
            let label = if a.english() {
                format!("Write about “{}”", m.title)
            } else {
                format!("为《{}》记一篇", m.title)
            };
            self.way_row(
                "notes-write-media",
                label.into(),
                None,
                window,
                cx,
                |_, _, cx| cx.emit(NotesEvent::Begin),
            )
        });
        let new_way = self.way_row(
            "notes-write",
            a.label("新建笔记", "New note").into(),
            Some(keys::main_hint("N")),
            window,
            cx,
            |v, _, cx| v.new_note(cx),
        );
        let (heading, rows, name) = if self.mentions.is_empty() {
            (
                a.label("最近的笔记", "Recent notes"),
                if self.searching(cx) {
                    &[][..]
                } else {
                    &self.listing.rows
                },
                "note-recent",
            )
        } else {
            (
                a.label("提到它的笔记", "Notes that mention this"),
                &self.mentions[..],
                "note-mention",
            )
        };
        let rows: Vec<_> = rows
            .iter()
            .take(RECENT)
            .enumerate()
            .map(|(at, r)| self.note_row(name, at, r, window, cx))
            .collect();
        vcol()
            .id("notes-empty")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .px(t.sp_4)
            .py(px(48.))
            .items_center()
            .child(
                vcol()
                    .w_full()
                    .max_w(px(360. * t.ui_scale.max(1.)))
                    .children(media_way)
                    .child(new_way)
                    .when(!rows.is_empty(), |v| {
                        v.child(section_head(heading, t).pt(t.sp_4)).children(rows)
                    }),
            )
            .into_any_element()
    }
}

fn banner_strip(t: ThemeTokens) -> Div {
    bar(t).px(t.sp_3).py(t.sp_2).bg(t.surface_raised)
}
