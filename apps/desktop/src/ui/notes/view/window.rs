//! The separate window: a title bar around the shared view.
use super::super::NotesEvent;
use super::{NotesView, strip::focus};
use crate::{
    platform,
    ui::{
        kit::{self, Button, Glyph},
        titlebar::plain_titlebar,
    },
};
use gpui::{Context, Entity, Render, SharedString, Window, div, prelude::*, px};

/// The three caption cells `plain_titlebar` draws at the right on Windows.
const CAPTIONS: f32 = 120.;

pub(in crate::ui) struct NotesWindow {
    view: Entity<NotesView>,
}

impl NotesWindow {
    pub fn new(view: Entity<NotesView>, cx: &mut Context<Self>) -> Self {
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        Self { view }
    }
}

impl Render for NotesWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let a = self.view.read(cx).appearance;
        let t = a.tokens();
        let buttons = self.view.update(cx, |view, cx| {
            let split = view.split;
            let label = a.label("分屏", "Split");
            let toggle = Button::compact_icon("notes-split", Glyph::Preview, label, t)
                .accessibility_id("notes-split")
                .toggled(split)
                .focus_handle(&focus(window, "notes-split", cx))
                .tooltip(kit::tooltip_view(t, label, None))
                .disabled(view.active.is_none())
                .on_activate(cx, |view, _, cx| view.set_split(!view.split, cx))
                .into_any_element();
            let dock = view.icon(
                "notes-dock",
                Glyph::PanelRight,
                a.label("贴在播放窗口右侧", "Dock beside the player"),
                window,
                cx,
                |_, _, cx| cx.emit(NotesEvent::Dock),
            );
            [toggle, dock]
        });
        let buttons = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .children(buttons);
        let view = self.view.downgrade();
        // The host stores unsaved text before it closes the window.
        let close = move |_: &mut Window, cx: &mut gpui::App| {
            let _ = view.update(cx, |_, cx| cx.emit(NotesEvent::Close));
        };
        let bar = match plain_titlebar(a.label("笔记", "Notes"), a, window, close) {
            Some(bar) => bar.relative().child(
                buttons
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(if platform::DRAWS_CAPTION {
                        CAPTIONS + 4.
                    } else {
                        8.
                    }))
                    .occlude(),
            ),
            // The system draws the bar above; the buttons get a row of their own.
            None => div()
                .id("notes-buttons")
                .flex_none()
                .h(t.titlebar_h)
                .px(px(8.))
                .flex()
                .items_center()
                .justify_end()
                .bg(t.titlebar_bg)
                .border_b_1()
                .border_color(t.line)
                .child(buttons),
        };
        div()
            .id("notes-window")
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .font_family(SharedString::from(a.ui_font_name().to_owned()))
            .text_size(t.text_md)
            .child(bar)
            .child(div().flex_1().min_h_0().child(self.view.clone()))
    }
}
