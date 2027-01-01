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
    w: &mut Window,
    id: impl Into<ElementId>,
    cx: &mut Context<NotesView>,
) -> FocusHandle {
    w.use_keyed_state(id, cx, |_, cx| cx.focus_handle().tab_stop(true))
        .read(cx)
        .clone()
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
        label: (&'static str, &'static str),
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> AnyElement {
        self.icon_state(id, glyph, label, None, false, window, cx, act)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn icon_state(
        &self,
        id: &'static str,
        glyph: Glyph,
        (zh, en): (&'static str, &'static str),
        toggled: Option<bool>,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> AnyElement {
        let (t, label) = (self.appearance.tokens(), self.appearance.label(zh, en));
        let mut btn = Button::compact_icon(id, glyph, label, t)
            .accessibility_id(id)
            .disabled(disabled)
            .focus_handle(&focus(window, id, cx))
            .tooltip(kit::tooltip_view(t, label, None));
        if let Some(on) = toggled {
            btn = btn.toggled(on);
        }
        btn.on_activate(cx, act).into_any_element()
    }

    fn render_tab(&self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (a, id, dirty, title) = (
            self.appearance,
            tab.id,
            tab.progress.dirty(),
            self.title(tab),
        );
        let (t, active, weak) = (a.tokens(), self.active == Some(id), cx.weak_entity());
        let close_id = ("note-tab-close", id);
        let close = Button::compact_icon(close_id, Glyph::Close, a.label("关闭", "Close"), t)
            .accessibility_id(format!("note-tab-close-{id}"))
            .focus_handle(&focus(window, close_id, cx))
            .on_press_in_row(move |_, cx| _ = weak.update(cx, |v, cx| v.close_tab(id, cx)));
        let hover_bg = (!active).then(|| StyleRefinement::default().bg(t.hover));
        let desc = if dirty {
            a.label("有未保存的修改", "Unsaved changes")
        } else {
            ""
        };
        let carried = Carried {
            id,
            title: title.clone(),
            t,
        };
        Button::surface(("note-tab", id), title.clone(), hover_bg, None, t)
            .accessibility_id(format!("note-tab-{id}"))
            .aria_description(desc)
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
            .on_drag(carried, |c, _, _, cx| cx.new(|_| c.clone()))
            .drag_over::<Carried>(
                move |s, c, _, _| if c.id == id { s } else { s.bg(t.accent_tint) },
            )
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
        let mut btn = |id, g, lbl, act: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            self.icon(id, g, lbl, window, cx, act)
        };
        let side = (!self.docked).then(|| {
            let lbl = if self.side {
                ("收起侧栏", "Hide the sidebar")
            } else {
                ("展开侧栏", "Show the sidebar")
            };
            let b = btn("notes-side", Glyph::PanelLeft, lbl, |v, _, cx| {
                v.side = !v.side;
                cx.notify();
            });
            hrow()
                .flex_none()
                .h_full()
                .px(t.sp_1)
                .border_r_1()
                .border_color(t.line)
                .child(b)
        });
        let new_btn = btn(
            "notes-new",
            Glyph::Plus,
            ("新建笔记", "New note"),
            |v, _, cx| v.new_note(cx),
        );
        let end = hrow().flex_none().px(t.sp_1).gap(px(2.));
        let end = if self.docked {
            let has_outline = self.active().is_some_and(|t| !t.reading.outline.is_empty());
            let outline = has_outline.then(|| {
                btn(
                    "notes-outline",
                    Glyph::AlignLeft,
                    ("大纲", "Outline"),
                    |v, _, cx| {
                        v.popup = Some(Popup::Outline {
                            selected: v.section(cx).unwrap_or(0),
                        });
                        cx.notify();
                    },
                )
            });
            let pop_lbl = ("在独立窗口中打开", "Open in its own window");
            let pop = btn("notes-pop-out", Glyph::Expand, pop_lbl, |_, _, cx| {
                cx.emit(NotesEvent::PopOut)
            });
            end.children(outline).child(pop)
        } else {
            let more = self.icon(
                "notes-more",
                Glyph::More,
                ("更多", "More"),
                window,
                cx,
                move |v, w, cx| {
                    let pos = point(w.viewport_size().width, t.titlebar_h + t.control_h_md);
                    v.open_menu(pos, v.active, cx);
                },
            );
            end.child(more)
        };
        let tabs = div()
            .id("notes-tabs")
            .accessibility_id("notes-tabs")
            .role(Role::TabList)
            .aria_label(a.label("打开的笔记", "Open notes"))
            .min_w_0()
            .h_full()
            .flex()
            .overflow_x_scroll()
            .track_scroll(&self.strip)
            .children(self.tabs.iter().map(|tab| self.render_tab(tab, window, cx)));
        let drop_rest = div()
            .flex_1()
            .h_full()
            .on_drop(cx.listener(|v, c: &Carried, _, cx| v.move_tab(c.id, None, cx)));
        hrow()
            .relative()
            .flex_none()
            .w_full()
            .h(strip_h(t))
            .bg(t.sidebar_bg)
            .child(bottom_hairline(t))
            .children(side)
            .child(tabs)
            .child(div().flex_none().px(t.sp_1).child(new_btn))
            .child(drop_rest)
            .child(end)
    }

    pub(super) fn section(&self, cx: &gpui::App) -> Option<usize> {
        let tab = self.active()?;
        tab.reading.section(tab.editor.read(cx).caret())
    }
}
