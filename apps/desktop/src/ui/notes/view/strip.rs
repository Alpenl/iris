//! The row of open notes and the buttons beside it.
use super::super::NotesEvent;
use super::{NotesView, popup::Popup, tabs::Tab};
use crate::ui::{
    kit::{self, Button, Glyph, ThemeTokens},
    window_drag,
};
use gpui::{
    AnyElement, Context, Div, ElementId, FocusHandle, MouseButton, MouseDownEvent, Role,
    SharedString, StyleRefinement, Window, div, point, prelude::*, px,
};

const TAB_MIN: f32 = 96.;
const TAB_MAX: f32 = 200.;
const HOVER: &str = "note-tab";

#[derive(Clone)]
struct Carried {
    id: u64,
    title: SharedString,
    t: ThemeTokens,
}

impl Render for Carried {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let t = self.t;
        hrow()
            .max_w(px(TAB_MAX))
            .h(strip_h(t))
            .px(t.sp_3)
            .rounded(t.r_sm)
            .border_1()
            .border_color(t.line_strong)
            .bg(t.bg)
            .text_size(t.text_sm)
            .text_color(t.text)
            .child(kit::ellipsis_text(self.title.clone()))
    }
}

pub(super) fn hrow() -> Div {
    div().flex().items_center()
}

pub(super) fn vcol() -> Div {
    div().flex().flex_col()
}

pub(super) fn bar(t: ThemeTokens) -> Div {
    div().flex_none().w_full().border_t_1().border_color(t.line)
}

pub(super) fn root_box(id: &'static str, a: kit::Appearance) -> gpui::Stateful<Div> {
    let t = a.tokens();
    vcol()
        .id(id)
        .size_full()
        .overflow_hidden()
        .bg(t.bg)
        .text_color(t.text)
        .font_family(SharedString::from(a.ui_font_name().to_owned()))
        .text_size(t.text_md)
}

pub(super) fn focus(
    window: &mut Window,
    id: impl Into<ElementId>,
    cx: &mut Context<NotesView>,
) -> FocusHandle {
    window
        .use_keyed_state(id, cx, |_, cx| cx.focus_handle().tab_stop(true))
        .read(cx)
        .clone()
}

pub(super) fn strip_h(t: ThemeTokens) -> gpui::Pixels {
    t.row_h + px(6.)
}

pub(super) fn section_head(label: impl Into<SharedString>, t: ThemeTokens) -> Div {
    kit::section_label(label, t).px(px(10.)).py(t.sp_1)
}

pub(super) fn badge(text: impl Into<SharedString>, color: gpui::Rgba, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .text_size(t.text_xs)
        .text_color(color)
        .child(text.into())
}

fn bottom_hairline(t: ThemeTokens) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(1.))
        .bg(t.line)
}

impl NotesView {
    pub(super) fn list_row(
        &self,
        id: (&'static str, Option<usize>),
        label: impl Into<SharedString>,
        selected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> gpui::Stateful<Div> {
        let t = self.appearance.tokens();
        let (el_id, a11y_id): (ElementId, SharedString) = match id {
            (n, None) => (n.into(), n.into()),
            (n, Some(i)) => ((n, i).into(), format!("{n}-{i}").into()),
        };
        let button = Button::surface(el_id.clone(), label, None, None, t)
            .accessibility_id(a11y_id)
            .focus_handle(&focus(window, el_id, cx))
            .on_activate(cx, act);
        kit::style_list_row(
            button,
            kit::ListRowStyle::new(kit::RowDensity::Standard).selected(selected),
            t,
        )
    }

    pub(super) fn icon(
        &self,
        id: &'static str,
        glyph: Glyph,
        (zh, en): (&'static str, &'static str),
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> AnyElement {
        let (t, label) = (self.appearance.tokens(), self.appearance.label(zh, en));
        Button::compact_icon(id, glyph, label, t)
            .accessibility_id(id)
            .focus_handle(&focus(window, id, cx))
            .tooltip(kit::tooltip_view(t, label, None))
            .on_activate(cx, act)
            .into_any_element()
    }

    fn render_tab(&self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (a, id, dirty, title) = (
            self.appearance,
            tab.id,
            tab.progress.dirty(),
            self.title(tab),
        );
        let (t, active, weak) = (a.tokens(), self.active == Some(id), cx.weak_entity());
        let close = Button::compact_icon(
            ("note-tab-close", id),
            Glyph::Close,
            a.label("关闭", "Close"),
            t,
        )
        .accessibility_id(format!("note-tab-close-{id}"))
        .focus_handle(&focus(window, ("note-tab-close", id), cx))
        .on_press_in_row(move |_, cx| _ = weak.update(cx, |v, cx| v.close_tab(id, cx)));
        Button::surface(
            ("note-tab", id),
            title.clone(),
            (!active).then(|| StyleRefinement::default().bg(t.hover)),
            None,
            t,
        )
        .accessibility_id(format!("note-tab-{id}"))
        .aria_description(if dirty {
            a.label("有未保存的修改", "Unsaved changes")
        } else {
            ""
        })
        .focus_handle(&focus(window, ("note-tab", id), cx))
        .on_activate(cx, move |v, _, cx| v.activate(id, cx))
        .role(Role::Tab)
        .aria_selected(active)
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |v, _, _, cx| {
                cx.stop_propagation();
                v.close_tab(id, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                v.open_menu(e.position, Some(id), cx);
            }),
        )
        .on_mouse_down(MouseButton::Left, |_, _, _| window_drag::keep_press())
        .on_drag(
            Carried {
                id,
                title: title.clone(),
                t,
            },
            |c, _, _, cx| cx.new(|_| c.clone()),
        )
        .drag_over::<Carried>(move |s, c, _, _| if c.id == id { s } else { s.bg(t.accent_tint) })
        .on_drop(cx.listener(move |v, c: &Carried, _, cx| v.move_tab(c.id, Some(id), cx)))
        .group(HOVER)
        .relative()
        .flex_none()
        .min_w(px(TAB_MIN))
        .max_w(px(TAB_MAX))
        .h_full()
        .pl(t.sp_3)
        .pr(t.sp_1)
        .flex()
        .items_center()
        .gap(t.sp_1)
        .border_r_1()
        .border_color(t.line)
        .text_size(t.text_sm)
        .text_color(if active { t.text } else { t.text_dim })
        .when(active, |v| v.bg(t.bg))
        .when(!active, |v| v.child(bottom_hairline(t)))
        .child(kit::ellipsis_text(title).flex_1())
        .when(dirty, |v| {
            v.child(
                div()
                    .flex_none()
                    .size(px(7.))
                    .rounded(t.r_pill)
                    .bg(t.accent),
            )
        })
        .child(
            div()
                .flex_none()
                .when(!active, |v| {
                    v.opacity(0.).group_hover(HOVER, |s| s.opacity(1.))
                })
                .child(close),
        )
        .into_any_element()
    }

    pub(super) fn render_strip(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (a, t) = (self.appearance, self.appearance.tokens());
        let side = (!self.docked).then(|| {
            let label = if self.side {
                ("收起侧栏", "Hide the sidebar")
            } else {
                ("展开侧栏", "Show the sidebar")
            };
            hrow()
                .flex_none()
                .h_full()
                .px(t.sp_1)
                .border_r_1()
                .border_color(t.line)
                .child(self.icon(
                    "notes-side",
                    Glyph::PanelLeft,
                    label,
                    window,
                    cx,
                    |v, _, cx| {
                        v.side = !v.side;
                        cx.notify();
                    },
                ))
        });
        let end = hrow().flex_none().px(t.sp_1).gap(px(2.));
        let end = if self.docked {
            let outline = self
                .active()
                .is_some_and(|t| !t.reading.outline.is_empty())
                .then(|| {
                    self.icon(
                        "notes-outline",
                        Glyph::AlignLeft,
                        ("大纲", "Outline"),
                        window,
                        cx,
                        |v, _, cx| {
                            v.popup = Some(Popup::Outline {
                                selected: v.section(cx).unwrap_or(0),
                            });
                            cx.notify();
                        },
                    )
                });
            end.children(outline)
                .child(self.icon(
                    "notes-pop-out",
                    Glyph::Expand,
                    ("在独立窗口中打开", "Open in its own window"),
                    window,
                    cx,
                    |_, _, cx| cx.emit(NotesEvent::PopOut),
                ))
                .child(self.icon(
                    "notes-close",
                    Glyph::Close,
                    ("关闭笔记", "Close notes"),
                    window,
                    cx,
                    |_, _, cx| cx.emit(NotesEvent::Close),
                ))
        } else {
            end.child(self.icon(
                "notes-more",
                Glyph::More,
                ("更多", "More"),
                window,
                cx,
                move |v, w, cx| {
                    v.open_menu(
                        point(w.viewport_size().width, t.titlebar_h + t.control_h_md),
                        v.active,
                        cx,
                    );
                },
            ))
        };
        hrow()
            .relative()
            .flex_none()
            .w_full()
            .h(strip_h(t))
            .bg(t.sidebar_bg)
            .child(bottom_hairline(t))
            .children(side)
            .child(
                div()
                    .id("notes-tabs")
                    .accessibility_id("notes-tabs")
                    .role(Role::TabList)
                    .aria_label(a.label("打开的笔记", "Open notes"))
                    .min_w_0()
                    .h_full()
                    .flex()
                    .overflow_x_scroll()
                    .track_scroll(&self.strip)
                    .children(self.tabs.iter().map(|tab| self.render_tab(tab, window, cx))),
            )
            .child(div().flex_none().px(t.sp_1).child(self.icon(
                "notes-new",
                Glyph::Plus,
                ("新建笔记", "New note"),
                window,
                cx,
                |v, _, cx| v.new_note(cx),
            )))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .on_drop(cx.listener(|v, c: &Carried, _, cx| v.move_tab(c.id, None, cx))),
            )
            .child(end)
    }

    pub(super) fn section(&self, cx: &gpui::App) -> Option<usize> {
        let tab = self.active()?;
        tab.reading.section(tab.editor.read(cx).caret())
    }
}
