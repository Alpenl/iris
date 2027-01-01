//! Translate physical GPUI events after modal/composition routing and before
//! the player's local controls. No raw fallback for an unbound shortcut.
mod dispatch;
mod hints;
mod pointer;
mod profile;
mod review;
pub(in crate::ui) use profile::{
    GestureRows, gesture_rows, recorded_gestures, restore_keyboard, save_keyboard,
    validate_keyboard,
};

use super::{Desktop, notes::Insert};
pub(super) use dispatch::WindowKeys;
use dispatch::{Decision, canonical_keystroke};
use gpui::{Context, Div, KeyDownEvent, KeyUpEvent, Keystroke, Stateful, Window, prelude::*};
pub(super) use hints::photo_help;
use iris_app::{
    LoadId, Phase,
    shortcuts::{Command, Content, Focus},
};
pub use profile::{FileError, export_for_json, export_json, preview_for_json, preview_json};
pub(in crate::ui) use review::{Review, content_label, scheme_name};

impl Desktop {
    /// AccessKit Windows exposes the description as UIA FullDescription.
    /// Keep the name stable and also set the dedicated shortcut property.
    pub(super) fn with_shortcut_hint(
        &self,
        button: Stateful<Div>,
        command: Command,
    ) -> Stateful<Div> {
        let sibling_available = match command {
            Command::CycleAbLoop => {
                self.command_available(Command::ClearAbLoop, self.command_owner())
            }
            Command::ClearAbLoop => {
                self.command_available(Command::CycleAbLoop, self.command_owner())
            }
            _ => false,
        };
        let (shortcut, description) = self.shortcut_keys.cached_button_hint(
            &self.keymap,
            self.shortcut_content(),
            command,
            self.appearance,
            sibling_available,
        );
        button
            .when_some(shortcut, |v, keys| v.aria_keyshortcuts(keys))
            .when_some(description, |v, text| v.aria_description(text))
    }

    /// None means that dispatch is complete, including when the editor or a
    /// focused GPUI button should keep the event. Some goes to local handlers.
    pub(super) fn shortcut_down(
        &mut self,
        owner: Option<LoadId>,
        focus: Focus,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<KeyDownEvent> {
        self.shortcut_keys.pointer = Default::default();
        if owner != self.command_owner()
            || self.modal_open()
            || self.choosing
            || self.player.phase() == Phase::Closed
        {
            return None;
        }
        let focus = if focus == Focus::Text && event.prefer_character_input {
            Focus::Composing
        } else {
            focus
        };
        let content = self.shortcut_content();
        let (decision, blocked_key) = self.shortcut_keys.decide_stroke(
            &self.keymap,
            owner,
            content,
            focus,
            &event.keystroke,
            event.is_held,
        )?;
        match decision {
            Decision::Original => {
                return Some(KeyDownEvent {
                    keystroke: event.keystroke.clone(),
                    is_held: event.is_held,
                    prefer_character_input: event.prefer_character_input,
                });
            }
            Decision::Control(spec) => {
                let canonical = canonical_keystroke(spec)
                    .cloned()
                    .or_else(|| Keystroke::parse_with_os(spec, cx.platform_info().os).ok())?;
                return Some(KeyDownEvent {
                    keystroke: canonical,
                    is_held: event.is_held,
                    prefer_character_input: false,
                });
            }
            Decision::Local => return None,
            Decision::Command(command) => {
                // The palette and shortcuts share command availability and
                // recheck the original load immediately before execution.
                if !self.execute_command(command, owner, window, cx) {
                    return None;
                }
            }
            Decision::ResetAppearance => {
                self.reset_appearance(window, cx);
            }
            Decision::Region(reverse) => self.move_region(reverse, window, cx),
            // A reserved extension key never falls through to player
            // defaults. Resolve it against the currently authorized session.
            Decision::Blocked if !event.is_held && content == Content::Image => {
                if let Some(key) = blocked_key.as_ref() {
                    self.culling_shortcut(focus, key, window, cx);
                }
            }
            Decision::Blocked
                if !event.is_held && matches!(content, Content::Video | Content::Audio) =>
            {
                if let Some(key) = blocked_key.as_ref() {
                    self.study_shortcut(focus, key, window, cx);
                }
            }
            Decision::Blocked => {}
        }
        window.prevent_default();
        cx.stop_propagation();
        None
    }

    /// Notes take something from the player while they follow this window.
    pub(super) fn note_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let still = self.player.state().still_image;
        let insert = match command {
            Command::NoteTime => Insert::Time,
            Command::NoteCaption => Insert::Caption,
            Command::NoteFrame if still => Insert::Point,
            Command::NoteFrame => Insert::Frame,
            _ => return false,
        };
        let open = self.notes.followed();
        if open {
            self.capture_note(insert, window, cx);
        }
        open
    }

    /// Release against the accepted press even when Shift was released
    /// first or a modal now owns key-down. Never release a later load.
    pub(super) fn shortcut_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = self.command_owner();
        let Some(spec) = self.shortcut_keys.release_stroke(owner, &event.keystroke) else {
            return;
        };
        let Some(keystroke) = canonical_keystroke(spec)
            .cloned()
            .or_else(|| Keystroke::parse_with_os(spec, cx.platform_info().os).ok())
        else {
            return;
        };
        let mapped = KeyUpEvent { keystroke };
        if spec == "z" {
            self.photo_key_up(&mapped, window, cx);
        } else {
            self.speed_key_up(&mapped, window, cx);
        }
    }

    fn move_region(&self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Each entry is a mounted anchor. Tab keeps normal traversal within
        // and across regions. Empty views have neither timeline nor transport.
        let mut regions = vec![self.entry_focus(), &self.focus];
        if matches!(
            self.player.phase(),
            Phase::Playing | Phase::Paused | Phase::Ended
        ) {
            if self.player.state().still_image {
                regions.push(&self.screen_focus);
            } else {
                if self.player.state().duration.is_some() {
                    regions.push(&self.timeline.focus);
                }
                regions.push(&self.toggle_focus);
            }
        }
        regions.extend(self.workspace.region(window));
        let at = regions.iter().position(|handle| handle.is_focused(window));
        let len = regions.len();
        let next = match (at, reverse) {
            (None, false) => 0,
            (None, true) => len - 1,
            (Some(i), true) => (i + len - 1) % len,
            (Some(i), false) => (i + 1) % len,
        };
        window.focus(regions[next], cx);
    }
}

#[test]
fn reopening_the_same_item_cannot_inherit_a_remapped_key_release() {
    use iris_app::{
        Player,
        shortcuts::{Chord, Command, Content, Edit, Keymap},
    };
    let mut player = Player::default();
    let before = player.open("clip".into()).unwrap().id();
    let mut map = Keymap::default();
    map.confirm(
        map.edit(
            Command::HoldSpeedBoost,
            Content::Video,
            Edit::Replace("shift-/"),
        )
        .unwrap(),
    )
    .unwrap();
    let mut keys = WindowKeys::default();
    assert_eq!(
        keys.decide(
            &map,
            Some(before),
            Content::Video,
            Focus::Content,
            &Chord::parse("?").unwrap(),
            false
        ),
        Decision::Control("d")
    );
    let after = player.open("clip".into()).unwrap().id();
    assert_ne!(after, before);
    let release = Chord::parse("/").unwrap();
    assert_eq!(keys.release(Some(after), &release), None);
    assert_eq!(keys.release(Some(before), &release), None);
}
