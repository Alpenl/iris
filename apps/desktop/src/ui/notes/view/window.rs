//! The separate window. The notes reach its edges; there is no bar above them.
use super::super::NotesEvent;
use super::{
    NotesView,
    parts::{head_height, hrow, root_box},
};
use crate::{
    platform,
    ui::{
        kit::Glyph,
        titlebar::{caption_buttons, drag_region},
        tools::{DOCK_GLYPH, DOCK_WORDS},
        window_placement::remember_notes,
    },
};
use gpui::{Context, Div, Entity, Render, Window, div, point, prelude::*, px};

pub(in crate::ui) struct NotesWindow {
    view: Entity<NotesView>,
}

impl NotesWindow {
    pub fn new(view: Entity<NotesView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let align = |view: &NotesView, window: &Window| {
            platform::window_placement::align_lights(window, head_height(view.appearance.tokens()));
        };
        align(view.read(cx), window);
        cx.observe_in(&view, window, move |_, view, window, cx| {
            align(view.read(cx), window);
            cx.notify();
        })
        .detach();
        cx.observe_window_bounds(window, move |host, window, cx| {
            align(host.view.read(cx), window);
            remember_notes(window, cx);
        })
        .detach();
        Self { view }
    }
}

impl Render for NotesWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let a = self.view.read(cx).appearance;
        root_box("notes-window", a).child(div().flex_1().min_h_0().child(self.view.clone()))
    }
}

impl NotesView {
    /// The top of the text: a stretch that moves the window, and its buttons.
    pub(super) fn render_top(
        &self,
        wide: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = self.appearance.tokens();
        let all = (!wide).then(|| self.list_button(window, cx));
        let more = self.icon(
            "notes-more",
            Glyph::More,
            ("更多", "More"),
            window,
            cx,
            move |v, w, cx| {
                v.open_menu(
                    point(w.viewport_size().width - px(12.), px(head_height(t))),
                    cx,
                );
            },
        );
        let (glyph, words) = (DOCK_GLYPH, DOCK_WORDS);
        let dock = self.icon("notes-dock", glyph, words, window, cx, |_, _, cx| {
            cx.emit(NotesEvent::Dock)
        });
        let caption = platform::DRAWS_CAPTION.then(|| {
            let weak = cx.weak_entity();
            caption_buttons(self.appearance, t, window, move |_, cx| {
                _ = weak.update(cx, |_, cx| cx.emit(NotesEvent::Close))
            })
        });
        hrow()
            .flex_none()
            .w_full()
            .h(px(head_height(t)))
            .gap(px(4.))
            .when(!wide, |v| v.pl(px(Self::lights(window))))
            .when(!platform::DRAWS_CAPTION, |v| v.pr(px(12.)))
            .child(drag_region(
                div().id("notes-drag").flex_1().h_full(),
                window,
            ))
            .children(all)
            .child(more)
            .child(dock)
            .children(caption)
    }

    /// The same buttons for the column, which has its own row for them.
    pub(in crate::ui) fn column_actions(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let more = self.icon(
            "notes-more",
            Glyph::More,
            ("更多", "More"),
            window,
            cx,
            |v, _, cx| {
                let area = v.area.get();
                v.open_menu(point(area.right() - px(12.), area.top()), cx);
            },
        );
        hrow()
            .flex_none()
            .gap(px(4.))
            .child(self.list_button(window, cx))
            .child(more)
    }

    fn list_button(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let words = if self.browsing && self.active().is_some() {
            ("返回笔记", "Back to the note")
        } else {
            ("全部笔记", "All notes")
        };
        self.icon("notes-all", Glyph::Menu, words, window, cx, |v, _, cx| {
            v.browsing = !v.browsing;
            if v.browsing {
                v.refresh_list(std::time::Duration::ZERO, cx);
            } else {
                v.focus_editor(cx);
            }
            cx.notify();
        })
    }
}
