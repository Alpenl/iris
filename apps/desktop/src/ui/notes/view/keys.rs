//! Shortcuts that work anywhere in notes.
use super::super::{Insert, Kind, NotesEvent};
use super::{NotesView, progress::Job};
use crate::platform::IS_MACOS;
use gpui::{Context, KeyDownEvent, SharedString, Window};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    New,
    Save,
    Close,
    Step { back: bool },
    Insert(Insert),
}

#[derive(Clone, Copy, Default)]
pub(super) struct Held {
    pub main: bool,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
}

pub(super) fn command(key: &str, h: Held) -> Option<Command> {
    Some(match key {
        "tab" if h.control && !h.alt => Command::Step { back: h.shift },
        "[" | "{" if h.main && h.shift && !h.alt => Command::Step { back: true },
        "]" | "}" if h.main && h.shift && !h.alt => Command::Step { back: false },
        "n" if h.main && !h.alt && !h.shift => Command::New,
        "s" if h.main && !h.alt && !h.shift => Command::Save,
        "w" if h.main && !h.alt && !h.shift => Command::Close,
        "t" if h.alt && !h.main && !h.control && !h.shift => Command::Insert(Insert::Time),
        "f" if h.alt && !h.main && !h.control && !h.shift => Command::Insert(Insert::Frame),
        "c" if h.alt && !h.main && !h.control && !h.shift => Command::Insert(Insert::Caption),
        _ => return None,
    })
}

pub(super) fn inserts(kind: Kind) -> &'static [Insert] {
    match kind {
        Kind::Video => &[Insert::Time, Insert::Frame, Insert::Caption],
        Kind::Audio => &[Insert::Time],
        Kind::Photo => &[Insert::Point],
    }
}

pub(super) fn insert_hint(insert: Insert) -> SharedString {
    let key = match insert {
        Insert::Time => "T",
        Insert::Frame | Insert::Point => "F",
        Insert::Caption => "C",
    };
    format!("{}{key}", if IS_MACOS { "⌥" } else { "Alt+" }).into()
}

pub(super) fn main_hint(key: &str) -> SharedString {
    format!("{}{key}", if IS_MACOS { "⌘" } else { "Ctrl+" }).into()
}

impl NotesView {
    pub(super) fn key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mods, key) = (event.keystroke.modifiers, event.keystroke.key.as_str());
        let held = Held {
            main: mods.secondary(cx),
            control: mods.control,
            alt: mods.alt,
            shift: mods.shift,
        };
        if self.popup_key(key, held, cx) || command(key, held).map(|c| self.run(c, cx)).is_some() {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn run(&mut self, command: Command, cx: &mut Context<Self>) {
        match command {
            Command::New => self.new_note(cx),
            Command::Save => {
                if let Some(id) = self.active {
                    self.want(id, Job::Save, cx);
                }
            }
            Command::Close => match self.active {
                Some(id) => self.close_tab(id, cx),
                None => cx.emit(NotesEvent::Close),
            },
            Command::Step { back } => self.step_tab(back, cx),
            Command::Insert(insert) => {
                let insert = match (insert, self.media.as_ref().map(|m| m.kind)) {
                    (Insert::Frame, Some(Kind::Photo)) => Insert::Point,
                    _ => insert,
                };
                cx.emit(NotesEvent::Insert(insert));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, Held, Insert, command};

    #[test]
    fn typing_and_editor_shortcuts_pass_through() {
        let main = Held {
            main: true,
            ..Held::default()
        };
        let alt = Held {
            alt: true,
            ..Held::default()
        };
        assert_eq!(command("w", main), Some(Command::Close));
        assert_eq!(command("t", alt), Some(Command::Insert(Insert::Time)));
        assert_eq!(command("]", main), None);
        assert_eq!(command("tab", Held::default()), None);
        assert_eq!(command("t", Held::default()), None);
        let altgr = Held {
            main: true,
            control: true,
            alt: true,
            shift: false,
        };
        for key in ["t", "f", "c", "s", "n", "w"] {
            assert_eq!(command(key, altgr), None);
        }
        let shift = Held {
            shift: true,
            ..main
        };
        assert_eq!(command("}", shift), Some(Command::Step { back: false }));
        assert_eq!(command("[", shift), Some(Command::Step { back: true }));
    }
}
