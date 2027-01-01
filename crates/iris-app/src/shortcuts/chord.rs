//! Canonical physical keys. Keep the portable primary modifier until we know
//! which host is interpreting the binding, including for conflict previews.
use super::{Command, Error, catalog::Scope};
use iris_base::text::is_unsafe_line_char;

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

pub(super) const FAST_SLOTS: usize = 16 * 128;

const SINGLE_KEYS: &str = "abcdefghijklmnopqrstuvwxyz0123456789`-=[]\\;',./";
const NAMED_BLOB: &str = "spacetabenterescapebackspacedeleteinserthomeendpageuppagedownleftrightupdownf1f2f3f4f5f6f7f8f9f10f11f12";
const NAMED_OFFS: [u8; 28] = [
    0, 5, 8, 13, 19, 28, 34, 40, 44, 47, 53, 61, 65, 70, 72, 76, 78, 80, 82, 84, 86, 88, 90, 92,
    94, 97, 100, 103,
];

const K_SPACE: u8 = 47;
const K_TAB: u8 = 48;
const K_ENTER: u8 = 49;
const K_ESCAPE: u8 = 50;
const K_HOME: u8 = 54;
const K_END: u8 = 55;
const K_LEFT: u8 = 58;
const K_RIGHT: u8 = 59;
const K_UP: u8 = 60;
const K_DOWN: u8 = 61;
const K_F1: u8 = 62;

const TEXT_KEY_MASK: u128 = {
    let ids = [0u8, 2, 21, 23, 24, 25, 51, 52, 53, 54, 55, 58, 59, 60, 61];
    let (mut m, mut i) = (0u128, 0);
    while i < ids.len() {
        m |= 1u128 << ids[i];
        i += 1;
    }
    m
};

const SINGLE_BYTE_LUT: [(u8, u8); 128] = {
    const SHIFTED: &[u8] = b"~!@#$%^&*()_+{}|:\"<>?";
    const BASE: &[u8] = b"\x601234567890-=[]\\;',./";
    let (mut lut, mut i, mut d, mut p, mut s) = ([(u8::MAX, 0u8); 128], 0, 0, 0, 0);
    while i < 26 {
        lut[(b'a' + i) as usize] = (i, 0);
        lut[(b'A' + i) as usize] = (i, SHIFT);
        i += 1;
    }
    while d < 10 {
        lut[(b'0' + d) as usize] = (26 + d, 0);
        d += 1;
    }
    let punct = b"`-=[]\\;',./";
    while p < punct.len() {
        lut[punct[p] as usize] = ((36 + p) as u8, 0);
        p += 1;
    }
    while s < SHIFTED.len() {
        lut[SHIFTED[s] as usize] = (lut[BASE[s] as usize].0, SHIFT);
        s += 1;
    }
    lut
};

fn modifier_ci(name: &str) -> Option<u8> {
    [
        ("secondary", SECONDARY),
        ("cmd|command|platform|win|super|meta", PLATFORM),
        ("ctrl|control", CONTROL),
        ("alt|option", ALT),
        ("shift", SHIFT),
    ]
    .into_iter()
    .find_map(|(names, bit)| {
        names
            .split('|')
            .any(|m| name.eq_ignore_ascii_case(m))
            .then_some(bit)
    })
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum KeyName {
    Known(u8),
    Other(Box<str>),
}

impl KeyName {
    #[inline]
    fn as_str(&self) -> &str {
        match *self {
            Self::Known(id) if id < 47 => &SINGLE_KEYS[id as usize..id as usize + 1],
            Self::Known(id) => {
                let j = (id - 47) as usize;
                &NAMED_BLOB[NAMED_OFFS[j] as usize..NAMED_OFFS[j + 1] as usize]
            }
            Self::Other(ref s) => s,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Chord {
    flags: u8,
    key: KeyName,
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
                flags |= modifier_ci(part).ok_or(Error::Invalid)?;
            }
        }
        Self::normalize(key, flags)
    }

    #[inline]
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
        if key == " " {
            return Ok(Self {
                flags,
                key: KeyName::Known(K_SPACE),
            });
        }
        Self::normalize(key, flags)
    }

    #[inline]
    fn normalize(raw: &str, mut flags: u8) -> Result<Self, Error> {
        if let [b] = raw.as_bytes()
            && *b < 128
        {
            let (id, extra) = SINGLE_BYTE_LUT[*b as usize];
            return if id != u8::MAX {
                Ok(Self {
                    flags: flags | extra,
                    key: KeyName::Known(id),
                })
            } else {
                Err(Error::Invalid)
            };
        }
        if raw.is_empty()
            || raw.contains('-')
            || (if raw.is_ascii() {
                raw.bytes().any(|b| b <= b' ' || b == 0x7f)
            } else {
                raw.chars()
                    .any(|c| c.is_whitespace() || is_unsafe_line_char(c))
            })
        {
            return Err(Error::Invalid);
        }
        let mut stack = [0u8; 32];
        let owned;
        let lower = if !raw.bytes().any(|b| b.is_ascii_uppercase()) {
            raw
        } else if raw.len() <= stack.len() {
            stack[..raw.len()].copy_from_slice(raw.as_bytes());
            stack[..raw.len()].make_ascii_lowercase();
            std::str::from_utf8(&stack[..raw.len()]).map_err(|_| Error::Invalid)?
        } else {
            owned = raw.to_ascii_lowercase();
            owned.as_str()
        };
        let known = match lower {
            "space" => Some(K_SPACE),
            "tab" => Some(K_TAB),
            "backtab" => {
                flags |= SHIFT;
                Some(K_TAB)
            }
            "enter" | "return" => Some(K_ENTER),
            "escape" | "esc" => Some(K_ESCAPE),
            "backspace" => Some(51),
            "delete" | "del" => Some(52),
            "insert" | "ins" => Some(53),
            "home" => Some(K_HOME),
            "end" => Some(K_END),
            "pageup" | "pgup" => Some(56),
            "pagedown" | "pgdn" => Some(57),
            "left" | "arrowleft" => Some(K_LEFT),
            "right" | "arrowright" => Some(K_RIGHT),
            "up" | "arrowup" => Some(K_UP),
            "down" | "arrowdown" => Some(K_DOWN),
            s => s
                .strip_prefix('f')
                .filter(|n| !n.starts_with('0'))
                .and_then(|n| n.parse::<u8>().ok())
                .filter(|&n| (1..=12).contains(&n))
                .map(|n| K_F1 + n - 1),
        };
        if let Some(id) = known {
            return Ok(Self {
                flags,
                key: KeyName::Known(id),
            });
        }
        (!matches!(lower, "capslock" | "fn" | "function") && modifier_ci(lower).is_none())
            .then(|| Self {
                flags,
                key: KeyName::Other(lower.into()),
            })
            .ok_or(Error::Invalid)
    }

    #[inline]
    pub fn key(&self) -> &str {
        self.key.as_str()
    }

    #[inline]
    pub(super) fn flags_on(&self, host: Host) -> u8 {
        if self.flags & SECONDARY != 0 {
            (self.flags & !SECONDARY) | host.primary()
        } else {
            self.flags
        }
    }

    #[inline]
    pub(super) fn fast_slot(&self) -> Option<usize> {
        match self.key {
            KeyName::Known(id) => Some((((self.flags >> 1) as usize) << 7) | (id as usize)),
            KeyName::Other(_) => None,
        }
    }

    #[inline]
    pub(super) fn on(&self, host: Host) -> Self {
        Self {
            flags: self.flags_on(host),
            key: self.key.clone(),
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
        label.push_str(self.key());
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
        let name = match self.key() {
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
        self.flags == 0 && self.key() == key
    }

    #[inline]
    pub(super) fn protected(&self, host: Host) -> Option<HostKey> {
        use HostKey::*;
        let KeyName::Known(id) = self.key else {
            return None;
        };
        let primary = host.primary();
        let flags = self.flags;
        match id {
            K_TAB if flags == 0 => Some(NextFocus),
            K_TAB if flags == SHIFT => Some(PreviousFocus),
            67 if flags == 0 => Some(NextRegion),         // f6
            67 if flags == SHIFT => Some(PreviousRegion), // f6
            K_ESCAPE if flags == 0 => Some(Escape),
            15 if flags == (primary | SHIFT) => Some(Palette), // 'p'
            8 if flags == primary => Some(Info),               // 'i'
            17 if flags == (primary | ALT | SHIFT) => Some(ResetAppearance), // 'r'
            16 if flags == primary => Some(Quit),              // 'q'
            22 if flags == primary => Some(CloseWindow),       // 'w'
            16 | 22 if matches!(flags, CONTROL | PLATFORM) => Some(System),
            12 | 7 if host == Host::Mac && flags == PLATFORM => Some(System), // 'm' | 'h'
            65 if host == Host::Other && flags == ALT => Some(System),        // f4
            _ => None,
        }
    }

    #[inline]
    pub(super) fn local(&self, focus: Focus) -> bool {
        let plain = self.flags & !SHIFT == 0;
        match (focus, &self.key) {
            (Focus::Composing | Focus::Modal, _) => true,
            (Focus::Button | Focus::InputList, KeyName::Known(K_ENTER | K_SPACE)) => true,
            (Focus::Timeline, KeyName::Known(K_LEFT | K_RIGHT | K_HOME | K_END)) => plain,
            (Focus::Volume, KeyName::Known(K_LEFT | K_RIGHT | K_UP | K_DOWN)) => plain,
            (Focus::InputList, KeyName::Known(K_LEFT | K_RIGHT)) => plain,
            _ => false,
        }
    }

    #[inline]
    pub(super) fn permits(&self, cmd: Command, focus: Focus, host: Host) -> bool {
        let workspace = matches!(cmd.scope(), Scope::Workspace | Scope::Global);
        match focus {
            Focus::Text => {
                workspace
                    && self.flags & ALT == 0
                    && match self.key {
                        KeyName::Known(id) => {
                            (self.flags & host.primary() != 0
                                && (TEXT_KEY_MASK & (1u128 << id)) == 0)
                                || (self.flags & !SHIFT == 0 && (K_F1..=73).contains(&id))
                        }
                        KeyName::Other(_) => self.flags & host.primary() != 0,
                    }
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
