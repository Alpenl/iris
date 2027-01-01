//! The separate window: a title bar around the shared view.
use super::super::NotesEvent;
use super::{
    NotesView,
    strip::{focus, hrow, root_box},
};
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
            let label = a.label("分屏", "Split");
            let toggle = Button::compact_icon("notes-split", Glyph::Preview, label, t)
                .accessibility_id("notes-split")
                .toggled(view.split)
                .focus_handle(&focus(window, "notes-split", cx))
                .tooltip(kit::tooltip_view(t, label, None))
                .disabled(view.active.is_none())
                .on_activate(cx, |v, _, cx| v.set_split(!v.split, cx))
                .into_any_element();
            let dock = view.icon(
                "notes-dock",
                Glyph::PanelRight,
                ("贴回播放窗口", "Dock in the player window"),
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
            hrow()
                .flex_none()
                .gap(px(2.))
                .pr(px(8.))
                .child(toggle)
                .children(fix)
                .child(dock)
                .into_any_element()
        });
        let follows = self.view.read(cx).media.as_ref().map(|media| {
            SharedString::from(if a.english() {
                format!("Following {}", media.title)
            } else {
                format!("跟随 {}", media.title)
            })
        });
        let view = self.view.downgrade();
        let close = move |_: &mut Window, cx: &mut gpui::App| {
            _ = view.update(cx, |_, cx| cx.emit(NotesEvent::Close))
        };
        // Linux draws the bar above. The buttons get a row of their own there.
        let bar = if platform::IS_MACOS || platform::DRAWS_CAPTION {
            let name = a.label("笔记", "Notes");
            plain_titlebar(name, follows, Some(buttons), a, window, close)
        } else {
            Some(
                hrow()
                    .id("notes-buttons")
                    .flex_none()
                    .h(t.titlebar_h)
                    .pl(t.sp_3)
                    .bg(t.titlebar_bg)
                    .border_b_1()
                    .border_color(t.line)
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(kit::ellipsis_text(follows.unwrap_or_default()).flex_1())
                    .child(buttons),
            )
        };
        root_box("notes-window", a)
            .children(bar)
            .child(div().flex_1().min_h_0().child(self.view.clone()))
    }
}
