//! Notes beside the player, in the area that they share with other panels.
use super::super::NotesView;
use crate::ui::Desktop;
use gpui::{AnyElement, Context, Entity, FocusHandle, Window, div, prelude::*};

pub(super) struct Panel {
    pub view: Entity<NotesView>,
    pub focus: FocusHandle,
}

impl Panel {
    pub fn new(view: Entity<NotesView>, cx: &Context<Desktop>) -> Self {
        Self {
            view,
            focus: cx.focus_handle(),
        }
    }
}

impl Desktop {
    pub(in crate::ui) fn notes_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.notes
            .panel
            .as_ref()
            .is_some_and(|p| p.focus.contains_focused(window, cx))
    }

    pub(in crate::ui) fn notes_actions(
        &self,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> Option<gpui::Div> {
        let view = self.notes.panel.as_ref()?.view.clone();
        Some(view.update(cx, |view, cx| view.column_actions(window, cx)))
    }

    pub(in crate::ui) fn notes_body(&self) -> Option<AnyElement> {
        let panel = self.notes.panel.as_ref()?;
        Some(
            div()
                .size_full()
                .track_focus(&panel.focus)
                .child(panel.view.clone())
                .into_any_element(),
        )
    }
}
