//! Mutually exclusive, window-local dropdowns. Keep the trigger in layout and
//! paint the scrollable choices outside the panel's resize and list clips.
use crate::theme::ThemeTokens;
use crate::ui::{
    WindowShell,
    kit::{Button, ellipsis_text, hstack, stable_element_id, text_label},
    plugin_ui::panels::PanelKey,
    views::model_listener,
};
use gpui::{
    App, Context, Div, ElementId, Entity, InteractiveElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(in crate::ui) enum Menu {
    More(PanelKey),
    Sort,
    Location,
    Add,
    Sources,
    Filters,
    Bookmark(u64),
    Recent(u64),
    Entry(u64),
}

pub(in crate::ui) fn item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    t: ThemeTokens,
) -> Button {
    let label = label.into();
    Button::surface(
        id,
        Some(gpui::StyleRefinement::default().bg(t.hover)),
        Some(gpui::StyleRefinement::default().bg(t.selected)),
        t,
    )
    .w_full()
    .h(t.control_h_md)
    .flex_none()
    .flex()
    .items_center()
    .px(px(9.))
    .gap(px(5.))
    .text_size(t.text_sm)
    .text_color(t.text_muted)
    .aria_label(label.clone())
    .child(ellipsis_text(label).min_w_0().flex_1())
}

impl WindowShell {
    pub(super) fn show_sidebar_menu(&mut self, kind: Menu, w: &Window, cx: &mut Context<Self>) {
        self.panels.menu_height = f32::from(w.viewport_size().height);
        self.panels.menu = Some(kind);
        self.catalog_ui.playlist_segment_menu = None;
        self.notify_ui(cx);
    }
}

pub(in crate::ui) fn popup(
    model: &Entity<WindowShell>,
    kind: Menu,
    trigger: Button,
    cx: &App,
    build: impl FnOnce() -> Div,
) -> Div {
    let shell = model.read(cx);
    let t = ThemeTokens::of(cx);
    let open = shell.panels.menu == Some(kind);
    let trigger = trigger
        .selected(open)
        .aria_expanded(open)
        .stop_mouse_down(MouseButton::Left)
        .on_click_in_row(model_listener(model, move |s, _, w, cx| {
            if open {
                s.panels.menu = None;
                s.notify_ui(cx);
            } else {
                s.show_sidebar_menu(kind, w, cx);
            }
        }));
    div().relative().flex_none().child(trigger).when(open, |d| {
        let menu = div()
            .id(stable_element_id("panel-options", kind))
            .w(px(246.))
            .max_h(px((shell.panels.menu_height - 16.).clamp(96., 480.)))
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .occlude()
            .bg(t.panel)
            .border_1()
            .border_color(t.line_strong)
            .shadow_lg()
            .p(px(4.))
            .on_mouse_down_out(model_listener(model, move |s, _, _, cx| {
                if s.panels.menu == Some(kind) {
                    s.panels.menu = None;
                    s.notify_ui(cx);
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(model_listener(model, move |s, _, _, cx| {
                if s.panels.menu == Some(kind) {
                    s.panels.menu = None;
                    s.notify_ui(cx);
                }
                cx.stop_propagation();
            }))
            .child(build().flex_none());
        d.child(
            div().absolute().left_0().bottom_0().child(gpui::deferred(
                gpui::anchored()
                    .offset(gpui::point(px(0.), px(4.)))
                    .snap_to_window()
                    .child(menu),
            )),
        )
    })
}

pub(super) fn undo_bar(
    model: &Entity<WindowShell>,
    id: impl Into<ElementId>,
    message: impl Into<SharedString>,
    t: ThemeTokens,
    cx: &App,
    undo: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
) -> Div {
    let label = model.read(cx).ui_locale().pick("撤销", "Undo");
    hstack(8.)
        .flex_none()
        .max_w_full()
        .min_w_0()
        .px(px(10.))
        .py(px(4.))
        .border_t_1()
        .border_color(t.line)
        .bg(t.panel)
        .child(
            ellipsis_text(message)
                .flex_auto()
                .text_size(t.text_sm)
                .text_color(t.text),
        )
        .child(
            div()
                .flex_none()
                .w(px(1.))
                .h(t.control_h_sm)
                .bg(t.line_strong),
        )
        .child(
            Button::ghost(id, t)
                .aria_label(label)
                .stop_mouse_down(MouseButton::Left)
                .px(px(6.))
                .child(text_label(label, t.text_sm, t.text))
                .on_click_in_row(model_listener(model, move |s, _, w, cx| undo(s, w, cx))),
        )
}
