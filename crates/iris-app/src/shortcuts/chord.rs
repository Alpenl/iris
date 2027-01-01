//! Canonical physical keys. Keep the portable primary modifier until we know
//! which host is interpreting the binding, including for conflict previews.
use super::{Command, Error, catalog::Scope};
use iris_base::text::is_unsafe_line_char;
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Host {
    Mac,
    Other,
}

impl Host {
    pub const CURRENT: Self = if cfg!(target_os = "macos") {
        Self::Mac
    } else {
        Self::Other
    };

    fn primary(self) -> u8 {
        if self == Self::Mac { PLATFORM } else { CONTROL }
    }
}

const SECONDARY: u8 = 1;
const PLATFORM: u8 = 2;
const CONTROL: u8 = 4;
const ALT: u8 = 8;
const SHIFT: u8 = 16;

fn modifier(name: &str) -> Option<u8> {
    match name {
        "secondary" => Some(SECONDARY),
        "cmd" | "command" | "platform" | "win" | "super" | "meta" => Some(PLATFORM),
        "ctrl" | "control" => Some(CONTROL),
        "alt" | "option" => Some(ALT),
        "shift" => Some(SHIFT),
        _ => None,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Chord {
    flags: u8,
    key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKey {
    NextFocus,
    PreviousFocus,
    NextRegion,
    PreviousRegion,
    Escape,
    Palette,
    Info,
    ResetAppearance,
    CloseWindow,
    Quit,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Content,
    Workspace,
    Button,
    InputList,
    Timeline,
    Volume,
    Text,
    Composing,
    Modal,
}

impl Chord {
    /// Parse the existing single-stroke keymap syntax. A trailing "--" is
    /// a minus key, not an empty chord or the start of another shortcut.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        if raw.chars().any(is_unsafe_line_char) {
            return Err(Error::Invalid);
        }
        let raw = raw.trim();
        let (prefix, key) = if let Some(prefix) = raw.strip_suffix("--") {
            (Some(prefix), "-")
        } else if raw == "-" {
            (None, "-")
        } else {
            raw.rsplit_once('-')
                .map_or((None, raw), |(prefix, key)| (Some(prefix), key))
        };
        let mut flags = 0;
        if let Some(prefix) = prefix {
            for part in prefix.split('-') {
                flags |= modifier(&part.to_ascii_lowercase()).ok_or(Error::Invalid)?;
            }
        }
        Self::normalize(key, flags)
    }

    pub fn from_parts(
        key: &str,
        platform: bool,
        control: bool,
        alt: bool,
        shift: bool,
    ) -> Result<Self, Error> {
        let flags = (u8::from(platform) * PLATFORM)
            | (u8::from(control) * CONTROL)
            | (u8::from(alt) * ALT)
            | (u8::from(shift) * SHIFT);
        Self::normalize(if key == " " { "space" } else { key }, flags)
    }

    fn normalize(raw: &str, mut flags: u8) -> Result<Self, Error> {
        if raw.is_empty()
            || (raw != "-" && raw.contains('-'))
            || raw
                .chars()
                .any(|c| c.is_whitespace() || is_unsafe_line_char(c))
        {
            return Err(Error::Invalid);
        }
        let lower = raw.to_ascii_lowercase();
        if modifier(&lower).is_some() || matches!(lower.as_str(), "capslock" | "fn" | "function") {
            return Err(Error::Invalid);
        }
        if raw.len() == 1 && raw.as_bytes()[0].is_ascii_uppercase() {
            flags |= SHIFT;
        }
        let key = match lower.as_str() {
            "esc" => "escape",
            "return" => "enter",
            "pgup" => "pageup",
            "pgdn" => "pagedown",
            "del" => "delete",
            "ins" => "insert",
            "arrowleft" => "left",
            "arrowright" => "right",
            "arrowup" => "up",
            "arrowdown" => "down",
            "backtab" => {
                flags |= SHIFT;
                "tab"
            }
            key => key,
        };
        // GPUI can report either the shifted glyph or a base key + Shift.
        // Store the base so releasing Shift before the key still ends a hold.
        const SHIFTED: &str = "~!@#$%^&*()_+{}|:\"<>?";
        const BASE: &str = "\x601234567890-=[]\\;',./";
        let key = if key.len() == 1
            && let Some(at) = SHIFTED.find(key)
        {
            flags |= SHIFT;
            &BASE[at..at + 1]
        } else {
            key
        };
        Ok(Self {
            flags,
            key: key.to_owned(),
        })
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    fn flags_on(&self, host: Host) -> u8 {
        if self.flags & SECONDARY != 0 {
            (self.flags & !SECONDARY) | host.primary()
        } else {
            self.flags
        }
    }

    pub(super) fn on(&self, host: Host) -> Self {
        Self {
            flags: self.flags_on(host),
            key: self.key.clone(),
        }
    }

    pub(super) fn resolve_on(&self, host: Host) -> Cow<'_, Self> {
        if self.flags & SECONDARY == 0 {
            Cow::Borrowed(self)
        } else {
            Cow::Owned(self.on(host))
        }
    }

    pub fn portable(&self, host: Host) -> String {
        let mut flags = self.flags;
        if flags & host.primary() != 0 {
            flags = (flags & !host.primary()) | SECONDARY;
        }
        let mut label = String::new();
        for (bit, prefix) in [
            (SECONDARY, "secondary-"),
            (PLATFORM, "cmd-"),
            (CONTROL, "ctrl-"),
            (ALT, "alt-"),
            (SHIFT, "shift-"),
        ] {
            if flags & bit != 0 {
                label.push_str(prefix);
            }
        }
        label.push_str(&self.key);
        label
    }

    /// Mac menus write modifiers as `⌃⌥⇧⌘` with nothing in between. Everywhere
    /// else they are words joined by a plus.
    pub fn display(&self, host: Host) -> String {
        let mac = host == Host::Mac;
        let flags = self.flags_on(host);
        let mut label = String::new();
        let modifiers = if mac {
            [(CONTROL, "⌃"), (ALT, "⌥"), (SHIFT, "⇧"), (PLATFORM, "⌘")]
        } else {
            [
                (PLATFORM, "Super+"),
                (CONTROL, "Ctrl+"),
                (ALT, "Alt+"),
                (SHIFT, "Shift+"),
            ]
        };
        for (bit, prefix) in modifiers {
            if flags & bit != 0 {
                label.push_str(prefix);
            }
        }
        let name = match self.key.as_str() {
            "left" => "←",
            "right" => "→",
            "up" => "↑",
            "down" => "↓",
            "enter" if mac => "↩",
            "backspace" if mac => "⌫",
            "delete" if mac => "⌦",
            "delete" => "Del",
            "escape" => "Esc",
            "insert" => "Ins",
            "pageup" => "PgUp",
            "pagedown" => "PgDn",
            key if key.is_ascii() => {
                label.push(key.as_bytes()[0].to_ascii_uppercase() as char);
                &key[1..]
            }
            key => {
                let mut chars = key.chars();
                if let Some(first) = chars.next() {
                    label.extend(first.to_uppercase());
                }
                chars.as_str()
            }
        };
        label.push_str(name);
        label
    }

    pub fn bare(&self, key: &str) -> bool {
        self.flags == 0 && self.key == key
    }

    pub(super) fn protected(&self, host: Host) -> Option<HostKey> {
        use HostKey::*;
        let primary = host.primary();
        let flags = self.flags;
        match self.key.as_str() {
            "tab" if flags == 0 => Some(NextFocus),
            "tab" if flags == SHIFT => Some(PreviousFocus),
            "f6" if flags == 0 => Some(NextRegion),
            "f6" if flags == SHIFT => Some(PreviousRegion),
            "escape" if flags == 0 => Some(Escape),
            "p" if flags == (primary | SHIFT) => Some(Palette),
            "i" if flags == primary => Some(Info),
            "r" if flags == (primary | ALT | SHIFT) => Some(ResetAppearance),
            "q" if flags == primary => Some(Quit),
            "w" if flags == primary => Some(CloseWindow),
            "q" | "w" if matches!(flags, CONTROL | PLATFORM) => Some(System),
            "m" | "h" if host == Host::Mac && flags == PLATFORM => Some(System),
            "f4" if host == Host::Other && flags == ALT => Some(System),
            _ => None,
        }
    }

    pub(super) fn local(&self, focus: Focus) -> bool {
        let plain = self.flags & !SHIFT == 0;
        match focus {
            Focus::Composing | Focus::Modal => true,
            Focus::Button | Focus::InputList if matches!(self.key.as_str(), "enter" | "space") => {
                true
            }
            Focus::Timeline => {
                plain && matches!(self.key.as_str(), "left" | "right" | "home" | "end")
            }
            Focus::Volume => plain && matches!(self.key.as_str(), "left" | "right" | "up" | "down"),
            Focus::InputList => plain && matches!(self.key.as_str(), "left" | "right"),
            _ => false,
        }
    }

    pub(super) fn permits(&self, cmd: Command, focus: Focus, host: Host) -> bool {
        const TEXT_KEYS: &[&str] = &[
            "a",
            "c",
            "v",
            "x",
            "y",
            "z",
            "backspace",
            "delete",
            "left",
            "right",
            "up",
            "down",
            "home",
            "end",
            "insert",
        ];
        let workspace = matches!(cmd.scope(), Scope::Workspace | Scope::Global);
        match focus {
            Focus::Text => {
                workspace
                    && self.flags & ALT == 0
                    && (self.flags & host.primary() != 0 && !TEXT_KEYS.contains(&self.key.as_str())
                        || self.flags & !SHIFT == 0
                            && self
                                .key
                                .strip_prefix('f')
                                .and_then(|v| v.parse::<u8>().ok())
                                .is_some_and(|n| (1..=12).contains(&n)))
            }
            // A gallery takes focus as soon as it opens. Match the two
            // reversible commands, never a literal key that might be rebound.
            Focus::Workspace => {
                workspace
                    || cmd.scope() == Scope::OutsideText
                    || matches!(cmd, Command::ToggleFilmstrip | Command::PhotoGallery)
            }
            Focus::InputList => workspace || matches!(cmd, Command::OpenPrev | Command::OpenNext),
            Focus::Composing | Focus::Modal => false,
            _ => true,
        }
    }
}

#[test]
fn shortcut_import_rejects_line_separators_and_invisible_marks() {
    for control in ['\u{2028}', '\u{2029}', '\u{feff}', '\u{202e}'] {
        assert!(Chord::parse(&format!("ctrl-{control}x")).is_err());
    }
}

#[test]
fn a_focused_gallery_can_close_itself_without_enabling_photo_edits_or_player_keys() {
    use super::{Content, Edit, Keymap, Route};
    let mut map = Keymap::default();
    let key = |value| Chord::parse(value).unwrap();
    for (raw, command) in [
        ("g", Command::ToggleFilmstrip),
        ("shift-g", Command::PhotoGallery),
    ] {
        assert_eq!(
            map.resolve(Content::Image, Focus::Workspace, &key(raw)),
            Route::Command(command)
        );
        for focus in [Focus::Text, Focus::Modal, Focus::Composing] {
            assert_eq!(map.resolve(Content::Image, focus, &key(raw)), Route::Local);
        }
    }
    for (content, raw) in [
        (Content::Image, "delete"),
        (Content::Image, "1"),
        (Content::Image, "space"),
        (Content::Video, "space"),
        (Content::Video, "right"),
    ] {
        assert_eq!(
            map.resolve(content, Focus::Workspace, &key(raw)),
            Route::Local
        );
    }
    let edit = map
        .edit(Command::PhotoTrash, Content::Image, Edit::Replace("g"))
        .unwrap();
    map.confirm(edit).unwrap();
    assert_eq!(
        map.resolve(Content::Image, Focus::Content, &key("g")),
        Route::Command(Command::PhotoTrash)
    );
    assert_eq!(
        map.resolve(Content::Image, Focus::Workspace, &key("g")),
        Route::Local
    );
}
