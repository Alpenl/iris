//! The list of notes: beside the text in a wide window, in its place elsewhere.
use super::super::{Kind, NotesEvent, store::Row};
use super::{
    NotesView,
    parts::{PAD, badge, focus, hrow, section_head, vcol},
    tabs::note_of,
};
use crate::{
    platform,
    ui::{
        kit::{self, Button, Glyph, IconSize, icons},
        titlebar::{drag_region, top_row_height},
    },
};
use gpui::{
    AnyElement, Context, Div, Focusable as _, MouseButton, Role, SharedString, Stateful,
    StyleRefinement, Window, div, prelude::*, px, uniform_list,
};
use std::ops::Range;

const WIDTH: f32 = 264.;
const ROW: f32 = 56.;
/// How far the ground of a row reaches past its words.
const BLEED: f32 = 10.;
/// A list this long shows its search field without being asked.
const SEARCHED: usize = 12;
const MENTIONS: usize = 4;

impl NotesView {
    pub(super) fn note_row(
        &self,
        place: &'static str,
        at: usize,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (a, key) = (self.appearance, row.key);
        let t = a.tokens();
        let scale = t.ui_scale.max(1.);
        let title = self.named(&row.title);
        let open = self.active().is_some_and(|tab| tab.note == note_of(key));
        let mark = match key {
            super::store::Key::Draft(..) => Some(a.label("未保存", "Unsaved")),
            _ => row.conflict.then(|| a.label("副本", "Copy")),
        };
        let excerpt = Some(&row.excerpt).filter(|text| !text.is_empty());
        let name: SharedString = match excerpt.filter(|_| row.twin) {
            Some(text) => format!("{title} {text}").into(),
            None => title.clone(),
        };
        let button = Button::surface(
            (place, at),
            name,
            (!open).then(|| StyleRefinement::default().bg(t.hover)),
            None,
            t,
        )
        .accessibility_id(format!("{place}-{at}"))
        .focus_handle(&focus(window, (place, at), cx))
        .on_activate(cx, move |v, _, cx| v.open(key, cx))
        .aria_selected(open)
        .aria_description(mark.unwrap_or_default());
        div()
            .w_full()
            .h(px(ROW * scale))
            .px(px(PAD - BLEED))
            .child(
                button
                    .size_full()
                    .px(px(BLEED))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .gap(t.sp_2)
                    .when(open, |v| v.bg(t.hover))
                    .child(
                        vcol()
                            .flex_1()
                            .min_w_0()
                            .child(
                                kit::ellipsis_text(title)
                                    .text_size(t.text_lg)
                                    .line_height(px(22. * scale))
                                    .when(open, |el| kit::strong(el, a)),
                            )
                            .children(excerpt.map(|text| {
                                kit::ellipsis_text(text.clone())
                                    .text_size(t.text_sm)
                                    .line_height(px(18. * scale))
                                    .text_color(t.text_dim)
                            })),
                    )
                    .children(mark.map(|m| badge(m, t.text_dim, t))),
            )
            .into_any_element()
    }

    fn search_field(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (a, t) = (self.appearance, self.appearance.tokens());
        let search = self.search.clone();
        let blank = search.read(cx).text().is_empty();
        if blank && !self.finding && self.listing.rows.len() < SEARCHED {
            return None;
        }
        let height = px((32. * t.ui_scale.max(1.)).round());
        Some(
            div().flex_none().px(px(PAD - BLEED)).pb(px(8.)).child(
                hrow()
                    .id("notes-search")
                    .w_full()
                    .h(height)
                    .px(px(12.))
                    .gap(px(8.))
                    .rounded(height / 2.)
                    .bg(t.hover)
                    .on_mouse_down(MouseButton::Left, {
                        let search = search.clone();
                        move |_, w, cx| w.focus(&search.focus_handle(cx), cx)
                    })
                    .child(icons::render(Glyph::Search, IconSize::Sm, t.text_dim, t))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .when(blank, |v| {
                                v.child(
                                    hrow()
                                        .absolute()
                                        .inset_0()
                                        .text_size(t.text_md)
                                        .text_color(t.text_dim)
                                        .child(a.label("搜索笔记", "Search notes")),
                                )
                            })
                            .child(search),
                    ),
            ),
        )
    }

    fn rows(&self, cx: &mut Context<Self>) -> AnyElement {
        let (a, t) = (self.appearance, self.appearance.tokens());
        if self.listing.rows.is_empty() {
            let (zh, en) = if self.searching(cx) {
                ("没有找到", "Nothing found")
            } else {
                ("还没有笔记", "No notes yet")
            };
            return div()
                .flex_1()
                .px(px(PAD))
                .py(t.sp_2)
                .text_size(t.text_lg)
                .text_color(t.text_dim)
                .child(a.label(zh, en))
                .into_any_element();
        }
        uniform_list(
            "notes-list",
            self.listing.rows.len(),
            cx.processor(|v, range: Range<usize>, w, cx| {
                range
                    .filter_map(|at| {
                        v.listing
                            .rows
                            .get(at)
                            .map(|r| v.note_row("note-row", at, r, w, cx))
                    })
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0()
        .into_any_element()
    }

    fn unreadable(&self) -> Option<Div> {
        let (a, t) = (self.appearance, self.appearance.tokens());
        (self.listing.unavailable > 0).then(|| {
            let msg = format!(
                "{}{}",
                self.listing.unavailable,
                a.label(" 篇读不出来", " could not be read")
            );
            badge(msg, t.text_dim, t).px(px(PAD)).py(t.sp_2)
        })
    }

    pub(super) fn render_side(&self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let (a, t) = (self.appearance, self.appearance.tokens());
        let find = self.icon(
            "notes-find",
            Glyph::Search,
            ("搜索笔记", "Search notes"),
            window,
            cx,
            |v, window, cx| {
                v.finding = true;
                window.focus(&v.search.focus_handle(cx), cx);
                cx.notify();
            },
        );
        let new = self.icon(
            "notes-new",
            Glyph::Plus,
            ("新建笔记", "New note"),
            window,
            cx,
            |v, _, cx| v.new_note(cx),
        );
        vcol()
            .id("notes-side-list")
            .role(Role::Navigation)
            .aria_label(a.label("笔记列表", "Notes list"))
            .flex_none()
            .w(px(WIDTH * t.ui_scale.max(1.)))
            .h_full()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, e: &gpui::MouseDownEvent, _, cx| view.open_menu(e.position, cx)),
            )
            .child(
                hrow()
                    .flex_none()
                    .h(px(top_row_height(t)))
                    .pr(px(PAD - BLEED))
                    .gap(px(4.))
                    .child(drag_region(
                        div().id("notes-side-drag").flex_1().h_full(),
                        window,
                    ))
                    .child(find)
                    .child(new),
            )
            .children(self.search_field(cx))
            .child(self.rows(cx))
            .children(self.unreadable())
    }

    /// The list in the place of the text.
    pub(super) fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (a, t) = (self.appearance, self.appearance.tokens());
        let searching = self.searching(cx);
        let mentions: Vec<_> = self
            .mentions
            .iter()
            .take(if searching { 0 } else { MENTIONS })
            .enumerate()
            .map(|(at, r)| self.note_row("note-mention", at, r, window, cx))
            .collect();
        let about = match self.media.as_ref().map(|media| media.kind) {
            Some(Kind::Photo) => a.label("关于这张图片", "About this picture"),
            Some(Kind::Audio) => a.label("关于这段音频", "About this audio"),
            _ => a.label("关于这部影片", "About this video"),
        };
        vcol()
            .flex_1()
            .min_h_0()
            .children(self.search_field(cx))
            .when(!mentions.is_empty(), |v| {
                v.child(section_head(about, t))
                    .children(mentions)
                    .child(section_head(a.label("全部笔记", "All notes"), t))
            })
            .child(self.rows(cx))
            .children(self.unreadable())
    }

    /// Ways to start a note, below the list and on a page without one.
    pub(super) fn render_ways(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (a, t) = (self.appearance, self.appearance.tokens());
        let about = self.media.as_ref().map(|media| {
            let label = match media.kind {
                Kind::Video => a.label("记这部影片", "Write about this video"),
                Kind::Audio => a.label("记这段音频", "Write about this audio"),
                Kind::Photo => a.label("记这张图片", "Write about this picture"),
            };
            self.pill("notes-write-media", label, None, window, cx, |_, _, cx| {
                cx.emit(NotesEvent::Begin)
            })
        });
        let hint = super::keys::main_hint("N");
        let new = a.label("新建笔记", "New note");
        kit::pill_row()
            .children(about)
            .child(
                self.pill("notes-write", new, Some(hint), window, cx, |v, _, cx| {
                    v.new_note(cx)
                }),
            )
            .text_color(t.text)
    }

    /// Where the lights of the window stand, for a row that starts beside them.
    pub(super) fn lights(window: &Window) -> f32 {
        if platform::IS_MACOS && !window.is_fullscreen() {
            platform::TITLE_INSET
        } else {
            PAD
        }
    }
}
