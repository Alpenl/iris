//! The separate window: a title bar around the shared view.
use super::super::NotesEvent;
use super::{
    NotesView,
    strip::{hrow, root_box},
};
use crate::{
    platform,
    ui::{
        kit::{self, Glyph},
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
        let buttons = self.view.update(cx, |v, cx| {
            let mut btn =
                |id,
                 g,
                 lbl,
                 on,
                 off,
                 act: fn(&mut NotesView, &mut Window, &mut Context<NotesView>)| {
                    v.icon_state(id, g, lbl, on, off, window, cx, act)
                };
            let split = btn(
                "notes-split",
                Glyph::Preview,
                ("分屏", "Split"),
                Some(v.split),
                v.active.is_none(),
                |v, _, cx| v.set_split(!v.split, cx),
            );
            let fix = v.media.is_some().then(|| {
                let g = if v.fixed { Glyph::PinFill } else { Glyph::Pin };
                let lbl = ("只跟随这个播放窗口", "Follow only this player");
                btn("notes-fix", g, lbl, Some(v.fixed), false, |_, _, cx| {
                    cx.emit(NotesEvent::Fix)
                })
            });
            let dock_lbl = ("贴回播放窗口", "Dock in the player window");
            let dock = btn(
                "notes-dock",
                Glyph::PanelRight,
                dock_lbl,
                None,
                false,
                |_, _, cx| cx.emit(NotesEvent::Dock),
            );
            hrow()
                .flex_none()
                .gap(px(2.))
                .pr(px(8.))
                .child(split)
                .children(fix)
                .child(dock)
                .into_any_element()
        });
        let follows = self.view.read(cx).media.as_ref().map(|m| {
            let prefix = a.label("跟随 ", "Following ");
            SharedString::from(format!("{prefix}{}", m.title))
        });
        let view = self.view.downgrade();
        let close = move |_: &mut Window, cx: &mut gpui::App| {
            _ = view.update(cx, |_, cx| cx.emit(NotesEvent::Close))
        };
        let bar = if platform::IS_MACOS || platform::DRAWS_CAPTION {
            plain_titlebar(
                a.label("笔记", "Notes"),
                follows,
                Some(buttons),
                a,
                window,
                close,
            )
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
