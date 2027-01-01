//! The separate window: a title bar around the shared view.
use super::super::NotesEvent;
use super::{NotesView, strip::focus};
use crate::{
    platform,
    ui::{
        kit::{self, Button, Glyph},
        titlebar::plain_titlebar,
        window_placement::remember_notes,
    },
};
use gpui::{Context, Entity, Render, SharedString, Window, div, prelude::*, px};

pub(in crate::ui) struct NotesWindow {
    view: Entity<NotesView>,
}

impl NotesWindow {
    pub fn new(view: Entity<NotesView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        cx.observe_window_bounds(window, |_, window, cx| remember_notes(window, cx))
            .detach();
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
                a.label("贴回播放窗口", "Dock in the player window"),
                window,
                cx,
                |_, _, cx| cx.emit(NotesEvent::Dock),
            );
            let fixed = view.fixed;
            let label = a.label("只跟随这个播放窗口", "Follow only this player");
            let glyph = if fixed { Glyph::PinFill } else { Glyph::Pin };
            let fix = view.media.is_some().then(|| {
                Button::compact_icon("notes-fix", glyph, label, t)
                    .accessibility_id("notes-fix")
                    .toggled(fixed)
                    .focus_handle(&focus(window, "notes-fix", cx))
                    .tooltip(kit::tooltip_view(t, label, None))
                    .on_activate(cx, |_, _, cx| cx.emit(NotesEvent::Fix))
                    .into_any_element()
            });
            [Some(toggle), fix, Some(dock)]
        });
        let follows = self.view.read(cx).media.as_ref().map(|media| {
            SharedString::from(if a.english() {
                format!("Following {}", media.title)
            } else {
                format!("跟随 {}", media.title)
            })
        });
        let buttons = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .pr(px(8.))
            .children(buttons.into_iter().flatten())
            .into_any_element();
        let view = self.view.downgrade();
        // The host stores unsaved text before it closes the window.
        let close = move |_: &mut Window, cx: &mut gpui::App| {
            let _ = view.update(cx, |_, cx| cx.emit(NotesEvent::Close));
        };
        // Linux draws the bar above. The buttons get a row of their own there.
        let bar = if platform::IS_MACOS || platform::DRAWS_CAPTION {
            let name = a.label("笔记", "Notes");
            plain_titlebar(name, follows, Some(buttons), a, window, close)
        } else {
            Some(
                div()
                    .id("notes-buttons")
                    .flex_none()
                    .h(t.titlebar_h)
                    .pl(t.sp_3)
                    .flex()
                    .items_center()
                    .bg(t.titlebar_bg)
                    .border_b_1()
                    .border_color(t.line)
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(kit::ellipsis_text(follows.unwrap_or_default()).flex_1())
                    .child(buttons),
            )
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
            .children(bar)
            .child(div().flex_1().min_h_0().child(self.view.clone()))
    }
}
