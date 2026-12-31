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

/// A tab on its way to another place in the row.
#[derive(Clone)]
struct Carried {
    id: u64,
    title: SharedString,
    t: ThemeTokens,
}

impl Render for Carried {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let t = self.t;
        div()
            .max_w(px(TAB_MAX))
            .h(strip_h(t))
            .px(t.sp_3)
            .flex()
            .items_center()
            .rounded(t.r_sm)
            .border_1()
            .border_color(t.line_strong)
            .bg(t.bg)
            .text_size(t.text_sm)
            .text_color(t.text)
            .child(kit::ellipsis_text(self.title.clone()))
    }
}

/// Keyboard focus of one control, kept by the window that draws it.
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

impl NotesView {
    pub(super) fn icon(
        &self,
        id: &'static str,
        glyph: Glyph,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> AnyElement {
        let t = self.appearance.tokens();
        Button::compact_icon(id, glyph, label, t)
            .accessibility_id(id)
            .focus_handle(&focus(window, id, cx))
            .tooltip(kit::tooltip_view(t, label, None))
            .on_activate(cx, act)
            .into_any_element()
    }

    fn render_tab(&self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let a = self.appearance;
        let t = a.tokens();
        let id = tab.id;
        let active = self.active == Some(id);
        let dirty = tab.progress.dirty();
        let title = self.title(tab);
        let close = Button::compact_icon(
            ("note-tab-close", id),
            Glyph::Close,
            a.label("关闭", "Close"),
            t,
        )
        .accessibility_id(format!("note-tab-close-{id}"))
        .focus_handle(&focus(window, ("note-tab-close", id), cx))
        .on_press_in_row({
            let weak = cx.weak_entity();
            move |_, cx| {
                let _ = weak.update(cx, |view, cx| view.close_tab(id, cx));
            }
        });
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
        .on_activate(cx, move |view, _, cx| view.activate(id, cx))
        .role(Role::Tab)
        .aria_selected(active)
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |view, _, _, cx| {
                cx.stop_propagation();
                view.close_tab(id, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                view.open_menu(event.position, Some(id), cx);
            }),
        )
        // The player's window moves with any press that nobody keeps.
        .on_mouse_down(MouseButton::Left, |_, _, _| window_drag::keep_press())
        .on_drag(
            Carried {
                id,
                title: title.clone(),
                t,
            },
            |carried, _, _, cx| cx.new(|_| carried.clone()),
        )
        .drag_over::<Carried>(move |style, carried, _, _| {
            if carried.id == id {
                style
            } else {
                style.bg(t.accent_tint)
            }
        })
        .on_drop(cx.listener(move |view, carried: &Carried, _, cx| {
            view.move_tab(carried.id, Some(id), cx);
        }))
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
        // The open tab joins the text below it.
        .when(!active, |v| {
            v.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(1.))
                    .bg(t.line),
            )
        })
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
                    v.opacity(0.).group_hover(HOVER, |style| style.opacity(1.))
                })
                .child(close),
        )
        .into_any_element()
    }

    pub(super) fn render_strip(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let a = self.appearance;
        let t = a.tokens();
        let tabs = self
            .tabs
            .iter()
            .map(|tab| self.render_tab(tab, window, cx))
            .collect::<Vec<_>>();
        let new = self.icon(
            "notes-new",
            Glyph::Plus,
            a.label("新建笔记", "New note"),
            window,
            cx,
            |view, _, cx| view.new_note(cx),
        );
        let mut end = Vec::new();
        if self.docked {
            if self
                .active()
                .is_some_and(|tab| !tab.reading.outline.is_empty())
            {
                end.push(self.icon(
                    "notes-outline",
                    Glyph::AlignLeft,
                    a.label("大纲", "Outline"),
                    window,
                    cx,
                    |view, _, cx| {
                        let selected = view.section(cx).unwrap_or(0);
                        view.popup = Some(Popup::Outline { selected });
                        cx.notify();
                    },
                ));
            }
            end.push(self.icon(
                "notes-pop-out",
                Glyph::Expand,
                a.label("在独立窗口中打开", "Open in its own window"),
                window,
                cx,
                |_, _, cx| cx.emit(NotesEvent::PopOut),
            ));
            end.push(self.icon(
                "notes-close",
                Glyph::Close,
                a.label("关闭笔记", "Close notes"),
                window,
                cx,
                |_, _, cx| cx.emit(NotesEvent::Close),
            ));
        } else {
            let more = a.label("更多", "More");
            let weak = cx.weak_entity();
            end.push(
                Button::compact_icon("notes-more", Glyph::More, more, t)
                    .accessibility_id("notes-more")
                    .focus_handle(&focus(window, "notes-more", cx))
                    .tooltip(kit::tooltip_view(t, more, None))
                    .on_press(move |window, cx| {
                        // Below the button, also when a key opened it.
                        let right = window.viewport_size().width;
                        let at = point(right, t.titlebar_h + t.control_h_md);
                        let _ = weak.update(cx, |view, cx| view.open_menu(at, view.active, cx));
                    })
                    .into_any_element(),
            );
        }
        let side = (!self.docked).then(|| {
            let label = if self.side {
                a.label("收起侧栏", "Hide the sidebar")
            } else {
                a.label("展开侧栏", "Show the sidebar")
            };
            let button = self.icon(
                "notes-side",
                Glyph::PanelLeft,
                label,
                window,
                cx,
                |view, _, cx| {
                    view.side = !view.side;
                    cx.notify();
                },
            );
            div()
                .flex_none()
                .h_full()
                .px(t.sp_1)
                .flex()
                .items_center()
                .border_r_1()
                .border_color(t.line)
                .child(button)
        });
        div()
            .relative()
            .flex_none()
            .w_full()
            .h(strip_h(t))
            .flex()
            .items_center()
            .bg(t.sidebar_bg)
            // Under the tabs, so the open one can cover it.
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(1.))
                    .bg(t.line),
            )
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
                    .children(tabs),
            )
            .child(div().flex_none().px(t.sp_1).child(new))
            .child(div().flex_1().h_full().on_drop(cx.listener(
                |view, carried: &Carried, _, cx| {
                    view.move_tab(carried.id, None, cx);
                },
            )))
            .child(
                div()
                    .flex_none()
                    .px(t.sp_1)
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .children(end),
            )
    }

    /// Heading the caret is under.
    pub(super) fn section(&self, cx: &gpui::App) -> Option<usize> {
        let tab = self.active()?;
        tab.reading.section(tab.editor.read(cx).caret())
    }
}
