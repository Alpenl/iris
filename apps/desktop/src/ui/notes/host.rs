//! The player's side of notes: where they are shown, jumping to what they
//! point at, and handing them the current time, frame, caption or point.
use super::NotesView;
use crate::ui::Desktop;
use gpui::{Context, Entity, Window};

/// Held by each player window.
#[derive(Default)]
pub(in crate::ui) struct Capture {
    /// Present while notes sit beside this player.
    docked: Option<Entity<NotesView>>,
}

impl Desktop {
    pub(in crate::ui) fn open_notes(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        let _ = &self.notes.docked;
    }

    /// The viewer has handed over a selected passage. Nothing is stored until saved.
    pub(in crate::ui) fn open_note_excerpt(
        &mut self,
        _owner: (u64, u64),
        _excerpt: String,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    pub(in crate::ui) fn keep_note_text(
        &mut self,
        _owner: (u64, u64),
        _text: String,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}
