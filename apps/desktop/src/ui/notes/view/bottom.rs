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
        let (a, t) = (self.appearance, self.appearance.tokens());
        self.media
            .as_ref()
            .map_or(&[][..], |m| keys::inserts(m.kind))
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
        if !self.docked {
            return None;
        }
        let (t, buttons) = (
            self.appearance.tokens(),
            self.insert_buttons(false, window, cx),
        );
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
        let (msg, tone) = self.notice.clone()?;
        Some(banner_strip(t).child(kit::status_banner("notes-notice", msg, tone, t)))
    }

    pub(super) fn render_damaged(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let tab = self.active().filter(|tab| tab.damaged)?;
        let (a, id, name) = (self.appearance, tab.id, "notes-save-copy");
        let t = a.tokens();
        let msg = a.label(
            "这篇笔记的原文件损坏或不见了，没有覆盖它。你写的内容还在这里。",
            "The original file of this note is damaged or missing and was left alone. Your text is still here.",
        );
        let save_btn = Button::secondary(name, a.label("另存为副本", "Save as a copy"), t)
            .accessibility_id(name)
            .focus_handle(&focus(window, name, cx))
            .disabled(!tab.progress.idle())
            .on_activate(cx, move |v, _, cx| v.save_copy(id, cx));
        Some(
            banner_strip(t)
                .flex()
                .items_center()
                .gap(t.sp_2)
                .child(
                    kit::status_banner("notes-damaged", msg, BannerTone::Danger, t)
                        .flex_1()
                        .min_w_0(),
                )
                .child(save_btn),
        )
    }

    pub(super) fn render_status(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let a = self.appearance;
        let (t, english) = (a.tokens(), a.english());
        let at = self.position.filter(|_| !self.docked).map(clock);
        let (place, words, state) = self.active().map_or((None, None, None), |tab| {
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
        });
        let cell = |text: String| div().flex_none().child(text);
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
            .children(place.map(cell))
            .when(!self.docked, |v| {
                v.children(self.insert_buttons(true, window, cx))
            })
            .child(div().flex_1())
            .children(at.map(cell))
            .children(words.map(cell))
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
        if !self.docked {
            return None;
        }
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

    pub(super) fn render_empty(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (a, t) = (self.appearance, self.appearance.tokens());
        let mut way = |id,
                       label: SharedString,
                       hint: Option<SharedString>,
                       act: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            self.list_row((id, None), label.clone(), false, window, cx, act)
                .text_color(t.accent)
                .hover(move |v| v.bg(t.hover))
                .child(kit::ellipsis_text(label).flex_1())
                .children(hint.map(|h| badge(h, t.text_faint, t)))
                .into_any_element()
        };
        let media_way = self.media.as_ref().map(|m| {
            let lbl = if a.english() {
                format!("Write about “{}”", m.title)
            } else {
                format!("为《{}》记一篇", m.title)
            };
            way("notes-write-media", lbl.into(), None, |_, _, cx| {
                cx.emit(NotesEvent::Begin)
            })
        });
        let new_lbl = a.label("新建笔记", "New note").into();
        let new_way = way(
            "notes-write",
            new_lbl,
            Some(keys::main_hint("N")),
            |v, _, cx| v.new_note(cx),
        );
        let (heading, rows, name) = if self.mentions.is_empty() {
            let list = if self.searching(cx) {
                &[][..]
            } else {
                &self.listing.rows
            };
            (a.label("最近的笔记", "Recent notes"), list, "note-recent")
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
        let inner = vcol()
            .w_full()
            .max_w(px(360. * t.ui_scale.max(1.)))
            .children(media_way)
            .child(new_way)
            .when(!rows.is_empty(), |v| {
                v.child(section_head(heading, t).pt(t.sp_4)).children(rows)
            });
        vcol()
            .id("notes-empty")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .px(t.sp_4)
            .py(px(48.))
            .items_center()
            .child(inner)
            .into_any_element()
    }
}

fn banner_strip(t: ThemeTokens) -> Div {
    bar(t).px(t.sp_3).py(t.sp_2).bg(t.surface_raised)
}
