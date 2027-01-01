//! Search, the list of notes, the outline, and files the note points at.
use super::super::{Kind, Place, Spot, store::Row};
use super::{
    NotesView,
    popup::indent,
    strip::{badge, bar, hrow, strip_h, vcol},
    tabs::note_of,
};
use crate::ui::kit::{self, Glyph, IconSize, icons};
use gpui::{
    AnyElement, Context, Div, Focusable as _, MouseButton, Role, SharedString, Stateful, Window,
    div, prelude::*, px, uniform_list,
};
use std::ops::Range;

const WIDTH: f32 = 233.;
const ROWS: usize = 8;

const SECTIONS: [(&str, &str, &str, &str); 3] = [
    ("notes-section-notes", "notes-list", "笔记", "Notes"),
    (
        "notes-section-outline",
        "notes-outline-list",
        "大纲",
        "Outline",
    ),
    (
        "notes-section-related",
        "notes-related-list",
        "关联内容",
        "Linked files",
    ),
];

pub(super) fn kind_glyph(kind: Kind) -> Glyph {
    match kind {
        Kind::Video => Glyph::Video,
        Kind::Audio => Glyph::Audio,
        Kind::Photo => Glyph::Photo,
    }
}

impl NotesView {
    fn header(&self, section: usize, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let (a, open) = (self.appearance, !self.folded[section]);
        let (t, (id, _, zh, en)) = (a.tokens(), SECTIONS[section]);
        let label = a.label(zh, en);
        self.list_row((id, None), label, false, window, cx, move |v, _, cx| {
            v.folded[section] ^= true;
            cx.notify();
        })
        .aria_expanded(open)
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .child(kit::ellipsis_text(label).flex_1())
        .child(kit::menu_arrow(open, t))
    }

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
        let title = self.named(&row.title);
        let open = self.active().is_some_and(|tab| tab.note == note_of(key));
        let mark = match key {
            super::store::Key::Draft(..) => Some(a.label("未保存", "Unsaved")),
            _ => row.conflict.then(|| a.label("副本", "Copy")),
        };
        let excerpt = Some(&row.excerpt).filter(|text| row.twin && !text.is_empty());
        let name: SharedString = match excerpt {
            Some(text) => format!("{title} {text}").into(),
            None => title.clone(),
        };
        self.list_row(
            (place, Some(at)),
            name,
            open,
            window,
            cx,
            move |v, _, cx| v.open(key, cx),
        )
        .aria_description(mark.unwrap_or_default())
        .child(kit::ellipsis_text(title).when(excerpt.is_none(), |v| v.flex_1()))
        .children(excerpt.map(|text| {
            kit::ellipsis_text(text.clone())
                .flex_1()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
        }))
        .children(mark.map(|m| badge(m, t.text_dim, t)))
        .into_any_element()
    }

    fn outline_row(&self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(h) = self.active().and_then(|tab| tab.reading.outline.get(at)) else {
            return div().into_any_element();
        };
        let (offset, label) = (h.offset, SharedString::from(h.text.clone()));
        self.list_row(
            ("note-heading", Some(at)),
            label.clone(),
            self.section(cx) == Some(at),
            window,
            cx,
            move |v, _, cx| v.go_to(offset, cx),
        )
        .pl(indent(h.level))
        .child(kit::ellipsis_text(label).flex_1())
        .into_any_element()
    }

    fn place_row(
        &self,
        at: usize,
        place: &Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.appearance.tokens();
        let (title, target) = (SharedString::from(place.title.clone()), place.clone());
        self.list_row(
            ("note-file", Some(at)),
            title.clone(),
            false,
            window,
            cx,
            move |view, _, cx| view.jump(target.clone(), Spot::Start, cx),
        )
        .when(place.path.is_none(), |v| v.text_color(t.text_faint))
        .child(icons::render(
            kind_glyph(place.kind),
            IconSize::Sm,
            t.text_dim,
            t,
        ))
        .child(kit::ellipsis_text(title).flex_1())
        .into_any_element()
    }

    fn collapsible_section(
        &self,
        section: usize,
        count: usize,
        render: fn(&mut Self, Range<usize>, &mut Window, &mut Context<Self>) -> Vec<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let t = self.appearance.tokens();
        (count > 0).then(|| {
            bar(t)
                .p(t.sp_1)
                .child(self.header(section, window, cx))
                .when(!self.folded[section], |v| {
                    v.child(
                        uniform_list(SECTIONS[section].1, count, cx.processor(render))
                            .h(t.row_h * count.min(ROWS) as f32),
                    )
                })
        })
    }

    pub(super) fn render_side(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (a, t) = (self.appearance, self.appearance.tokens());
        let (search, searching) = (self.search.clone(), self.searching(cx));
        let headings = self.active().map_or(0, |tab| tab.reading.outline.len());
        let search_empty = search.read(cx).text().is_empty();
        let field = hrow().flex_none().h(strip_h(t)).px(t.sp_2).child(
            hrow()
                .id("notes-search")
                .w_full()
                .h(t.control_h_sm)
                .px(t.sp_2)
                .gap(t.sp_1)
                .rounded(t.r_sm)
                .border_1()
                .border_color(t.line)
                .bg(t.bg)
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
                        .when(search_empty, |v| {
                            v.child(
                                hrow()
                                    .absolute()
                                    .inset_0()
                                    .text_size(t.text_sm)
                                    .text_color(t.text_dim)
                                    .child(a.label("搜索笔记", "Search notes")),
                            )
                        })
                        .child(search),
                ),
        );

        let mut notes = vcol().p(t.sp_1).child(self.header(0, window, cx));
        if !self.folded[0] {
            notes = notes
                .flex_1()
                .min_h_0()
                .child(if self.listing.rows.is_empty() {
                    let (zh, en) = if searching {
                        ("没有找到", "Nothing found")
                    } else {
                        ("还没有笔记", "No notes yet")
                    };
                    div()
                        .px(px(10.))
                        .py(t.sp_1)
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(a.label(zh, en))
                        .into_any_element()
                } else {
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
                });
            if self.listing.unavailable > 0 {
                let msg = format!(
                    "{}{}",
                    self.listing.unavailable,
                    a.label(" 篇读不出来", " could not be read")
                );
                notes = notes.child(badge(msg, t.text_dim, t).px(px(10.)).py(t.sp_1));
            }
        }

        let outline = self.collapsible_section(
            1,
            headings,
            |v, r, w, cx| r.map(|at| v.outline_row(at, w, cx)).collect(),
            window,
            cx,
        );
        let related = self.collapsible_section(
            2,
            self.related.len(),
            |v, r, w, cx| {
                r.filter_map(|at| v.related.get(at).map(|p| v.place_row(at, p, w, cx)))
                    .collect()
            },
            window,
            cx,
        );
        vcol()
            .id("notes-side-list")
            .role(Role::Navigation)
            .aria_label(a.label("笔记列表", "Notes list"))
            .flex_none()
            .w(px(WIDTH * t.ui_scale.max(1.)))
            .h_full()
            .overflow_hidden()
            .bg(t.sidebar_bg)
            .border_r_1()
            .border_color(t.line)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, e: &gpui::MouseDownEvent, _, cx| {
                    view.open_menu(e.position, view.active, cx)
                }),
            )
            .child(field)
            .child(notes)
            .children(outline)
            .children(related)
    }
}
