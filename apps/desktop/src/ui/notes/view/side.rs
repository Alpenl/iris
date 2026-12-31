//! Search, the list of notes, the outline, and files the note points at.
use super::super::{Kind, Place, Spot, store::Row};
use super::{
    NotesView,
    popup::indent,
    strip::{focus, strip_h},
    tabs::note_of,
};
use crate::ui::kit::{self, Button, Glyph, IconSize, ListRowStyle, RowDensity, icons};
use gpui::{
    AnyElement, Context, Div, Focusable as _, MouseButton, Role, SharedString, Stateful, Window,
    div, prelude::*, px, uniform_list,
};
use std::ops::Range;

const WIDTH: f32 = 233.;
/// Rows the lower lists show before they scroll.
const ROWS: usize = 8;

#[derive(Default)]
pub(super) struct Folded {
    notes: bool,
    outline: bool,
    related: bool,
}

#[derive(Clone, Copy)]
enum Section {
    Notes,
    Outline,
    Related,
}

pub(super) fn kind_glyph(kind: Kind) -> Glyph {
    match kind {
        Kind::Video => Glyph::Video,
        Kind::Audio => Glyph::Audio,
        Kind::Photo => Glyph::Photo,
    }
}

impl NotesView {
    fn folded(&mut self, section: Section) -> &mut bool {
        match section {
            Section::Notes => &mut self.folded.notes,
            Section::Outline => &mut self.folded.outline,
            Section::Related => &mut self.folded.related,
        }
    }

    fn header(
        &self,
        section: Section,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let a = self.appearance;
        let t = a.tokens();
        let (id, label) = match section {
            Section::Notes => ("notes-section-notes", a.label("笔记", "Notes")),
            Section::Outline => ("notes-section-outline", a.label("大纲", "Outline")),
            Section::Related => ("notes-section-related", a.label("关联内容", "Linked files")),
        };
        let row = Button::surface(id, label, None, None, t)
            .accessibility_id(id)
            .focus_handle(&focus(window, id, cx))
            .on_activate(cx, move |view, _, cx| {
                let folded = view.folded(section);
                *folded = !*folded;
                cx.notify();
            })
            .aria_expanded(open);
        kit::style_list_row(row, ListRowStyle::new(RowDensity::Standard), t)
            .text_size(t.text_sm)
            .text_color(t.text_dim)
            .child(kit::ellipsis_text(label).flex_1())
            .child(kit::menu_arrow(open, t))
    }

    /// A note in the side list, or below an empty view.
    pub(super) fn note_row(
        &self,
        place: &'static str,
        at: usize,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let a = self.appearance;
        let t = a.tokens();
        let key = row.key;
        let title = self.named(&row.title);
        let open = self.active().is_some_and(|tab| tab.note == note_of(key));
        let unsaved = matches!(key, super::store::Key::Draft(..));
        let mark = if unsaved {
            Some(a.label("未保存", "Unsaved"))
        } else {
            row.conflict.then(|| a.label("副本", "Copy"))
        };
        let excerpt = Some(&row.excerpt).filter(|text| row.twin && !text.is_empty());
        let name = match excerpt {
            Some(text) => format!("{title} {text}").into(),
            None => title.clone(),
        };
        let button = Button::surface((place, at), name, None, None, t)
            .accessibility_id(format!("{place}-{at}"))
            .aria_description(mark.unwrap_or_default())
            .focus_handle(&focus(window, (place, at), cx))
            .on_activate(cx, move |view, _, cx| view.open(key, cx));
        kit::style_list_row(
            button,
            ListRowStyle::new(RowDensity::Standard).selected(open),
            t,
        )
        .child(kit::ellipsis_text(title).when(excerpt.is_none(), |v| v.flex_1()))
        // It gives way before the title does.
        .children(excerpt.map(|text| {
            kit::ellipsis_text(text.clone())
                .flex_1()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
        }))
        .children(mark.map(|mark| {
            div()
                .flex_none()
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(mark)
        }))
        .into_any_element()
    }

    fn outline_row(&self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = self.appearance.tokens();
        let Some(heading) = self.active().and_then(|tab| tab.reading.outline.get(at)) else {
            return div().into_any_element();
        };
        let offset = heading.offset;
        let label = SharedString::from(heading.text.clone());
        let button = Button::surface(("note-heading", at), label.clone(), None, None, t)
            .accessibility_id(format!("note-heading-{at}"))
            .focus_handle(&focus(window, ("note-heading", at), cx))
            .on_activate(cx, move |view, _, cx| view.go_to(offset, cx));
        kit::style_list_row(
            button,
            ListRowStyle::new(RowDensity::Standard).selected(self.section(cx) == Some(at)),
            t,
        )
        .pl(indent(heading.level))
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
        let title = SharedString::from(place.title.clone());
        let target = place.clone();
        let button = Button::surface(("note-file", at), title.clone(), None, None, t)
            .accessibility_id(format!("note-file-{at}"))
            .focus_handle(&focus(window, ("note-file", at), cx))
            .on_activate(cx, move |view, _, cx| {
                view.jump(target.clone(), Spot::Start, cx);
            });
        kit::style_list_row(button, ListRowStyle::new(RowDensity::Standard), t)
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

    pub(super) fn render_side(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let a = self.appearance;
        let t = a.tokens();
        let scale = t.ui_scale.max(1.);
        let search = self.search.clone();
        let searching = !search.read(cx).text().trim().is_empty();
        let headings = self.active().map_or(0, |tab| tab.reading.outline.len());
        let block = || {
            div()
                .flex_none()
                .w_full()
                .px(t.sp_1)
                .py(t.sp_1)
                .border_t_1()
                .border_color(t.line)
        };

        let field = div()
            .flex_none()
            .h(strip_h(t))
            .px(t.sp_2)
            .flex()
            .items_center()
            .child(
                div()
                    .id("notes-search")
                    .w_full()
                    .h(t.control_h_sm)
                    .px(t.sp_2)
                    .flex()
                    .items_center()
                    .gap(t.sp_1)
                    .rounded(t.r_sm)
                    .border_1()
                    .border_color(t.line)
                    .bg(t.bg)
                    .on_mouse_down(MouseButton::Left, {
                        let search = search.clone();
                        move |_, window, cx| window.focus(&search.focus_handle(cx), cx)
                    })
                    .child(icons::render(Glyph::Search, IconSize::Sm, t.text_dim, t))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .when(search.read(cx).text().is_empty(), |v| {
                                v.child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .items_center()
                                        .text_size(t.text_sm)
                                        .text_color(t.text_dim)
                                        .child(a.label("搜索笔记", "Search notes")),
                                )
                            })
                            .child(search),
                    ),
            );

        let open = !self.folded.notes;
        let mut notes = block().border_t_0().flex().flex_col().child(self.header(
            Section::Notes,
            open,
            window,
            cx,
        ));
        if open {
            notes = notes.flex_1().min_h_0();
            if self.listing.rows.is_empty() {
                let text = if searching {
                    a.label("没有找到", "Nothing found")
                } else {
                    a.label("还没有笔记", "No notes yet")
                };
                notes = notes.child(
                    div()
                        .px(px(10.))
                        .py(t.sp_1)
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(text),
                );
            } else {
                notes = notes.child(
                    uniform_list(
                        "notes-list",
                        self.listing.rows.len(),
                        cx.processor(|view, range: Range<usize>, window, cx| {
                            range
                                .filter_map(|at| {
                                    let row = view.listing.rows.get(at)?;
                                    Some(view.note_row("note-row", at, row, window, cx))
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .flex_1()
                    .min_h_0(),
                );
            }
            if self.listing.unavailable > 0 {
                let n = self.listing.unavailable;
                notes = notes.child(
                    div()
                        .flex_none()
                        .px(px(10.))
                        .py(t.sp_1)
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(if a.english() {
                            format!("{n} could not be read")
                        } else {
                            format!("{n} 篇读不出来")
                        }),
                );
            }
        }

        let list_h = |rows: usize| t.row_h * rows.min(ROWS) as f32;
        let open = !self.folded.outline;
        let outline = (headings > 0).then(|| {
            block()
                .child(self.header(Section::Outline, open, window, cx))
                .when(open, |v| {
                    v.child(
                        uniform_list(
                            "notes-outline-list",
                            headings,
                            cx.processor(|view, range: Range<usize>, window, cx| {
                                range
                                    .map(|at| view.outline_row(at, window, cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .h(list_h(headings)),
                    )
                })
        });
        let open = !self.folded.related;
        let files = self.related.len();
        let related = (files > 0).then(|| {
            block()
                .child(self.header(Section::Related, open, window, cx))
                .when(open, |v| {
                    v.child(
                        uniform_list(
                            "notes-related-list",
                            files,
                            cx.processor(|view, range: Range<usize>, window, cx| {
                                range
                                    .filter_map(|at| {
                                        let place = view.related.get(at)?;
                                        Some(view.place_row(at, place, window, cx))
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .h(list_h(files)),
                    )
                })
        });
        div()
            .id("notes-side-list")
            .role(Role::Navigation)
            .aria_label(a.label("笔记列表", "Notes list"))
            .flex_none()
            .w(px(WIDTH * scale))
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(t.sidebar_bg)
            .border_r_1()
            .border_color(t.line)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &gpui::MouseDownEvent, _, cx| {
                    view.open_menu(event.position, view.active, cx);
                }),
            )
            .child(field)
            .child(notes)
            .children(outline)
            .children(related)
    }
}
