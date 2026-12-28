//! Customizable keyboard shortcut schemes, `!TextInput` typing safety firewall,
//! conflict detection, and per-action/preset/plugin key bindings (`keymap.json`).

mod catalog;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs_util;
use crate::text::{has_control_or_bidi, is_control_or_bidi};
use crate::write_guard::{WriteGuard, save_fail_closed_json};

pub(crate) const MAX_KEYMAP_JSON_BYTES: usize = 256 * 1024;

/// Maximum total bindings (primary + extras) allowed on a single action/preset/plugin target.
pub const MAX_BINDINGS_PER_ACTION: usize = 4;

pub use catalog::{
    ACTIONS, ActionCategory, ActionEntry, KeymapScheme, PHOTO_RATING_ACTIONS, actions, find_action,
};

/// Fixed application shortcuts shared by runtime registration and conflict detection.
pub const RESERVED_SHORTCUTS: [(&str, &str); 4] = [
    ("secondary-i", "toggle_info"),
    ("secondary-shift-p", "open_palette"),
    ("escape", "exit_fullscreen"),
    ("secondary-alt-shift-r", "reset_appearance"),
];

/// Fixed entries stay available even when the editable key is unbound.
pub fn fixed_binding(action_id: &str, is_macos: bool) -> Option<&'static str> {
    if is_macos && action_id == "quit" {
        return Some("cmd-q");
    }
    RESERVED_SHORTCUTS
        .iter()
        .find_map(|&(key, id)| (id == action_id).then_some(key))
}

/// Semantic owner of an existing conflicting shortcut binding.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ConflictTarget {
    Reserved(&'static str),
    Action(&'static str),
    Preset(String),
    Plugin(String),
}

/// The selected slot belongs to the recording, not to whichever row is focused later.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ShortcutRecordMode {
    /// Replace the given key, or the primary slot when no specific key was chosen.
    Replace(Option<String>),
    Add,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BindingSource {
    Fixed,
    Scheme,
    Primary,
    Extra,
}

/// One use of the proposed chord that would change if the edit were accepted.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AffectedBinding {
    pub target: ConflictTarget,
    pub source: BindingSource,
    /// A stored slot disappears entirely, as opposed to being shadowed in part.
    pub removed: bool,
    pub inactive: bool,
    pub lost_scope: u8,
    pub retained_scope: u8,
    pub other_keys: Vec<String>,
}

/// The exact edit shown to the user. Only Keymap can issue or apply it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ShortcutConflict {
    target_id: String,
    mode: ShortcutRecordMode,
    key: String,
    is_macos: bool,
    original_keys: Vec<(String, u8)>,
    affected: Vec<AffectedBinding>,
}

impl ShortcutConflict {
    pub fn target_id(&self) -> &str {
        &self.target_id
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn display(&self) -> String {
        format_keystroke_display(&self.key, self.is_macos)
    }

    pub fn affected(&self) -> &[AffectedBinding] {
        &self.affected
    }

    pub fn can_override(&self) -> bool {
        self.affected
            .iter()
            .all(|item| item.source != BindingSource::Fixed)
    }
}

#[must_use]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindingResult {
    Applied,
    Conflict(ShortcutConflict),
    Rejected,
    SaveFailed,
}

/// Structured error returned when validating or applying an imported `keymap.json` payload.
#[derive(Debug)]
pub enum KeymapImportError {
    TooLarge,
    InvalidJson(String),
    WriteBlocked,
    Io(std::io::Error),
}

impl std::fmt::Display for KeymapImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => f.write_str("keymap JSON exceeds 256 KiB limit"),
            Self::InvalidJson(detail) => write!(f, "invalid keymap JSON: {detail}"),
            Self::WriteBlocked => f.write_str("keymap.json is write-blocked"),
            Self::Io(err) => write!(f, "failed to save keymap.json: {err}"),
        }
    }
}

impl std::error::Error for KeymapImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

/// Returns the user keymap JSON path (`IRIS_KEYMAP` override or `<data_dir>/keymap.json`).
pub fn keymap_path() -> Option<PathBuf> {
    crate::profile_restore::PortableProfileFile::Keymap.path()
}

fn split_keystroke_parts(spec: &str) -> Option<(Option<&str>, &str)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "-" {
        return Some((None, "-"));
    }
    if let Some(prefix) = trimmed.strip_suffix("--") {
        return Some((Some(prefix), "-"));
    }
    if let Some((prefix, key)) = trimmed.rsplit_once('-') {
        return (!key.is_empty()).then_some((Some(prefix), key));
    }
    Some((None, trimmed))
}

fn safe_while_typing(chord: &CanonicalChord<'_>, is_macos: bool) -> bool {
    if chord.alt {
        return false; // Option and AltGr can produce text, including dead keys.
    }
    let primary = if is_macos { chord.cmd } else { chord.ctrl };
    if primary {
        return !matches!(
            chord.key.as_ref(),
            "a" | "c"
                | "v"
                | "x"
                | "y"
                | "z"
                | "backspace"
                | "delete"
                | "left"
                | "right"
                | "up"
                | "down"
                | "home"
                | "end"
                | "insert"
        );
    }
    !chord.cmd
        && !chord.ctrl
        && chord
            .key
            .strip_prefix('f')
            .and_then(|n| n.parse::<u8>().ok())
            .is_some_and(|n| (1..=12).contains(&n))
}

/// Resolves a GPUI predicate while preserving text entry, navigation, and editing chords.
pub fn effective_gpui_context(declared_ctx: &str, keystroke: &str) -> Option<&'static str> {
    effective_gpui_context_for_os(declared_ctx, keystroke, cfg!(target_os = "macos"))
}

fn effective_gpui_context_for_os(
    declared_ctx: &str,
    keystroke: &str,
    is_macos: bool,
) -> Option<&'static str> {
    let chord = canonicalize_for_host(keystroke, is_macos)?;
    match declared_ctx.trim() {
        "Workspace" => {
            if safe_while_typing(&chord, is_macos) {
                Some("Workspace && !Modal")
            } else {
                Some("Workspace && !TextInput && !Modal")
            }
        }
        "Workspace && !TextInput" | "Workspace && !TextInput && !Modal" => {
            Some("Workspace && !TextInput && !Modal")
        }
        "Viewport" => Some("Viewport"),
        "Viewport && media == video" => Some("Viewport && media == video"),
        "Viewport && media == image" => Some("Viewport && media == image"),
        "Viewport && media == audio" => Some("Viewport && media == audio"),
        _ => None,
    }
}

/// Converts a GPUI key-down to a portable shortcut, recording the native primary modifier
/// as `secondary` and preserving the other physical modifiers.
pub fn normalize_gpui_keystroke(
    key: &str,
    modifiers_cmd: bool,
    modifiers_ctrl: bool,
    modifiers_alt: bool,
    modifiers_shift: bool,
) -> Option<String> {
    normalize_gpui_keystroke_for_os(
        key,
        modifiers_cmd,
        modifiers_ctrl,
        modifiers_alt,
        modifiers_shift,
        cfg!(target_os = "macos"),
    )
}

/// Host-OS parameterized variant of [`normalize_gpui_keystroke`].
pub fn normalize_gpui_keystroke_for_os(
    key: &str,
    modifiers_cmd: bool,
    modifiers_ctrl: bool,
    modifiers_alt: bool,
    modifiers_shift: bool,
    is_macos: bool,
) -> Option<String> {
    let key = if key == " " { "space" } else { key };
    let flags = ModFlags {
        secondary: if is_macos {
            modifiers_cmd
        } else {
            modifiers_ctrl
        },
        cmd: modifiers_cmd && !is_macos,
        ctrl: modifiers_ctrl && is_macos,
        alt: modifiers_alt,
        shift: modifiers_shift,
    };
    Some(portable_binding(normalize_chord(flags, key)?))
}

#[derive(Default)]
struct ModFlags {
    cmd: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
    secondary: bool,
}

impl ModFlags {
    fn parse(mods: Option<&str>) -> Option<Self> {
        let mut flags = ModFlags::default();
        if let Some(prefix) = mods {
            for m in prefix.split('-') {
                flags.add(m)?;
            }
        }
        Some(flags)
    }

    fn add(&mut self, m: &str) -> Option<()> {
        if m.eq_ignore_ascii_case("secondary") {
            self.secondary = true;
        } else if m.eq_ignore_ascii_case("cmd")
            || m.eq_ignore_ascii_case("command")
            || m.eq_ignore_ascii_case("platform")
            || m.eq_ignore_ascii_case("super")
            || m.eq_ignore_ascii_case("meta")
            || m.eq_ignore_ascii_case("win")
        {
            self.cmd = true;
        } else if m.eq_ignore_ascii_case("ctrl") || m.eq_ignore_ascii_case("control") {
            self.ctrl = true;
        } else if m.eq_ignore_ascii_case("alt") || m.eq_ignore_ascii_case("option") {
            self.alt = true;
        } else if m.eq_ignore_ascii_case("shift") {
            self.shift = true;
        } else {
            return None;
        }
        Some(())
    }
}

// Return aliases without allocating. Key release compares names directly
// while stored bindings use lowercase ASCII.
fn key_name(raw: &str) -> Option<&str> {
    if raw.is_empty()
        || (raw.as_bytes().contains(&b'-') && raw != "-")
        || raw
            .chars()
            .any(|c| c.is_whitespace() || is_control_or_bidi(c))
    {
        return None;
    }
    if raw.len() > 1 {
        if ModFlags::default().add(raw).is_some()
            || ["capslock", "fn", "function"]
                .iter()
                .any(|token| raw.eq_ignore_ascii_case(token))
        {
            return None;
        }
        for (alias, key) in [
            ("esc", "escape"),
            ("return", "enter"),
            ("pgup", "pageup"),
            ("pgdn", "pagedown"),
            ("del", "delete"),
            ("ins", "insert"),
            ("arrowleft", "left"),
            ("arrowright", "right"),
            ("arrowup", "up"),
            ("arrowdown", "down"),
        ] {
            if raw.eq_ignore_ascii_case(alias) {
                return Some(key);
            }
        }
    }
    Some(raw)
}

fn parse_normalized_chord(spec: &str) -> Option<(ModFlags, Cow<'_, str>)> {
    let (mods, raw_key) = split_keystroke_parts(spec)?;
    normalize_chord(ModFlags::parse(mods)?, raw_key)
}

fn normalize_chord(mut flags: ModFlags, raw_key: &str) -> Option<(ModFlags, Cow<'_, str>)> {
    let key = key_name(raw_key)?;
    let mut key = Cow::Borrowed(key);
    if key.bytes().any(|c| c.is_ascii_uppercase()) {
        key.to_mut().make_ascii_lowercase();
    }
    flags.shift |= raw_key.len() == 1 && raw_key.as_bytes()[0].is_ascii_uppercase();
    if flags.secondary || flags.cmd || flags.ctrl || flags.alt {
        // Modified glyph aliases carry an implicit Shift: Ctrl+? is Ctrl+Shift+/.
        if let Some(base) = punctuation_equivalent(&key, SHIFTED_KEYS, UNSHIFTED_KEYS) {
            key = Cow::Borrowed(base);
            flags.shift = true;
        }
    } else if flags.shift {
        // Bare symbols keep their glyph spelling (e.g. the default + binding).
        if let Some(glyph) = punctuation_equivalent(&key, UNSHIFTED_KEYS, SHIFTED_KEYS) {
            key = Cow::Borrowed(glyph);
            flags.shift = false;
        } else if key.len() == 1 && SHIFTED_KEYS.contains(key.as_ref()) {
            flags.shift = false;
        }
    }
    Some((flags, key))
}

/// Normalizes spelling and rejects malformed chords for storage and conflict checks.
pub fn canonical_binding(spec: &str) -> Option<String> {
    Some(portable_binding(parse_normalized_chord(spec)?))
}

#[inline]
fn portable_binding((flags, key): (ModFlags, Cow<'_, str>)) -> String {
    prefixed(
        &[
            (flags.secondary, "secondary-"),
            (flags.cmd, "cmd-"),
            (flags.ctrl, "ctrl-"),
            (flags.alt, "alt-"),
            (flags.shift, "shift-"),
        ],
        key,
    )
}

#[inline]
fn prefixed(modifiers: &[(bool, &str)], key: Cow<'_, str>) -> String {
    let len: usize = modifiers.iter().filter(|m| m.0).map(|m| m.1.len()).sum();
    if len == 0 {
        return key.into_owned();
    }
    let mut out = String::with_capacity(len + key.len());
    for &(on, prefix) in modifiers {
        if on {
            out.push_str(prefix);
        }
    }
    out.push_str(&key);
    out
}

const UNSHIFTED_KEYS: &str = "`1234567890-=[]\\;',./";
const SHIFTED_KEYS: &str = "~!@#$%^&*()_+{}|:\"<>?";

fn punctuation_equivalent(key: &str, from: &str, to: &'static str) -> Option<&'static str> {
    if key.len() != 1 {
        return None;
    }
    let i = from.find(key)?;
    to.get(i..i + 1)
}

/// Physical key and required modifiers for hold-to-boost and photo peek.
/// GPUI may report the shifted glyph on press and the base key on release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldKey {
    pub key: String,
    shift: bool,
    control: bool,
    alt: bool,
    platform: bool,
}

impl HeldKey {
    pub fn bare(key: impl Into<String>) -> Self {
        Self::from_parts(key, false, false, false, false)
    }

    pub fn from_parts(
        key: impl Into<String>,
        shift: bool,
        control: bool,
        alt: bool,
        platform: bool,
    ) -> Self {
        let key = key.into();
        let shift = shift
            || punctuation_equivalent(&key, SHIFTED_KEYS, UNSHIFTED_KEYS).is_some()
            || (key.chars().count() == 1 && key.chars().any(char::is_uppercase));
        Self {
            key,
            shift,
            control,
            alt,
            platform,
        }
    }

    pub const fn has_modifiers(&self) -> bool {
        self.shift || self.control || self.alt || self.platform
    }

    pub fn matches_key_up(&self, raw: &str) -> bool {
        fn base(key: &str) -> Option<&str> {
            if key == " " {
                return Some("space");
            }
            punctuation_equivalent(key, SHIFTED_KEYS, UNSHIFTED_KEYS).or_else(|| key_name(key))
        }
        if self.key == raw
            || base(&self.key)
                .zip(base(raw))
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            return true;
        }
        let mut m = ModFlags::default();
        m.add(raw).is_some()
            && (self.shift && m.shift
                || self.control && (m.ctrl || m.secondary)
                || self.alt && m.alt
                || self.platform && m.cmd)
    }

    pub const fn matches_modifiers_released(
        &self,
        shift: bool,
        control: bool,
        alt: bool,
        platform: bool,
    ) -> bool {
        (self.shift && !shift)
            || (self.control && !control)
            || (self.alt && !alt)
            || (self.platform && !platform)
    }
}

/// Converts a portable shortcut into GPUI's keybinding spelling. GPUI reports the
/// shifted glyph and clears Shift for these keys, even with other modifiers held.
pub fn gpui_binding(spec: &str) -> Option<String> {
    let (mut flags, mut key) = parse_normalized_chord(spec)?;
    if flags.shift
        && let Some(glyph) = punctuation_equivalent(&key, UNSHIFTED_KEYS, SHIFTED_KEYS)
    {
        flags.shift = false;
        key = Cow::Borrowed(glyph);
    }
    Some(portable_binding((flags, key)))
}

/// Returns the canonical bare key name when `spec` is an unmodified single key
/// (no Cmd/Ctrl/Alt/Shift modifiers and not a shifted punctuation glyph).
pub fn unmodified_single_key(spec: &str) -> Option<String> {
    unmodified_single_key_for_os(spec, cfg!(target_os = "macos"))
}

fn unmodified_single_key_for_os(spec: &str, is_macos: bool) -> Option<String> {
    let chord = canonicalize_for_host(spec, is_macos)?;
    if chord.cmd || chord.ctrl || chord.alt || chord.shift {
        return None;
    }
    if chord.key.len() == 1 && SHIFTED_KEYS.contains(chord.key.as_ref()) {
        return None;
    }
    Some(chord.key.into_owned())
}

/// Whether a chord is owned by an invariant application shortcut on this platform.
pub fn reserved_shortcut(keystroke: &str) -> Option<&'static str> {
    reserved_for_os(keystroke, cfg!(target_os = "macos"))
}

/// Whether a chord is an OS window/application lifecycle shortcut (`Cmd+Q/W/M/H` on macOS,
/// `Alt+F4` on Windows) that must pass through instead of being captured by the shortcut recorder.
pub fn os_reserved_window_shortcut(keystroke: &str, is_macos: bool) -> Option<&'static str> {
    let chord = canonicalize_for_host(keystroke, is_macos)?;
    os_reserved_for_chord(&chord, is_macos)
}

fn os_reserved_for_chord(chord: &CanonicalChord<'_>, is_macos: bool) -> Option<&'static str> {
    if is_macos {
        if chord.cmd && !chord.ctrl && !chord.alt && !chord.shift {
            return match chord.key.as_ref() {
                "q" => Some("os_quit"),
                "w" => Some("os_close_window"),
                "m" => Some("os_minimize"),
                "h" => Some("os_hide"),
                _ => None,
            };
        }
    } else if chord.alt && !chord.cmd && !chord.ctrl && !chord.shift && chord.key == "f4" {
        return Some("os_close_window");
    }
    None
}

// Keep assignments made on another platform in the file. On this platform
// they must neither intercept a system key nor hide the system action's hint.
fn active_chord(target: &str, chord: &CanonicalChord<'_>, is_macos: bool) -> bool {
    reserved_for_chord(chord, is_macos).is_none()
        && match os_reserved_for_chord(chord, is_macos) {
            Some("os_quit") => target == "quit",
            Some(_) => false,
            None => true,
        }
}

fn reserved_for_chord(needle: &CanonicalChord<'_>, is_macos: bool) -> Option<&'static str> {
    RESERVED_SHORTCUTS.iter().find_map(|&(key, id)| {
        (canonicalize_for_host(key, is_macos).as_ref() == Some(needle)).then_some(id)
    })
}

pub fn reserved_for_os(keystroke: &str, is_macos: bool) -> Option<&'static str> {
    let needle = canonicalize_for_host(keystroke, is_macos)?;
    reserved_for_chord(&needle, is_macos)
}

/// Formats a GPUI keystroke string for UI badges and menus.
pub fn format_keystroke_display(spec: &str, is_macos: bool) -> String {
    let Some(chord) = canonicalize_for_host(spec, is_macos) else {
        return String::new();
    };
    let key = chord.key.as_ref();
    let label = |mac, win| if is_macos { mac } else { win };
    let shown = match key {
        "space" => "Space",
        "left" => "←",
        "right" => "→",
        "up" => "↑",
        "down" => "↓",
        "enter" => label("↩", "Enter"),
        "escape" => "Esc",
        "backspace" => label("⌫", "Backspace"),
        "delete" => label("⌦", "Del"),
        "insert" => "Ins",
        "tab" => "Tab",
        "pageup" => "PgUp",
        "pagedown" => "PgDn",
        "home" => "Home",
        "end" => "End",
        other => other,
    };
    let mut out = prefixed(
        &[
            (chord.ctrl, label("⌃", "Ctrl+")),
            (chord.alt, label("⌥", "Alt+")),
            (chord.shift, label("⇧", "Shift+")),
            (chord.cmd, label("⌘", "Win+")),
        ],
        Cow::Borrowed(shown),
    );
    if key.len() == 1
        || key
            .strip_prefix('f')
            .and_then(|n| n.parse::<u8>().ok())
            .is_some_and(|n| (1..=24).contains(&n))
    {
        let start = out.len() - shown.len();
        out[start..].make_ascii_uppercase();
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CanonicalChord<'a> {
    cmd: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
    key: Cow<'a, str>,
}

fn canonicalize_for_host<'a>(spec: &'a str, is_macos: bool) -> Option<CanonicalChord<'a>> {
    let (flags, key) = parse_normalized_chord(spec)?;
    Some(CanonicalChord {
        cmd: flags.cmd || (flags.secondary && is_macos),
        ctrl: flags.ctrl || (flags.secondary && !is_macos),
        alt: flags.alt,
        shift: flags.shift,
        key,
    })
}

/// Surface bits shared by action scopes, shortcut resolution and live hints.
pub const SCOPE_VIDEO: u8 = 1;
pub const SCOPE_AUDIO: u8 = 2;
pub const SCOPE_IMAGE: u8 = 4;
pub const SCOPE_DOCUMENT: u8 = 8;
pub const SCOPE_IDLE: u8 = 16;
pub const SCOPE_ALL: u8 = SCOPE_VIDEO | SCOPE_AUDIO | SCOPE_IMAGE | SCOPE_DOCUMENT | SCOPE_IDLE;

pub(super) fn scope_mask_for_context(ctx: &str) -> u8 {
    // Only positive viewport qualifiers restrict the media. In particular,
    // `!PhotoGallery` is a navigation guard on a workspace key.
    for term in ctx.split("&&").map(str::trim) {
        match term {
            "media == video" => return SCOPE_VIDEO,
            "media == audio" => return SCOPE_AUDIO,
            "media == image" => return SCOPE_IMAGE,
            "Document" => return SCOPE_DOCUMENT,
            _ => {}
        }
    }
    SCOPE_ALL
}

fn strictly_narrower(scope: u8, other: u8) -> bool {
    scope != other && scope & other == scope
}

fn preset_target(id: &str) -> Option<&str> {
    id.strip_prefix("preset:").filter(|id| !id.is_empty())
}

fn plugin_target(id: &str) -> Option<(&str, &str)> {
    let (plugin, command) = id.strip_prefix("plugin:")?.split_once(':')?;
    (!plugin.is_empty() && !command.is_empty()).then_some((plugin, command))
}

// Unknown overrides survive a round trip, but only bindings that the UI
// can register may displace a default or participate in reassignment.
fn override_scope(id: &str) -> Option<u8> {
    if has_control_or_bidi(id) {
        return None;
    }
    if let Some(action) = find_action(id) {
        return Some(action.scope_mask());
    }
    (preset_target(id).is_some() || plugin_target(id).is_some()).then_some(SCOPE_ALL)
}

/// Pre-validated keymap payload returned by [`Keymap::validate_import_json`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ValidatedKeymap {
    pub scheme: KeymapScheme,
    pub overrides: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_bindings: BTreeMap<String, Vec<String>>,
}

impl ValidatedKeymap {
    fn encode(&self) -> io::Result<String> {
        let json = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        if json.len() > MAX_KEYMAP_JSON_BYTES {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(json)
    }

    /// Returns the number of distinct customized target IDs across primary and extra bindings.
    pub fn custom_target_count(&self) -> usize {
        distinct_custom_target_count(&self.overrides, &self.extra_bindings)
    }
}

fn distinct_custom_target_count(
    overrides: &BTreeMap<String, String>,
    extra_bindings: &BTreeMap<String, Vec<String>>,
) -> usize {
    overrides.len()
        + extra_bindings
            .keys()
            .filter(|id| !overrides.contains_key(*id))
            .count()
}

fn has_no_scheme_default(target: &str) -> bool {
    find_action(target).is_none_or(|entry| {
        KeymapScheme::ALL
            .iter()
            .all(|&s| entry.key_for_scheme(s).is_empty())
    })
}

fn push_unique_host_key<'a, T: AsRef<str>>(
    out: &mut Vec<T>,
    spec: &'a str,
    is_macos: bool,
    convert: impl FnOnce(&'a str) -> T,
) {
    if out.len() >= MAX_BINDINGS_PER_ACTION || spec.is_empty() {
        return;
    }
    let Some(chord) = canonicalize_for_host(spec, is_macos) else {
        return;
    };
    if !out
        .iter()
        .any(|existing| canonicalize_for_host(existing.as_ref(), is_macos).as_ref() == Some(&chord))
    {
        out.push(convert(spec));
    }
}

fn set_empty_primary(overrides: &mut BTreeMap<String, String>, target: &str) {
    if has_no_scheme_default(target) {
        overrides.remove(target);
    } else {
        overrides.insert(target.to_string(), String::new());
    }
}

fn strip_matching_extra(
    extra_bindings: &mut BTreeMap<String, Vec<String>>,
    target: &str,
    needle: &CanonicalChord<'_>,
    is_macos: bool,
) -> bool {
    let Some(list) = extra_bindings.get_mut(target) else {
        return false;
    };
    let before = list.len();
    list.retain(|spec| canonicalize_for_host(spec, is_macos).as_ref() != Some(needle));
    let removed = list.len() != before;
    if list.is_empty() {
        extra_bindings.remove(target);
    }
    removed
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedKeymap {
    scheme: KeymapScheme,
    overrides: BTreeMap<String, String>,
    #[serde(default)]
    extra_bindings: BTreeMap<String, Vec<String>>,
}

impl PersistedKeymap {
    fn decode(text: &str) -> io::Result<Self> {
        crate::bounded_json::decode(text.as_bytes(), MAX_KEYMAP_JSON_BYTES)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    /// Disk and clipboard input share one normalization policy. An empty
    /// binding disables a built-in default but has no meaning for plugins.
    fn into_bindings(self) -> ValidatedKeymap {
        let mut overrides = BTreeMap::new();
        for (id, spec) in self.overrides {
            let id = id.trim();
            if id.is_empty() || has_control_or_bidi(id) {
                continue;
            }
            let spec = spec.trim();
            if spec.is_empty() {
                if find_action(id).is_some() {
                    overrides.insert(id.to_owned(), String::new());
                }
            } else if let Some(spec) = canonical_binding(spec)
                && reserved_shortcut(&spec).is_none()
            {
                overrides.insert(id.to_owned(), spec);
            }
        }

        let is_macos = cfg!(target_os = "macos");
        let mut extra_bindings = BTreeMap::new();
        for (raw_id, raw_specs) in self.extra_bindings {
            let id = raw_id.trim();
            if id.is_empty() || has_control_or_bidi(id) {
                continue;
            }
            // A scheme can temporarily supply the same chord as an extra, or
            // no chord at all. Only explicit primaries participate in persisted
            // deduplication. Resolve scheme defaults in effective_keys_for_os.
            let primary_spec = overrides.get(id).map(String::as_str);
            let known = override_scope(id).is_some();
            let promote = match primary_spec {
                Some(spec) => spec.is_empty(),
                None => known && has_no_scheme_default(id),
            };
            let max_extras = if known || primary_spec.is_some() {
                MAX_BINDINGS_PER_ACTION - 1
            } else {
                MAX_BINDINGS_PER_ACTION
            };

            let mut promoted: Option<String> = None;
            let mut cleaned: Vec<String> = Vec::new();
            for raw_spec in raw_specs {
                if cleaned.len() == max_extras {
                    break;
                }
                let trimmed = raw_spec.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Some(spec) = canonical_binding(trimmed) else {
                    continue;
                };
                if reserved_shortcut(&spec).is_some() {
                    continue;
                }
                let Some(chord) = canonicalize_for_host(&spec, is_macos) else {
                    continue;
                };
                if primary_spec
                    .into_iter()
                    .chain(promoted.as_deref())
                    .chain(cleaned.iter().map(String::as_str))
                    .any(|existing| {
                        canonicalize_for_host(existing, is_macos).as_ref() == Some(&chord)
                    })
                {
                    continue;
                }
                if promote && promoted.is_none() {
                    promoted = Some(spec);
                } else {
                    cleaned.push(spec);
                }
            }
            if let Some(first) = promoted {
                overrides.insert(id.to_owned(), first);
            }
            if !cleaned.is_empty() {
                extra_bindings.insert(id.to_owned(), cleaned);
            }
        }

        ValidatedKeymap {
            scheme: self.scheme,
            overrides,
            extra_bindings,
        }
    }
}

/// Manages active shortcut scheme and user key overrides (including secondary
/// multi-bindings) for core actions, workspace presets (`"preset:<id>"`),
/// and plugin commands (`"plugin:<plugin_id>:<cmd_id>"`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keymap {
    pub scheme: KeymapScheme,
    pub overrides: BTreeMap<String, String>,
    pub extra_bindings: BTreeMap<String, Vec<String>>,
    backing_path: Option<PathBuf>,
    write_guard: WriteGuard,
}

impl Keymap {
    pub fn load() -> Self {
        keymap_path()
            .map(|p| Self::load_from(&p))
            .unwrap_or_else(|| Self {
                write_guard: WriteGuard::load_error(),
                ..Self::default()
            })
    }

    pub fn load_from(path: &Path) -> Self {
        if crate::profile_restore::is_restore_pending(path) {
            return Self {
                backing_path: Some(path.to_path_buf()),
                write_guard: WriteGuard::restore_conflict(),
                ..Self::default()
            };
        }
        let mut km = Self {
            backing_path: Some(path.to_path_buf()),
            ..Self::default()
        };
        match fs_util::read_regular_file_bounded(path, MAX_KEYMAP_JSON_BYTES) {
            Ok(Some(bytes)) => {
                match crate::bounded_json::decode::<PersistedKeymap>(&bytes, MAX_KEYMAP_JSON_BYTES)
                {
                    Ok(parsed) => {
                        let validated = parsed.into_bindings();
                        km.scheme = validated.scheme;
                        km.overrides = validated.overrides;
                        km.extra_bindings = validated.extra_bindings;
                    }
                    Err(e) => {
                        log::warn!(
                            "parsing keymap from {} failed ({e}); keeping file intact and blocking writes",
                            path.display()
                        );
                        km.write_guard.mark_load_error();
                    }
                }
            }
            Ok(None) => {}
            Err(e) => {
                log::warn!(
                    "reading keymap from {} failed ({e}); keeping file intact and blocking writes",
                    path.display()
                );
                km.write_guard.mark_load_error();
            }
        }
        km
    }

    /// Validates raw persisted `keymap.json` bytes using the canonical bounded JSON schema.
    pub(crate) fn validate_persisted_bytes(bytes: &[u8]) -> Result<(), String> {
        crate::bounded_json::decode::<PersistedKeymap>(bytes, MAX_KEYMAP_JSON_BYTES)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub fn is_write_blocked(&self) -> bool {
        self.write_guard.is_blocked()
    }

    /// Protect a disk file after an incomplete backup rollback.
    pub fn block_writes(&mut self) {
        self.write_guard.mark_restore_conflict();
    }

    pub fn has_restore_conflict(&self) -> bool {
        self.write_guard.has_restore_conflict()
    }

    /// Only stores loaded from disk have a destination. A default keymap is in-memory.
    pub fn persistence_path(&self) -> Option<PathBuf> {
        self.backing_path.clone()
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        save_fail_closed_json(
            path,
            &self.write_guard,
            "keymap.json",
            MAX_KEYMAP_JSON_BYTES,
            |existing| Ok((self.to_persisted_json(existing)?, ())),
        )
    }

    pub fn set_scheme(&mut self, scheme: KeymapScheme) -> bool {
        self.scheme == scheme
            || self
                .commit(scheme, self.overrides.clone(), self.extra_bindings.clone())
                .is_ok()
    }

    pub fn has_overrides(&self) -> bool {
        !self.overrides.is_empty() || !self.extra_bindings.is_empty()
    }

    pub fn custom_target_count(&self) -> usize {
        distinct_custom_target_count(&self.overrides, &self.extra_bindings)
    }

    /// Only dynamic assignments require a live plugin or preset lookup.
    pub fn dynamic_targets(&self) -> impl Iterator<Item = &str> {
        self.overrides
            .keys()
            .chain(
                self.extra_bindings
                    .keys()
                    .filter(move |id| !self.overrides.contains_key(*id)),
            )
            .map(String::as_str)
            .filter(|id| plugin_target(id).is_some() || preset_target(id).is_some())
    }

    /// Resolve dynamic claims only while their command or preset is available.
    /// A filtered dispatch map is transient and has no persistence destination.
    pub fn for_available_targets(&self, available: impl Fn(&str) -> bool) -> Cow<'_, Self> {
        let mut result = Cow::Borrowed(self);
        for id in self.dynamic_targets() {
            if !available(id) {
                let map = result.to_mut();
                map.backing_path = None;
                map.overrides.remove(id);
                map.extra_bindings.remove(id);
            }
        }
        result
    }

    pub fn is_overridden(&self, target_id: &str) -> bool {
        self.overrides.contains_key(target_id) || self.extra_bindings.contains_key(target_id)
    }

    /// Returns all active canonical key bindings for `target_id` (`[primary, ...extras]`),
    /// omitting empty/reserved entries, deduplicated on the host OS, and capped at
    /// [`MAX_BINDINGS_PER_ACTION`].
    pub fn effective_keys(&self, target_id: &str) -> Vec<String> {
        self.effective_keys_in_scope(target_id, SCOPE_ALL)
    }

    /// Resolve both the primary and extra bindings for a live input surface.
    /// Editors and GPUI registration need the union across surfaces instead.
    pub fn effective_keys_in_scope(&self, target_id: &str, scope: u8) -> Vec<String> {
        self.effective_keys_for_os(target_id, scope, cfg!(target_os = "macos"))
    }

    fn effective_keys_for_os(&self, target_id: &str, scope: u8, is_macos: bool) -> Vec<String> {
        let mut keys = Vec::new();
        for spec in self.key_specs_in_scope(target_id, scope, is_macos) {
            push_unique_host_key(&mut keys, spec, is_macos, str::to_owned);
        }
        keys
    }

    fn key_specs_in_scope<'a>(
        &'a self,
        id: &'a str,
        scope: u8,
        is_macos: bool,
    ) -> impl Iterator<Item = &'a str> {
        self.key_specs(id)
            .filter(move |key| self.binding_scope_for_os(id, key, is_macos) & scope != 0)
    }

    fn key_specs<'a>(&'a self, id: &str) -> impl Iterator<Item = &'a str> + use<'a> {
        let primary = self
            .overrides
            .get(id)
            .map(String::as_str)
            .or_else(|| find_action(id).map(|entry| entry.key_for_scheme(self.scheme)));
        primary.into_iter().chain(
            self.extra_bindings
                .get(id)
                .into_iter()
                .flatten()
                .map(String::as_str),
        )
    }

    /// Returns the primary display key for `action_id` (first active binding, or `""`).
    pub fn effective_key(&self, action_id: &str) -> String {
        self.effective_key_in_scope(action_id, SCOPE_ALL)
    }

    /// The first editable binding active on the requested surface.
    pub fn effective_key_in_scope(&self, action_id: &str, scope: u8) -> String {
        self.key_specs_in_scope(action_id, scope, cfg!(target_os = "macos"))
            .next()
            .unwrap_or_default()
            .to_owned()
    }

    /// Fixed application entries remain available after unbinding an editable key.
    pub fn key_hint_string(&self, action_id: &str, scope: u8, is_macos: bool) -> Option<String> {
        self.format_hint(action_id, is_macos, |key| {
            self.binding_scope_for_os(action_id, key, is_macos) & scope != 0
        })
    }

    fn format_hint(
        &self,
        action_id: &str,
        is_macos: bool,
        active: impl Fn(&str) -> bool,
    ) -> Option<String> {
        self.key_specs(action_id)
            .find(|key| active(key))
            .or_else(|| fixed_binding(action_id, is_macos))
            .map(|key| format_keystroke_display(key, is_macos))
    }

    fn primary_key_raw(&self, target_id: &str, is_macos: bool) -> &str {
        if let Some(custom) = self.overrides.get(target_id) {
            return custom;
        }
        let Some(entry) = find_action(target_id) else {
            return "";
        };
        let default = entry.key_for_scheme(self.scheme);
        if self.binding_scope_for_os(target_id, default, is_macos) == 0 {
            return "";
        }
        default
    }

    fn custom_specs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.overrides
            .iter()
            .chain(
                self.extra_bindings
                    .iter()
                    .flat_map(|(id, keys)| keys.iter().map(move |key| (id, key))),
            )
            .map(|(id, key)| (id.as_str(), key.as_str()))
    }

    fn custom_claims<'a>(
        &'a self,
        owner: &str,
        chord: &CanonicalChord<'_>,
        is_macos: bool,
    ) -> impl Iterator<Item = (&'a str, u8)> {
        self.custom_specs()
            .filter(move |(id, key)| {
                *id != owner
                    && canonicalize_for_host(key, is_macos).as_ref() == Some(chord)
                    && active_chord(id, chord, is_macos)
            })
            .filter_map(|(id, _)| Some((id, override_scope(id)?)))
    }

    fn binding_source(
        &self,
        id: &str,
        chord: &CanonicalChord<'_>,
        is_macos: bool,
    ) -> Option<BindingSource> {
        let matches = |spec: &str| canonicalize_for_host(spec, is_macos).as_ref() == Some(chord);
        if self.overrides.get(id).is_some_and(|key| matches(key)) {
            Some(BindingSource::Primary)
        } else if self
            .extra_bindings
            .get(id)
            .is_some_and(|keys| keys.iter().any(|key| matches(key)))
        {
            Some(BindingSource::Extra)
        } else if !self.overrides.contains_key(id)
            && find_action(id).is_some_and(|entry| matches(entry.key_for_scheme(self.scheme)))
        {
            Some(BindingSource::Scheme)
        } else {
            None
        }
    }

    fn chord_scope(
        &self,
        id: &str,
        chord: &CanonicalChord<'_>,
        source: BindingSource,
        is_macos: bool,
    ) -> u8 {
        remaining_scope(id, source, self.custom_claims(id, chord, is_macos))
    }

    fn active_binding<'a>(
        &self,
        id: &str,
        key: &'a str,
        is_macos: bool,
    ) -> Option<(CanonicalChord<'a>, BindingSource)> {
        let chord = canonicalize_for_host(key, is_macos)?;
        if !active_chord(id, &chord, is_macos) {
            return None;
        }
        let source = self.binding_source(id, &chord, is_macos)?;
        Some((chord, source))
    }

    fn binding_scope_for_os(&self, id: &str, key: &str, is_macos: bool) -> u8 {
        self.active_binding(id, key, is_macos)
            .map_or(0, |(chord, source)| {
                self.chord_scope(id, &chord, source, is_macos)
            })
    }

    fn remove_key_from_target(
        &mut self,
        target: &str,
        needle: &CanonicalChord<'_>,
        is_macos: bool,
    ) -> bool {
        let mut changed = strip_matching_extra(&mut self.extra_bindings, target, needle, is_macos);
        let primary_matches = {
            let primary = self.primary_key_raw(target, is_macos);
            !primary.is_empty() && canonicalize_for_host(primary, is_macos).as_ref() == Some(needle)
        };
        if primary_matches {
            changed = true;
            let (promoted, should_remove_extra) = match self.extra_bindings.get_mut(target) {
                Some(list) => {
                    let first = (!list.is_empty()).then(|| list.remove(0));
                    (first, list.is_empty())
                }
                None => (None, false),
            };
            if should_remove_extra {
                self.extra_bindings.remove(target);
            }
            if let Some(first) = promoted {
                self.overrides.insert(target.to_string(), first);
            } else {
                set_empty_primary(&mut self.overrides, target);
            }
        }
        changed
    }

    fn apply_set_primary(&mut self, target: &str, clean: String, is_macos: bool) {
        if clean.is_empty() {
            set_empty_primary(&mut self.overrides, target);
            self.extra_bindings.remove(target);
            return;
        }
        if let Some(needle) = canonicalize_for_host(&clean, is_macos) {
            strip_matching_extra(&mut self.extra_bindings, target, &needle, is_macos);
        }
        self.overrides.insert(target.to_string(), clean);
        if let Some(extras) = self.extra_bindings.get_mut(target) {
            extras.truncate(MAX_BINDINGS_PER_ACTION - 1);
            if extras.is_empty() {
                self.extra_bindings.remove(target);
            }
        }
    }

    // Resolve slots against the bindings visible before the edit. Clearing a
    // conflict on the candidate can reveal the target's scheme default, which
    // must not make an explicit add or replacement look like a duplicate.
    fn apply_add_binding(
        &mut self,
        before: &Self,
        target: &str,
        clean: String,
        is_macos: bool,
    ) -> Option<bool> {
        let needle = canonicalize_for_host(&clean, is_macos)?;
        let existing = before.effective_keys_for_os(target, SCOPE_ALL, is_macos);
        if existing
            .iter()
            .any(|spec| canonicalize_for_host(spec, is_macos).as_ref() == Some(&needle))
        {
            return Some(false);
        }
        // Reclaim an imported but fully contested slot without appending a
        // duplicate. The same confirmation still covers every other owner.
        if matches!(
            before.binding_source(target, &needle, is_macos),
            Some(BindingSource::Primary | BindingSource::Extra)
        ) {
            return Some(true);
        }
        if existing.len() >= MAX_BINDINGS_PER_ACTION {
            return None;
        }
        // A platform-reserved or fully shadowed primary is still a saved key.
        let has_primary = before
            .overrides
            .get(target)
            .is_some_and(|key| !key.is_empty());
        if existing.is_empty() && !has_primary {
            self.overrides.insert(target.to_string(), clean);
        } else {
            // When the scheme default overlaps an extra or is absent,
            // three visible chords can already occupy every secondary slot.
            // Make the first visible chord explicit before filling slot four.
            if self
                .extra_bindings
                .get(target)
                .is_some_and(|keys| keys.len() == MAX_BINDINGS_PER_ACTION - 1)
            {
                if has_primary {
                    return None;
                }
                let primary = existing.first()?.clone();
                if !strip_matching_extra(
                    &mut self.extra_bindings,
                    target,
                    &canonicalize_for_host(&primary, is_macos)?,
                    is_macos,
                ) {
                    return None;
                }
                self.overrides.insert(target.to_owned(), primary);
            }
            self.extra_bindings
                .entry(target.to_string())
                .or_default()
                .push(clean);
        }
        Some(true)
    }

    fn apply_replace_binding(
        &mut self,
        before: &Self,
        target: &str,
        old_key: &str,
        clean: String,
        is_macos: bool,
    ) -> bool {
        let Some(new_chord) = canonicalize_for_host(&clean, is_macos) else {
            return false;
        };
        let Some(old_chord) = canonicalize_for_host(old_key, is_macos) else {
            return false;
        };
        let primary = canonicalize_for_host(before.primary_key_raw(target, is_macos), is_macos);
        if primary.as_ref() == Some(&old_chord) {
            // A scheme default and an explicit extra can share one visible key.
            strip_matching_extra(&mut self.extra_bindings, target, &old_chord, is_macos);
            self.apply_set_primary(target, clean, is_macos);
            return true;
        }
        if let Some(extras) = self.extra_bindings.get_mut(target)
            && let Some(idx) = extras
                .iter()
                .position(|spec| canonicalize_for_host(spec, is_macos).as_ref() == Some(&old_chord))
        {
            let dup_other_extra = extras.iter().enumerate().any(|(j, spec)| {
                j != idx && canonicalize_for_host(spec, is_macos).as_ref() == Some(&new_chord)
            });
            if primary.as_ref() == Some(&new_chord) || dup_other_extra {
                extras.remove(idx);
                if extras.is_empty() {
                    self.extra_bindings.remove(target);
                }
            } else {
                extras[idx] = clean;
            }
            return true;
        }
        // A reset or a sibling edit can invalidate the recorded slot. Never
        // turn a stale replacement into an add or commit its cleared conflicts.
        false
    }

    /// The action catalog owns scope. A caller cannot narrow a workspace binding
    /// by claiming to record it in a particular viewport.
    pub fn record_binding(
        &mut self,
        target: &str,
        mode: &ShortcutRecordMode,
        key: &str,
        is_macos: bool,
        inactive: &BTreeSet<String>,
    ) -> BindingResult {
        let Some(key) = canonical_binding(key) else {
            return BindingResult::Rejected;
        };
        self.edit_binding(target, mode, &key, is_macos, inactive, None)
    }

    pub fn confirm_binding(
        &mut self,
        shown: &ShortcutConflict,
        inactive: &BTreeSet<String>,
    ) -> BindingResult {
        self.edit_binding(
            &shown.target_id,
            &shown.mode,
            &shown.key,
            shown.is_macos,
            inactive,
            Some(shown),
        )
    }

    fn edit_binding(
        &mut self,
        target: &str,
        mode: &ShortcutRecordMode,
        key: &str,
        is_macos: bool,
        inactive: &BTreeSet<String>,
        shown: Option<&ShortcutConflict>,
    ) -> BindingResult {
        let Some(scope) = override_scope(target) else {
            return BindingResult::Rejected;
        };
        let Some(needle) = canonicalize_for_host(key, is_macos) else {
            return BindingResult::Rejected;
        };
        if inactive.contains(target) {
            return BindingResult::Rejected;
        }
        let live = self.for_available_targets(|id| !inactive.contains(id));
        let original_keys: Vec<_> = live
            .effective_keys_for_os(target, SCOPE_ALL, is_macos)
            .into_iter()
            .map(|key| {
                let scope = live.binding_scope_for_os(target, &key, is_macos);
                (key, scope)
            })
            .collect();
        if shown.is_some_and(|previous| previous.original_keys != original_keys) {
            return BindingResult::Rejected;
        }
        let conflict = |affected| ShortcutConflict {
            target_id: target.to_owned(),
            mode: mode.clone(),
            key: key.to_owned(),
            is_macos,
            original_keys,
            affected,
        };
        if let Some(id) = reserved_for_chord(&needle, is_macos)
            .or_else(|| os_reserved_for_chord(&needle, is_macos))
        {
            return BindingResult::Conflict(conflict(vec![AffectedBinding {
                target: ConflictTarget::Reserved(id),
                source: BindingSource::Fixed,
                removed: false,
                inactive: false,
                lost_scope: 0,
                retained_scope: SCOPE_ALL,
                other_keys: Vec::new(),
            }]));
        }

        let mut next = self.clone();
        match mode {
            ShortcutRecordMode::Add => {
                match next.apply_add_binding(&live, target, key.to_owned(), is_macos) {
                    None => return BindingResult::Rejected,
                    Some(false) => return BindingResult::Applied,
                    Some(true) => {}
                }
            }
            ShortcutRecordMode::Replace(Some(old)) => {
                if !next.apply_replace_binding(&live, target, old, key.to_owned(), is_macos) {
                    return BindingResult::Rejected;
                }
            }
            ShortcutRecordMode::Replace(None) => {
                next.apply_set_primary(target, key.to_owned(), is_macos)
            }
        }

        let affected = self.reassign_chord(&mut next, target, scope, &needle, is_macos, &live);
        if !affected.is_empty() {
            let current = conflict(affected);
            if shown != Some(&current) {
                return BindingResult::Conflict(current);
            }
        }
        match self.commit(self.scheme, next.overrides, next.extra_bindings) {
            Ok(_) => BindingResult::Applied,
            Err(_) => BindingResult::SaveFailed,
        }
    }

    /// Derive the confirmation and the candidate from the same owner list.
    /// Broader assignments survive a narrower claim. If scopes are equal
    /// or incomparable, a custom slot can only be removed as a whole.
    fn reassign_chord(
        &self,
        next: &mut Self,
        target: &str,
        scope: u8,
        needle: &CanonicalChord<'_>,
        is_macos: bool,
        live: &Self,
    ) -> Vec<AffectedBinding> {
        let mut affected = Vec::new();
        let custom: BTreeSet<_> = self
            .custom_claims(target, needle, is_macos)
            .filter(|(_, mask)| mask & scope != 0)
            .map(|(id, _)| id)
            .collect();
        for &id in &custom {
            if strictly_narrower(scope, override_scope(id).expect("known owner")) {
                continue;
            }
            if self.overrides.contains_key(id) {
                next.remove_key_from_target(id, needle, is_macos);
            } else {
                strip_matching_extra(&mut next.extra_bindings, id, needle, is_macos);
            }
        }

        // An inactive stored command must not hide a live default from this
        // warning. If the edit would remove its stored key, list that too.
        let live_next = next.for_available_targets(|id| id == target || live.is_overridden(id));
        let mut describe = |id: &str, owner: ConflictTarget| {
            let inactive = custom.contains(id) && !live.is_overridden(id);
            let (before, after) = if inactive {
                (self, &*next)
            } else {
                (live, live_next.as_ref())
            };
            let Some(source) = self.binding_source(id, needle, is_macos) else {
                return;
            };
            let original = before.chord_scope(id, needle, source, is_macos);
            let remaining = after.binding_source(id, needle, is_macos);
            let retained =
                remaining.map_or(0, |slot| after.chord_scope(id, needle, slot, is_macos));
            let removed = source != BindingSource::Scheme && remaining != Some(source);
            if !removed && original & !retained == 0 {
                return;
            }
            let mut other_keys = after.effective_keys_for_os(id, SCOPE_ALL, is_macos);
            other_keys.retain(|key| canonicalize_for_host(key, is_macos).as_ref() != Some(needle));
            affected.push(AffectedBinding {
                target: owner,
                source,
                removed,
                inactive,
                lost_scope: original & !retained,
                retained_scope: retained,
                other_keys,
            });
        };
        for entry in ACTIONS {
            if entry.id != target && entry.scope_mask() & scope != 0 {
                describe(entry.id, ConflictTarget::Action(entry.id));
            }
        }
        for &id in &custom {
            if let Some(preset) = preset_target(id) {
                describe(id, ConflictTarget::Preset(preset.to_owned()));
            } else if let Some((plugin, command)) = plugin_target(id) {
                describe(id, ConflictTarget::Plugin(format!("{plugin}:{command}")));
            }
        }
        affected
    }

    /// Removes one specific key binding from `target_id`. If the removed key was the primary
    /// binding and extra bindings exist, promotes the first extra binding to primary.
    pub fn remove_binding(&mut self, target_id: &str, keystroke: &str) -> bool {
        let target = target_id.trim();
        if target.is_empty() || has_control_or_bidi(target) {
            return false;
        }
        let is_macos = cfg!(target_os = "macos");
        let Some(needle) = canonicalize_for_host(keystroke, is_macos) else {
            return false;
        };
        let mut next = self.clone();
        if !next.remove_key_from_target(target, &needle, is_macos) {
            return !self.is_write_blocked();
        }
        self.commit(self.scheme, next.overrides, next.extra_bindings)
            .is_ok()
    }

    pub fn unbind(&mut self, target: &str) -> bool {
        if override_scope(target).is_none() {
            return false;
        }
        let mut next = self.clone();
        next.apply_set_primary(target, String::new(), cfg!(target_os = "macos"));
        self.commit(self.scheme, next.overrides, next.extra_bindings)
            .is_ok()
    }

    pub fn export_json(&self) -> std::io::Result<String> {
        self.to_persisted_json(None)
    }

    /// Validate both the disk original and the final, formatted file. A candidate
    /// that expands past the read limit must not mark a good original corrupt.
    pub fn to_persisted_json(&self, original: Option<&str>) -> std::io::Result<String> {
        if self.is_write_blocked() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "keymap.json is write-blocked",
            ));
        }
        if let Some(text) = original {
            PersistedKeymap::decode(text)?;
        }
        ValidatedKeymap {
            scheme: self.scheme,
            overrides: self.overrides.clone(),
            extra_bindings: self.extra_bindings.clone(),
        }
        .encode()
    }

    /// Validates a serialized keymap JSON payload using bounded JSON decoding (`<= 256 KiB`,
    /// duplicate-key and nesting checks) without mutating any state.
    pub fn validate_import_json(raw: &str) -> Result<ValidatedKeymap, KeymapImportError> {
        if raw.len() > MAX_KEYMAP_JSON_BYTES {
            return Err(KeymapImportError::TooLarge);
        }
        let parsed: PersistedKeymap =
            crate::bounded_json::decode(raw.as_bytes(), MAX_KEYMAP_JSON_BYTES)
                .map_err(|e| KeymapImportError::InvalidJson(e.to_string()))?;
        Ok(parsed.into_bindings())
    }

    // An ordinary edit was resolved against this exact set of bindings. Applying
    // it over a different file could remove a newly assigned key or a conflict.
    fn commit(
        &mut self,
        scheme: KeymapScheme,
        overrides: BTreeMap<String, String>,
        extra_bindings: BTreeMap<String, Vec<String>>,
    ) -> Result<usize, KeymapImportError> {
        self.install(
            ValidatedKeymap {
                scheme,
                overrides,
                extra_bindings,
            },
            false,
        )
    }

    fn install(
        &mut self,
        next: ValidatedKeymap,
        replace_all: bool,
    ) -> Result<usize, KeymapImportError> {
        if self.is_write_blocked() {
            return Err(KeymapImportError::WriteBlocked);
        }
        let saved = if let Some(path) = &self.backing_path {
            save_fail_closed_json(
                path,
                &self.write_guard,
                "keymap.json",
                MAX_KEYMAP_JSON_BYTES,
                |existing| {
                    let disk = existing.map(PersistedKeymap::decode).transpose()?;
                    let json = next.encode()?;
                    if !replace_all && existing != Some(&json) {
                        let current = disk.map(PersistedKeymap::into_bindings).unwrap_or_default();
                        if current.scheme != self.scheme
                            || current.overrides != self.overrides
                            || current.extra_bindings != self.extra_bindings
                        {
                            return Err(io::Error::new(
                                io::ErrorKind::ResourceBusy,
                                "keymap.json changed since load",
                            ));
                        }
                    }
                    Ok((json, ()))
                },
            )
        } else {
            next.encode().map(drop)
        };
        if let Err(err) = saved {
            if self.is_write_blocked() {
                log::warn!("keymap save blocked by unreadable or incompatible disk file: {err}");
                return Err(KeymapImportError::WriteBlocked);
            }
            if err.kind() == io::ErrorKind::FileTooLarge {
                return Err(KeymapImportError::TooLarge);
            }
            log::error!("saving keymap failed: {err}");
            return Err(KeymapImportError::Io(err));
        }
        self.scheme = next.scheme;
        self.overrides = next.overrides;
        self.extra_bindings = next.extra_bindings;
        Ok(self.custom_target_count())
    }

    pub fn import_json(&mut self, raw: &str) -> Result<usize, KeymapImportError> {
        // An explicit import replaces the entire map after validating the disk original.
        self.install(Self::validate_import_json(raw)?, true)
    }

    pub fn reset_binding(&mut self, target_id: &str) -> bool {
        let target = target_id.trim();
        let mut overrides = self.overrides.clone();
        let mut extra_bindings = self.extra_bindings.clone();
        let removed_primary = overrides.remove(target).is_some();
        let removed_extra = extra_bindings.remove(target).is_some();
        (!removed_primary && !removed_extra)
            || self.commit(self.scheme, overrides, extra_bindings).is_ok()
    }

    pub fn reset_all(&mut self) -> bool {
        !self.has_overrides()
            || self
                .commit(self.scheme, BTreeMap::new(), BTreeMap::new())
                .is_ok()
    }

    /// Resolve a batch of registrations or settings rows against one immutable view.
    pub fn bindings(&self) -> ResolvedBindings<'_> {
        ResolvedBindings::new(self, cfg!(target_os = "macos"))
    }
}

// An explicit key shadows an intersecting default. Among explicit bindings
// a strictly narrower scope wins only its intersection. Both assignments
// survive reload and resetting the narrow one restores the broader one.
// An imported file can also have competing explicit owners with no such
// precedence. Suppress just the ambiguous intersection until resolved.
fn remaining_scope<'a>(
    id: &str,
    source: BindingSource,
    claims: impl IntoIterator<Item = (&'a str, u8)>,
) -> u8 {
    let declared = override_scope(id).unwrap_or_default();
    let mut scope = declared;
    for (other, claimed) in claims {
        if other != id && (source == BindingSource::Scheme || !strictly_narrower(declared, claimed))
        {
            scope &= !claimed;
            if scope == 0 {
                break;
            }
        }
    }
    scope
}

/// The borrowed index cannot outlive an edit or availability change. A one-off
/// hint still scans the sparse custom assignments without allocating an index.
pub struct ResolvedBindings<'a> {
    keymap: &'a Keymap,
    is_macos: bool,
    claims: HashMap<CanonicalChord<'a>, Vec<(&'a str, u8)>>,
}

impl<'a> ResolvedBindings<'a> {
    fn new(keymap: &'a Keymap, is_macos: bool) -> Self {
        let mut claims = HashMap::<_, Vec<_>>::with_capacity(keymap.overrides.len());
        for (id, key) in keymap.custom_specs() {
            if let Some(chord) = canonicalize_for_host(key, is_macos)
                && active_chord(id, &chord, is_macos)
                && let Some(mask) = override_scope(id)
            {
                claims.entry(chord).or_default().push((id, mask));
            }
        }
        Self {
            keymap,
            is_macos,
            claims,
        }
    }

    fn scope(&self, id: &str, key: &str) -> u8 {
        let Some((chord, source)) = self.keymap.active_binding(id, key, self.is_macos) else {
            return 0;
        };
        remaining_scope(
            id,
            source,
            self.claims.get(&chord).into_iter().flatten().copied(),
        )
    }

    pub fn is_overridden(&self, id: &str) -> bool {
        self.keymap.is_overridden(id)
    }

    /// Look up a batch of hints against the same active claims used by dispatch.
    pub fn key_hint(&self, id: &str, scope: u8) -> Option<String> {
        self.keymap
            .format_hint(id, self.is_macos, |key| self.scope(id, key) & scope != 0)
    }

    /// Narrow an existing GPUI predicate, preserving its focus and navigation guards.
    /// A broad Workspace/Viewport predicate must still work when no media is open.
    pub fn binding_context(
        &self,
        id: &str,
        key: &str,
        context: &'static str,
    ) -> Option<Cow<'static, str>> {
        let active = self.scope(id, key);
        if active == override_scope(id)? {
            return Some(Cow::Borrowed(context));
        }
        let mask = scope_mask_for_context(context);
        if active & mask == 0 {
            return None;
        }
        let mut predicate = Cow::Borrowed(context);
        for (bit, guard) in [
            (SCOPE_VIDEO, " && !(Viewport && media == video)"),
            (SCOPE_AUDIO, " && !(Viewport && media == audio)"),
            (SCOPE_IMAGE, " && !(Viewport && media == image)"),
            (SCOPE_DOCUMENT, " && !(Viewport && Document)"),
        ] {
            if mask & !active & bit != 0 {
                predicate.to_mut().push_str(guard);
            }
        }
        Some(predicate)
    }

    pub fn effective_keys(&self, id: &str) -> Vec<&'a str> {
        let mut out = Vec::new();
        for key in self.keymap.key_specs(id) {
            if self.scope(id, key) != 0 {
                push_unique_host_key(&mut out, key, self.is_macos, |s| s);
            }
        }
        out
    }

    fn bindings_with_prefix<T: 'a, R>(
        &self,
        parse_id: impl Fn(&'a str) -> Option<T>,
        mut map_pair: impl FnMut(&T, &'a str) -> R,
    ) -> Vec<R> {
        let ids: BTreeSet<&str> = self.keymap.dynamic_targets().collect();
        let mut out = Vec::new();
        for id in ids {
            if let Some(parsed) = parse_id(id) {
                for key in self.effective_keys(id) {
                    out.push(map_pair(&parsed, key));
                }
            }
        }
        out
    }

    pub fn preset_bindings(&self) -> Vec<(&'a str, &'a str)> {
        self.bindings_with_prefix(preset_target, |&preset_id, key| (preset_id, key))
    }

    pub fn plugin_bindings(&self) -> Vec<(&'a str, &'a str, &'a str)> {
        self.bindings_with_prefix(plugin_target, |&(plugin_id, cmd_id), key| {
            (plugin_id, cmd_id, key)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ACTIONS, BindingResult, BindingSource, ConflictTarget, Keymap, KeymapImportError,
        KeymapScheme, RESERVED_SHORTCUTS,
        ShortcutRecordMode::{self, Add, Replace},
        canonical_binding, canonicalize_for_host, effective_gpui_context,
        effective_gpui_context_for_os, find_action, format_keystroke_display,
        normalize_gpui_keystroke, os_reserved_window_shortcut, reserved_for_os, safe_while_typing,
    };
    use crate::test_util::TestDir;
    use std::collections::BTreeMap;

    const MAC: bool = cfg!(target_os = "macos");

    #[test]
    fn registered_scopes_match_individual_hints_for_all_schemes_and_hosts() {
        let mut km = Keymap::default();
        for (id, key) in [
            ("photo_trash", "secondary-t"),
            ("toggle_pause", "space"),
            ("plugin:demo:toggle", "cmd-t"),
            ("preset:cinema", "ctrl-t"),
            ("plugin:demo:quit", "secondary-q"),
            ("retired_action", "right"),
        ] {
            km.overrides.insert(id.into(), key.into());
        }
        km.extra_bindings.insert(
            "preset:cinema".into(),
            vec!["space".into(), "ctrl-t".into()],
        );
        km.extra_bindings
            .insert("toggle_pause".into(), vec!["left".into(), "a".into()]);
        for &scheme in KeymapScheme::ALL {
            km.scheme = scheme;
            for mac in [true, false] {
                let resolved = super::ResolvedBindings::new(&km, mac);
                for entry in ACTIONS {
                    assert!(entry.gpui_contexts_for_os("ctrl-shift", mac).is_empty());
                }
                for id in ACTIONS
                    .iter()
                    .map(|entry| entry.id)
                    .chain(km.dynamic_targets())
                {
                    assert_eq!(
                        resolved.effective_keys(id),
                        km.effective_keys_for_os(id, super::SCOPE_ALL, mac),
                        "{id} {scheme:?} mac={mac}"
                    );
                    for scope in [
                        super::SCOPE_ALL,
                        super::SCOPE_VIDEO,
                        super::SCOPE_AUDIO,
                        super::SCOPE_IMAGE,
                        super::SCOPE_DOCUMENT,
                    ] {
                        assert_eq!(
                            resolved.key_hint(id, scope),
                            km.key_hint_string(id, scope, mac),
                            "{id} {scheme:?} mac={mac} scope={scope}"
                        );
                    }
                    for key in km.key_specs(id) {
                        assert_eq!(
                            resolved.scope(id, key),
                            km.binding_scope_for_os(id, key, mac),
                            "{id} {key} {scheme:?} mac={mac}"
                        );
                    }
                }
            }
        }
    }

    fn bind(km: &mut Keymap, id: &str, mode: ShortcutRecordMode, key: &str) -> bool {
        match km.record_binding(id, &mode, key, MAC, &Default::default()) {
            BindingResult::Conflict(pending) => {
                km.confirm_binding(&pending, &Default::default()) == BindingResult::Applied
            }
            result => result == BindingResult::Applied,
        }
    }

    fn conflicts(km: &Keymap, id: &str, key: &str, is_macos: bool) -> Vec<ConflictTarget> {
        // Exercise the real recording path without writing an accepted edit to disk.
        let mut probe = km.clone();
        probe.backing_path = None;
        match probe.record_binding(id, &Replace(None), key, is_macos, &Default::default()) {
            BindingResult::Conflict(pending) => pending
                .affected
                .into_iter()
                .map(|item| item.target)
                .collect(),
            BindingResult::Applied => vec![],
            result => panic!("unexpected recording result for {id}, {key}: {result:?}"),
        }
    }

    #[test]
    fn photo_rating_defaults_and_mpv_scheme_bindings() {
        let mut km = Keymap::default();
        assert_eq!(km.effective_key("rate_photo_1"), "1");
        assert_eq!(km.effective_key("clear_photo_rating"), "x");

        assert_eq!(
            conflicts(&km, "photo_next", "1", MAC),
            [ConflictTarget::Action("rate_photo_1")]
        );
        bind(&mut km, "toggle_pause", Replace(None), "1"); // Disjoint audio/video scope.
        assert_eq!(km.effective_key("rate_photo_1"), "1");
        km.unbind("rate_photo_1");
        assert!(conflicts(&km, "photo_next", "1", MAC).is_empty());
        km.reset_binding("rate_photo_1");
        assert_eq!(km.effective_key("rate_photo_1"), "1");
        km.overrides.insert("rate_photo_4".into(), "u".into());
        assert_eq!(km.effective_key("rate_photo_4"), "u");
        km.overrides.clear();
        km.scheme = KeymapScheme::MpvClassic;
        assert_eq!(km.effective_key("toggle_image_size"), "1");
        assert_eq!(km.effective_key("rate_photo_1"), "secondary-1");
    }

    #[test]
    fn unknown_overrides_survive_reassignment_without_masking_defaults() {
        let dir = TestDir::new("keymap-unknown");
        let file = dir.join("keymap.json");
        let mut km = Keymap::load_from(&file);

        km.import_json(r#"{
            "scheme":"iris_default",
            "overrides":{"retired_action":"2","preset:":"2","plugin:broken":"2","plugin::cmd":"2","plugin:demo:":"2","plugin:demo\u202e:cmd":"2","toggle_loop":"m\u202e"}
        }"#).unwrap();
        let original = km.overrides.clone();
        assert_eq!(original.len(), 5);
        assert!(!original.keys().any(|id| id.contains('\u{202e}')));
        assert!(!original.values().any(|spec| spec.contains('\u{202e}')));
        assert!(
            km.bindings().preset_bindings().is_empty()
                && km.bindings().plugin_bindings().is_empty()
        );
        assert_eq!(km.effective_key("rate_photo_2"), "2");
        assert_eq!(conflicts(&km, "rate_photo_2", "2", MAC), []);
        assert!(!bind(&mut km, "retired_action", Replace(None), "2"));
        assert!(bind(&mut km, "rate_photo_2", Replace(None), "2"));
        km.reset_binding("rate_photo_2");
        assert_eq!(Keymap::load_from(&file).overrides, original);

        assert!(!bind(
            &mut km,
            "plugin:demo\u{202e}:cmd",
            Replace(None),
            "m"
        ));
        assert!(!bind(
            &mut km,
            "plugin:demo:cmd",
            Replace(None),
            "m\u{202e}"
        ));

        for (target, conflict) in [
            ("preset:photo", ConflictTarget::Preset("photo".into())),
            ("plugin:demo:cmd", ConflictTarget::Plugin("demo:cmd".into())),
        ] {
            bind(&mut km, target, Replace(None), "2");
            assert_eq!(km.effective_key("rate_photo_2"), "");
            assert_eq!(conflicts(&km, "rate_photo_2", "2", MAC), [conflict]);
            km.reset_binding(target);
            assert_eq!(km.effective_key("rate_photo_2"), "2");
        }
    }

    #[test]
    fn builtin_schemes_have_zero_conflicts_and_lock_text_input_firewall() {
        assert_eq!(ACTIONS.len(), 101);
        for &scheme in KeymapScheme::ALL {
            let km = Keymap {
                scheme,
                overrides: BTreeMap::new(),
                extra_bindings: BTreeMap::new(),
                backing_path: None,
                write_guard: super::WriteGuard::default(),
            };
            for is_macos in [true, false] {
                for entry in ACTIONS {
                    let key = km.effective_key(entry.id);
                    if matches!(entry.id, "hold_speed_boost" | "toggle_portrait_window")
                        || (scheme == KeymapScheme::MpvClassic
                            && matches!(entry.id, "ui_size_up" | "ui_size_down" | "ui_size_reset"))
                    {
                        assert!(key.is_empty());
                        assert!(entry.gpui_contexts_for_os(&key, is_macos).is_empty());
                        let expected_scope = entry
                            .gpui_contexts_for_os("d", is_macos)
                            .iter()
                            .fold(0u8, |acc, c| acc | super::scope_mask_for_context(c));
                        assert_eq!(
                            entry.scope_mask(),
                            expected_scope,
                            "scope mask mismatch for unbound {}",
                            entry.id
                        );
                        continue;
                    }
                    assert!(!key.is_empty(), "missing key for {}", entry.id);
                    let expected = if entry.id == "quit" && is_macos && key == "secondary-q" {
                        vec![ConflictTarget::Reserved("os_quit")]
                    } else {
                        vec![]
                    };
                    assert_eq!(conflicts(&km, entry.id, &key, is_macos), expected);
                    if !safe_while_typing(&canonicalize_for_host(&key, is_macos).unwrap(), is_macos)
                    {
                        for &ctx in entry.gpui_contexts_for_os(&key, is_macos) {
                            assert_ne!(ctx, "Workspace", "bare Workspace leak on {key}");
                        }
                        assert_ne!(
                            effective_gpui_context_for_os(entry.context, &key, is_macos),
                            Some("Workspace")
                        );
                    }
                    assert_eq!(
                        entry.gpui_contexts(&key),
                        entry.gpui_contexts_for_os(&key, cfg!(target_os = "macos"))
                    );
                    let expected_scope = entry
                        .gpui_contexts(entry.default_key)
                        .iter()
                        .fold(0u8, |acc, c| acc | super::scope_mask_for_context(c));
                    assert_eq!(
                        entry.scope_mask(),
                        expected_scope,
                        "scope mask mismatch for {}",
                        entry.id
                    );
                }
            }
        }
        assert_eq!(effective_gpui_context("Workspace", ""), None);
        for single in [
            "q",
            "s",
            "shift-g",
            "space",
            "tab",
            "enter",
            "alt-enter",
            "1",
            "-",
            "f13",
            "alt-w",
            "secondary-v",
            "secondary-shift-left",
        ] {
            assert_eq!(
                effective_gpui_context("Workspace", single),
                Some("Workspace && !TextInput && !Modal")
            );
        }
        for chord in [
            "secondary-p",
            "secondary-q",
            "secondary-o",
            "secondary-,",
            "f1",
            "f5",
            "f12",
        ] {
            assert_eq!(
                effective_gpui_context("Workspace", chord),
                Some("Workspace && !Modal")
            );
        }
    }

    #[test]
    fn reserved_and_equivalent_chords_are_detected_on_both_hosts() {
        let km = Keymap::default();
        assert_eq!(canonical_binding("ctrl--a"), None);
        assert_eq!(canonical_binding("ctrl---"), None);
        assert_eq!(canonical_binding("control--").as_deref(), Some("ctrl--"));
        for (is_macos, primary) in [(true, "cmd"), (false, "ctrl")] {
            for (key, action) in RESERVED_SHORTCUTS {
                let physical = key.replace("secondary", primary);
                assert_eq!(reserved_for_os(&physical, is_macos), Some(action));
                assert_eq!(
                    conflicts(&km, "zoom_in", &physical, is_macos),
                    [ConflictTarget::Reserved(action)],
                );
            }
            assert_eq!(
                canonicalize_for_host("shift-,", is_macos),
                canonicalize_for_host("<", is_macos)
            );
            let mut km = Keymap::default();
            km.overrides
                .insert("take_screenshot".into(), "secondary-?".into());
            let query = format!("{primary}-shift-/");
            assert_eq!(
                conflicts(&km, "plugin:iris.guides:thirds", &query, is_macos),
                [ConflictTarget::Action("take_screenshot")],
            );
            assert!(
                conflicts(
                    &km,
                    "plugin:iris.guides:thirds",
                    &format!("{primary}-/"),
                    is_macos
                )
                .is_empty()
            );
            assert_eq!(
                canonicalize_for_host("arrowleft", is_macos),
                canonicalize_for_host("left", is_macos)
            );
        }
        let mac = cfg!(target_os = "macos");
        assert_eq!(
            normalize_gpui_keystroke("p", mac, !mac, false, true).as_deref(),
            Some("secondary-shift-p")
        );
    }

    #[test]
    fn ui_size_shortcuts_in_each_scheme() {
        for (id, key) in [
            ("ui_size_up", "secondary-="),
            ("ui_size_down", "secondary--"),
            ("ui_size_reset", "secondary-0"),
        ] {
            let action = find_action(id).unwrap();
            for &scheme in KeymapScheme::ALL {
                assert_eq!(
                    action.key_for_scheme(scheme),
                    if scheme == KeymapScheme::MpvClassic {
                        ""
                    } else {
                        key
                    }
                );
                assert_eq!(action.context, "Workspace");
                for is_macos in [true, false] {
                    let contexts =
                        action.gpui_contexts_for_os(action.key_for_scheme(scheme), is_macos);
                    let expected: &[&str] = if scheme == KeymapScheme::MpvClassic {
                        &[]
                    } else {
                        &["Workspace"]
                    };
                    assert_eq!(contexts, expected, "{id}, {scheme:?}, macOS={is_macos}");
                }
            }
        }
    }

    #[test]
    fn subtitle_cue_shortcuts_are_video_scoped_in_each_scheme() {
        for (id, iris_key, mpv_key) in [
            ("sub_seek_prev", "shift-,", "ctrl-left"),
            ("sub_seek_next", "shift-.", "ctrl-right"),
        ] {
            let action = find_action(id).unwrap();
            for &scheme in KeymapScheme::ALL {
                let key = action.key_for_scheme(scheme);
                let expected = if scheme == KeymapScheme::MpvClassic {
                    mpv_key
                } else {
                    iris_key
                };
                assert_eq!(key, expected);
                assert_eq!(action.gpui_contexts(key), &["Viewport && media == video"]);
            }
        }
        for id in ["fit_image", "zoom_in", "zoom_out"] {
            let action = find_action(id).unwrap();
            for &scheme in KeymapScheme::ALL {
                let key = action.key_for_scheme(scheme);
                assert_eq!(
                    action.gpui_contexts(key),
                    &["Viewport && media == video", "Viewport && media == image"]
                );
            }
        }
        let load_sub = find_action("load_subtitle").unwrap();
        for &scheme in KeymapScheme::ALL {
            let key = load_sub.key_for_scheme(scheme);
            assert_eq!(load_sub.gpui_contexts(key), &["Viewport && media == video"]);
        }
        for id in [
            "toggle_subs",
            "cycle_audio",
            "prev_chapter",
            "next_chapter",
            "audio_delay_back",
            "audio_delay_forward",
            "audio_delay_reset",
        ] {
            let action = find_action(id).unwrap();
            for &scheme in KeymapScheme::ALL {
                let key = action.key_for_scheme(scheme);
                assert_eq!(
                    action.gpui_contexts(key),
                    &["Viewport && media == video", "Viewport && media == audio"]
                );
            }
        }
    }

    #[test]
    fn keymap_display_overrides_photo_navigation_and_persistence() {
        assert_eq!(format_keystroke_display("secondary-p", true), "⌘P");
        assert_eq!(format_keystroke_display("secondary-p", false), "Ctrl+P");
        assert_eq!(format_keystroke_display("enter", true), "↩");
        assert_eq!(format_keystroke_display("return", true), "↩");
        assert_eq!(format_keystroke_display("enter", false), "Enter");
        assert_eq!(
            format_keystroke_display("secondary-shift-o", false),
            "Ctrl+Shift+O"
        );
        assert_eq!(format_keystroke_display("secondary-shift-o", true), "⇧⌘O");
        assert_eq!(format_keystroke_display("insert", false), "Ins");
        assert_eq!(format_keystroke_display("insert", true), "Ins");
        assert_eq!(format_keystroke_display("ctrl-insert", false), "Ctrl+Ins");
        assert!(find_action("open_folder").is_some());
        // Only the binding parser accepts a whole chord. A GPUI key name
        // cannot inject an absent modifier, even with a nonempty prefix.
        for raw in ["ctrl-k", "shift-/", "cmd--", "\tz"] {
            assert!(normalize_gpui_keystroke(raw, false, false, false, false).is_none());
            assert!(normalize_gpui_keystroke(raw, false, false, true, false).is_none());
        }
        assert_eq!(canonical_binding("ctrl-k").as_deref(), Some("ctrl-k"));
        assert_eq!(
            normalize_gpui_keystroke(" ", false, false, false, false),
            Some("space".into())
        );

        let dir = TestDir::new("keymap-split");
        let file = dir.join("keymap.json");

        let mut km = Keymap::load_from(&file);
        // Photo left/right navigation participates in conflict detection against image-only actions.
        assert_eq!(
            conflicts(&km, "toggle_filmstrip", "left", MAC),
            [ConflictTarget::Action("photo_prev")]
        );
        // `zoom_in` spans both video and image scopes, so `left` conflicts with video `seek_back`.
        assert_eq!(
            conflicts(&km, "zoom_in", "left", MAC),
            [
                ConflictTarget::Action("seek_back"),
                ConflictTarget::Action("photo_prev")
            ]
        );
        // Video `left` does not conflict with photo `left` (disjoint media scopes).
        assert!(conflicts(&km, "photo_prev", "left", MAC).is_empty());

        bind(
            &mut km,
            "plugin:iris.guides:thirds",
            Replace(None),
            "shift-g",
        );
        let reloaded = Keymap::load_from(&file);
        assert_eq!(
            reloaded.bindings().plugin_bindings(),
            vec![("iris.guides", "thirds", "shift-g")]
        );

        // R1-L09: `load_from` normalizes via `canonical_binding` and drops malformed/reserved entries.
        std::fs::write(
            &file,
            r#"{
                "scheme": "iris_default",
                "overrides": {
                    "zoom_in": "control--",
                    "photo_next": "ArrowRight",
                    "toggle_info": "escape",
                    "plugin:bad:cmd": "ctrl--a",
                    "plugin:empty:cmd": "",
                    "toggle_favorite": ""
                }
            }"#,
        )
        .unwrap();
        let sanitized = Keymap::load_from(&file);
        assert_eq!(
            sanitized.overrides.get("zoom_in").map(String::as_str),
            Some("ctrl--")
        );
        assert_eq!(
            sanitized.overrides.get("photo_next").map(String::as_str),
            Some("right")
        );
        assert!(!sanitized.overrides.contains_key("toggle_info"));
        assert!(!sanitized.overrides.contains_key("plugin:bad:cmd"));
        assert!(!sanitized.overrides.contains_key("plugin:empty:cmd"));
        assert_eq!(
            sanitized
                .overrides
                .get("toggle_favorite")
                .map(String::as_str),
            Some("")
        );
    }

    #[test]
    fn corrupt_keymap_file_blocks_writes_instead_of_overwriting() {
        let dir = TestDir::new("keymap-corrupt");
        let file = dir.join("keymap.json");
        let corrupt = r#"{ "scheme": "mpv", "overrides": { broken "#;
        std::fs::write(&file, corrupt).unwrap();

        let mut km = Keymap::load_from(&file);
        assert!(km.is_write_blocked());
        assert_eq!(
            km.export_json().unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(km.scheme, KeymapScheme::IrisDefault);
        km.set_scheme(KeymapScheme::MpvClassic);
        bind(&mut km, "toggle_favorite", Replace(None), "shift-f");
        let err = km
            .save_to(&file)
            .expect_err("write-blocked keymap must reject direct save_to");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), corrupt);
    }

    #[test]
    fn explicit_pause_key_survives_narrower_recording_import_and_reset() {
        use super::{SCOPE_AUDIO, SCOPE_DOCUMENT, SCOPE_IMAGE, SCOPE_VIDEO};
        let dir = TestDir::new("explicit-pause-key");
        for source in [BindingSource::Primary, BindingSource::Extra] {
            let file = dir.join(format!("{source:?}.json"));
            let mut km = Keymap::load_from(&file);
            let (initial, imported, kept) = match source {
                BindingSource::Primary => (
                    r#"{"scheme":"iris_default","overrides":{"toggle_pause":"p"}}"#,
                    r#"{"scheme":"iris_default","overrides":{"toggle_pause":"p","frame_forward":"p"}}"#,
                    vec![],
                ),
                BindingSource::Extra => (
                    r#"{"scheme":"iris_default","overrides":{},"extra_bindings":{"toggle_pause":["p"]}}"#,
                    r#"{"scheme":"iris_default","overrides":{"frame_forward":"p"},"extra_bindings":{"toggle_pause":["p"]}}"#,
                    vec!["space"],
                ),
                _ => unreachable!(),
            };
            km.import_json(initial).unwrap();
            let BindingResult::Conflict(shown) = km.record_binding(
                "frame_forward",
                &Replace(Some(".".into())),
                "p",
                MAC,
                &Default::default(),
            ) else {
                panic!("expected a partial transfer")
            };
            assert_eq!(shown.affected().len(), 1);
            let pause = &shown.affected()[0];
            assert_eq!(pause.target, ConflictTarget::Action("toggle_pause"));
            assert_eq!(pause.source, source);
            assert!(!pause.removed);
            assert_eq!(pause.lost_scope, SCOPE_VIDEO);
            assert_eq!(pause.retained_scope, SCOPE_AUDIO | SCOPE_DOCUMENT);
            assert_eq!(pause.other_keys, kept);
            assert_eq!(
                km.confirm_binding(&shown, &Default::default()),
                BindingResult::Applied
            );
            let mut from_json = Keymap::default();
            from_json.import_json(imported).unwrap();
            for mut map in [km, Keymap::load_from(&file), from_json] {
                assert_eq!(
                    map.effective_keys_in_scope("toggle_pause", SCOPE_VIDEO),
                    kept
                );
                for scope in [SCOPE_AUDIO, SCOPE_DOCUMENT] {
                    assert!(
                        map.effective_keys_in_scope("toggle_pause", scope)
                            .iter()
                            .any(|key| key == "p")
                    );
                }
                assert_eq!(
                    map.effective_keys_in_scope("toggle_slideshow", SCOPE_IMAGE),
                    ["p"]
                );
                assert_eq!(
                    map.effective_keys_in_scope("frame_forward", SCOPE_VIDEO),
                    ["p"]
                );
                assert!(map.reset_binding("frame_forward"));
                assert!(
                    map.effective_keys_in_scope("toggle_pause", SCOPE_VIDEO)
                        .iter()
                        .any(|key| key == "p")
                );
            }
        }
    }

    #[test]
    fn incomparable_custom_scopes_show_the_entire_slot_that_will_be_removed() {
        use super::{SCOPE_AUDIO, SCOPE_DOCUMENT, SCOPE_VIDEO};
        let mut km = Keymap::default();
        km.import_json(
            r#"{
            "scheme":"iris_default","overrides":{"toggle_pause":"alt-7"},
            "extra_bindings":{"toggle_pause":["alt-8"]}
        }"#,
        )
        .unwrap();
        // Zoom is video/photo and Pause is video/audio/document. The file has
        // no order metadata to resolve their overlap after a reload.
        let BindingResult::Conflict(shown) =
            km.record_binding("zoom_in", &Add, "alt-7", MAC, &Default::default())
        else {
            panic!("expected explicit loss")
        };
        assert_eq!(shown.affected().len(), 1);
        let slot = &shown.affected()[0];
        assert_eq!(slot.source, BindingSource::Primary);
        assert!(slot.removed);
        assert_eq!(slot.lost_scope, SCOPE_VIDEO | SCOPE_AUDIO | SCOPE_DOCUMENT);
        assert_eq!(slot.retained_scope, 0);
        assert_eq!(slot.other_keys, ["alt-8"]);
        assert_eq!(km.effective_keys("toggle_pause"), ["alt-7", "alt-8"]);
        assert_eq!(
            km.confirm_binding(&shown, &Default::default()),
            BindingResult::Applied
        );
        assert_eq!(km.effective_keys("toggle_pause"), ["alt-8"]);
        assert_eq!(km.effective_keys("zoom_in"), ["=", "alt-7"]);
    }

    #[test]
    fn conflicting_explicit_imports_keep_uncontested_scopes_and_allow_resolution() {
        use super::{SCOPE_AUDIO, SCOPE_IMAGE, SCOPE_VIDEO};
        let mut km = Keymap::default();
        km.import_json(r#"{
            "scheme":"iris_default",
            "overrides":{"toggle_pause":"alt-7","zoom_in":"alt-7","preset:cinema":"space","plugin:demo:play":"space"}
        }"#).unwrap();
        let saved = km.export_json().unwrap();
        assert!(
            km.effective_keys_in_scope("toggle_pause", SCOPE_VIDEO)
                .is_empty()
        );
        assert!(
            km.effective_keys_in_scope("zoom_in", SCOPE_VIDEO)
                .is_empty()
        );
        assert_eq!(
            km.effective_keys_in_scope("toggle_pause", SCOPE_AUDIO),
            ["alt-7"]
        );
        assert_eq!(
            km.effective_keys_in_scope("zoom_in", SCOPE_IMAGE),
            ["alt-7"]
        );
        assert!(
            km.bindings().preset_bindings().is_empty()
                && km.bindings().plugin_bindings().is_empty()
        );
        assert!(km.effective_keys("photo_advance").is_empty());
        assert_eq!(
            km.for_available_targets(|id| id != "plugin:demo:play")
                .bindings()
                .preset_bindings(),
            [("cinema", "space")]
        );
        let BindingResult::Conflict(shown) =
            km.record_binding("preset:cinema", &Add, "space", MAC, &Default::default())
        else {
            panic!("reclaiming a hidden assignment must require confirmation")
        };
        assert_eq!(shown.affected().len(), 1);
        assert_eq!(
            shown.affected()[0].target,
            ConflictTarget::Plugin("demo:play".into())
        );
        assert!(shown.affected()[0].removed);
        assert_eq!(km.export_json().unwrap(), saved);
        assert_eq!(
            km.confirm_binding(&shown, &Default::default()),
            BindingResult::Applied
        );
        assert_eq!(km.bindings().preset_bindings(), [("cinema", "space")]);
        assert!(!km.is_overridden("plugin:demo:play"));
        assert!(km.extra_bindings.is_empty());
        assert!(km.reset_binding("zoom_in"));
        assert_eq!(
            km.effective_keys_in_scope("toggle_pause", SCOPE_VIDEO),
            ["alt-7"]
        );
    }

    #[test]
    fn unavailable_dynamic_slots_release_their_claims_without_touching_saved_keys() {
        use super::{SCOPE_ALL, SCOPE_IMAGE, SCOPE_VIDEO};
        let mut km = Keymap::default();
        km.import_json(
            r#"{
            "scheme":"iris_default","overrides":{"plugin:demo:play":"space","preset:cinema":"m"},
            "extra_bindings":{"plugin:demo:play":["alt-9"],"preset:cinema":["alt-8"]}
        }"#,
        )
        .unwrap();
        let saved = km.export_json().unwrap();
        for _ in 0..2 {
            let active = km.for_available_targets(|_| true);
            assert!(active.effective_keys("toggle_pause").is_empty());
            assert_eq!(active.key_hint_string("toggle_mute", SCOPE_ALL, MAC), None);
            let inactive = km.for_available_targets(|_| false);
            assert!(inactive.bindings().plugin_bindings().is_empty());
            assert!(inactive.bindings().preset_bindings().is_empty());
            assert_eq!(
                inactive.effective_keys_in_scope("toggle_pause", SCOPE_VIDEO),
                ["space"]
            );
            assert_eq!(
                inactive.effective_keys_in_scope("photo_advance", SCOPE_IMAGE),
                ["space"]
            );
            assert_eq!(
                inactive
                    .key_hint_string("toggle_mute", SCOPE_ALL, MAC)
                    .as_deref(),
                Some("M")
            );
            assert_eq!(km.export_json().unwrap(), saved);
        }
    }

    #[test]
    fn disabling_a_plugin_exposes_new_defaults_that_require_a_fresh_confirmation() {
        let mut km = Keymap::default();
        km.import_json(r#"{"scheme":"iris_default","overrides":{"plugin:demo:play":"space"}}"#)
            .unwrap();
        let original = km.clone();
        let BindingResult::Conflict(first) =
            km.record_binding("open_settings", &Add, "space", MAC, &Default::default())
        else {
            panic!("expected plugin owner")
        };
        assert_eq!(first.affected().len(), 1);
        assert_eq!(
            first.affected()[0].target,
            ConflictTarget::Plugin("demo:play".into())
        );
        let disabled = ["plugin:demo:play".to_string()].into_iter().collect();
        let BindingResult::Conflict(revised) = km.confirm_binding(&first, &disabled) else {
            panic!("newly visible defaults were skipped")
        };
        assert_eq!(km, original);
        let [pause, photo, plugin] = revised.affected() else {
            panic!("expected all three owners")
        };
        assert_eq!(pause.target, ConflictTarget::Action("toggle_pause"));
        assert_eq!(photo.target, ConflictTarget::Action("photo_advance"));
        assert_eq!(plugin.target, ConflictTarget::Plugin("demo:play".into()));
        assert!(plugin.inactive && plugin.removed);
        assert_eq!(
            km.confirm_binding(&revised, &disabled),
            BindingResult::Applied
        );
        assert!(km.bindings().plugin_bindings().is_empty());
        assert!(km.effective_keys("toggle_pause").is_empty());
        assert!(km.effective_keys("photo_advance").is_empty());
        assert!(km.reset_binding("open_settings"));
        assert_eq!(km.effective_keys("toggle_pause"), ["space"]);
        assert_eq!(km.effective_keys("photo_advance"), ["space"]);
    }

    #[test]
    fn imported_os_shortcuts_stay_portable_without_claiming_the_system_entry() {
        use super::SCOPE_ALL;
        let dir = TestDir::new("os-reserved");
        let file = dir.join("keymap.json");
        for (mac, key) in [
            (true, "secondary-w"),
            (true, "secondary-q"),
            (true, "cmd-h"),
            (true, "secondary-m"),
            (false, "alt-f4"),
        ] {
            let mut km = Keymap::load_from(&file);
            km.import_json(&format!(
                r#"{{
                "scheme":"iris_default","overrides":{{"new_window":"{key}","preset:study":"{key}"}},
                "extra_bindings":{{"new_window":["alt-9"],"plugin:demo:cmd":["alt-8","{key}"]}}
            }}"#
            ))
            .unwrap();
            let mut loaded = Keymap::load_from(&file);
            assert_eq!(loaded.overrides["new_window"], key);
            assert_eq!(loaded.overrides["preset:study"], key);
            assert_eq!(loaded.extra_bindings["plugin:demo:cmd"], [key]);
            assert_eq!(
                loaded.effective_keys_for_os("new_window", SCOPE_ALL, mac),
                ["alt-9"]
            );
            assert_eq!(
                loaded
                    .for_available_targets(|_| false)
                    .effective_keys_for_os("new_window", SCOPE_ALL, !mac),
                [key, "alt-9"]
            );
            assert_eq!(
                super::ResolvedBindings::new(&loaded, mac).effective_keys("plugin:demo:cmd"),
                ["alt-8"]
            );
            assert!(
                super::ResolvedBindings::new(&loaded, mac)
                    .effective_keys("preset:study")
                    .is_empty()
            );
            let BindingResult::Conflict(fixed) =
                loaded.record_binding("new_window", &Add, key, mac, &Default::default())
            else {
                panic!("system chord was not reserved")
            };
            assert!(!fixed.can_override());
            assert_eq!(
                loaded.confirm_binding(&fixed, &Default::default()),
                BindingResult::Conflict(fixed)
            );
            assert_eq!(loaded, km);
            if key == "secondary-q" {
                assert_eq!(
                    loaded.key_hint_string("quit", SCOPE_ALL, true).as_deref(),
                    Some("⌘Q")
                );
            }
        }
    }

    #[test]
    fn fixed_shortcut_hints_survive_unbinding_the_editable_entry() {
        use super::SCOPE_ALL;
        let mut km = Keymap::default();
        for (id, mac, windows) in [
            ("toggle_info", "⌘I", Some("Ctrl+I")),
            ("open_palette", "⇧⌘P", Some("Ctrl+Shift+P")),
            ("quit", "⌘Q", None),
        ] {
            assert!(km.unbind(id));
            assert!(km.effective_keys(id).is_empty());
            assert_eq!(
                km.key_hint_string(id, SCOPE_ALL, true).as_deref(),
                Some(mac)
            );
            assert_eq!(km.key_hint_string(id, SCOPE_ALL, false).as_deref(), windows);
        }
        assert_eq!(
            km.key_hint_string("reset_appearance", SCOPE_ALL, true)
                .as_deref(),
            Some("⌥⇧⌘R")
        );
        assert_eq!(
            km.key_hint_string("exit_fullscreen", SCOPE_ALL, false)
                .as_deref(),
            Some("Esc")
        );
    }

    #[test]
    fn frame_forward_space_only_takes_the_video_part_of_pause() {
        let mut km = Keymap::default();
        assert!(bind(&mut km, "toggle_pause", Add, "alt-7"));
        assert!(bind(
            &mut km,
            "frame_forward",
            Replace(Some(".".into())),
            "space"
        ));
        assert_eq!(
            km.effective_keys_in_scope("frame_forward", super::SCOPE_VIDEO),
            ["space"]
        );
        assert_eq!(
            km.effective_keys_in_scope("photo_advance", super::SCOPE_IMAGE),
            ["space"]
        );
        assert_eq!(conflicts(&km, "frame_forward", "space", MAC), []);
        assert_eq!(
            km.effective_keys_in_scope("toggle_pause", super::SCOPE_VIDEO),
            ["alt-7"]
        );
        assert_eq!(
            km.effective_keys_in_scope("toggle_pause", super::SCOPE_AUDIO),
            ["space", "alt-7"]
        );
        assert!(
            km.effective_keys_in_scope("toggle_pause", super::SCOPE_IMAGE)
                .is_empty()
        );
        assert_eq!(km.effective_keys("toggle_pause"), ["space", "alt-7"]);
        assert_eq!(
            km.effective_key_in_scope("toggle_pause", super::SCOPE_VIDEO),
            "alt-7"
        );
        assert_eq!(
            km.effective_key_in_scope("toggle_pause", super::SCOPE_AUDIO),
            "space"
        );
        assert!(km.reset_binding("frame_forward"));
        assert_eq!(
            km.effective_keys_in_scope("toggle_pause", super::SCOPE_VIDEO),
            ["space", "alt-7"]
        );
        assert_eq!(km.effective_keys("frame_forward"), ["."]);
        assert_eq!(km.effective_keys("toggle_pause"), ["space", "alt-7"]);
    }

    #[test]
    fn unbind_force_override_and_json_import_export_roundtrip() {
        let dir = TestDir::new("keymap-ops");
        let file = dir.join("keymap.json");
        let mut km = Keymap::load_from(&file);
        assert!(!km.is_write_blocked());

        km.unbind("toggle_loop");
        assert_eq!(km.effective_key("toggle_loop"), "");

        // The custom loop binding hides mute in both of its scopes.
        assert!(bind(&mut km, "toggle_loop", Replace(None), "m"));
        assert_eq!(km.effective_key("toggle_loop"), "m");
        assert_eq!(km.effective_key("toggle_mute"), "");

        // Cannot force-override reserved shortcuts.
        assert!(!bind(&mut km, "toggle_loop", Replace(None), "escape"));

        km.set_scheme(KeymapScheme::Iina);
        let exported = km.export_json().expect("export json");

        let file2 = dir.join("keymap2.json");
        let mut km2 = Keymap::load_from(&file2);
        let count = km2.import_json(&exported).expect("import json");
        assert_eq!(count, 1);
        assert_eq!(km2.scheme, KeymapScheme::Iina);
        assert_eq!(km2.effective_key("toggle_loop"), "m");
        assert_eq!(km2.effective_key("toggle_mute"), "");
        assert!(km2.reset_binding("toggle_loop"));
        assert_eq!(km2.effective_key("toggle_mute"), "m");
        assert!(km2.unbind("toggle_mute"));
        assert!(bind(&mut km2, "toggle_loop", Replace(None), "m"));
        assert!(km2.reset_binding("toggle_loop"));
        assert_eq!(km2.effective_key("toggle_mute"), "");

        // Structured KeymapImportError variants for oversize, invalid JSON, and write-blocked files.
        let oversize = " ".repeat(256 * 1024 + 1);
        assert!(matches!(
            Keymap::validate_import_json(&oversize),
            Err(KeymapImportError::TooLarge)
        ));
        assert!(matches!(
            Keymap::validate_import_json("{ invalid"),
            Err(KeymapImportError::InvalidJson(_))
        ));
        let corrupt_file = dir.join("keymap-blocked.json");
        std::fs::write(&corrupt_file, "{ broken").unwrap();
        let mut blocked_km = Keymap::load_from(&corrupt_file);
        assert!(matches!(
            blocked_km.import_json(&exported),
            Err(KeymapImportError::WriteBlocked)
        ));

        // OS window-lifecycle reserved chords by host OS.
        for chord in [
            "cmd-q",
            "cmd-w",
            "cmd-m",
            "cmd-h",
            "secondary-q",
            "secondary-w",
        ] {
            assert!(
                os_reserved_window_shortcut(chord, true).is_some(),
                "{chord}"
            );
        }
        assert_eq!(os_reserved_window_shortcut("ctrl-q", true), None);
        assert_eq!(os_reserved_window_shortcut("alt-f4", true), None);
        assert_eq!(
            os_reserved_window_shortcut("alt-f4", false),
            Some("os_close_window")
        );
        assert_eq!(os_reserved_window_shortcut("secondary-q", false), None);
        assert_eq!(os_reserved_window_shortcut("secondary-w", false), None);
    }

    #[test]
    fn keymap_limits_final_serialized_bytes_before_committing() {
        let dir = TestDir::new("keymap-serialized-limit");
        let path = dir.join("keymap.json");
        let mut km = Keymap::load_from(&path);
        let bundle = |len: usize| {
            format!(
                r#"{{"scheme":"iris_default","overrides":{{"{}":"a"}}}}"#,
                "x".repeat(len)
            )
        };
        km.import_json(&bundle(1)).unwrap();
        let exact = super::MAX_KEYMAP_JSON_BYTES - km.export_json().unwrap().len() + 1;
        for len in [exact - 1, exact] {
            km.import_json(&bundle(len)).unwrap();
            assert_eq!(
                km.export_json().unwrap().len(),
                super::MAX_KEYMAP_JSON_BYTES + len - exact
            );
            assert_eq!(Keymap::load_from(&path), km);
        }
        let old = std::fs::read(&path).unwrap();
        let before = km.clone();
        assert!(!bind(&mut km, "toggle_loop", Replace(None), "m"));
        assert_eq!(km, before);
        let too_large = bundle(exact + 1);
        assert!(too_large.len() < super::MAX_KEYMAP_JSON_BYTES);
        assert!(matches!(
            km.import_json(&too_large),
            Err(KeymapImportError::TooLarge)
        ));
        assert_eq!(km, before);
        assert!(!km.is_write_blocked());
        assert_eq!(std::fs::read(&path).unwrap(), old);
    }

    #[test]
    fn stale_edits_cannot_replace_changed_or_removed_shortcuts() {
        let dir = TestDir::new("stale-keymap");
        let path = dir.join("keymap.json");
        let mut first = Keymap::load_from(&path);
        let mut second = first.clone();
        assert!(first.set_scheme(KeymapScheme::PotPlayer));
        let stored = std::fs::read(&path).unwrap();
        let before = second.clone();
        assert!(!second.set_scheme(KeymapScheme::MpvClassic));
        assert_eq!(second, before);
        assert_eq!(std::fs::read(&path).unwrap(), stored);
        std::fs::remove_file(&path).unwrap();
        assert!(!first.set_scheme(KeymapScheme::Iina));
        assert!(!first.is_write_blocked());
        assert!(!path.exists());
        assert!(second.set_scheme(KeymapScheme::MpvClassic));
        assert_eq!(Keymap::load_from(&path), second);
    }

    #[test]
    fn keymap_import_disk_write_failure_returns_io_error_and_preserves_memory() {
        let dir = TestDir::new("keymap-write-fail");
        let target = dir.join("keymap.json");
        let mut km = Keymap::load_from(&target);
        km.set_scheme(KeymapScheme::MpvClassic);
        bind(&mut km, "toggle_favorite", Replace(None), "shift-f");
        let prior_scheme = km.scheme;
        let prior_overrides = km.overrides.clone();

        // Replace backing file with a directory so atomic_write fails with an I/O error.
        std::fs::remove_file(&target).unwrap();
        std::fs::create_dir_all(&target).unwrap();

        let payload = r#"{"scheme":"iina","overrides":{"toggle_loop":"m"}}"#;
        let err = km
            .import_json(payload)
            .expect_err("unwritable keymap target must fail closed");
        assert!(matches!(err, KeymapImportError::Io(_)));
        assert!(!km.is_write_blocked());
        assert_eq!(km.scheme, prior_scheme);
        assert_eq!(km.overrides, prior_overrides);

        // Repeated I/O failure on a directory target stays `Io` (not permanently write-blocked),
        // and recovers cleanly once the obstruction is removed.
        assert!(matches!(
            km.import_json(payload),
            Err(KeymapImportError::Io(_))
        ));
        std::fs::remove_dir_all(&target).unwrap();
        assert_eq!(km.import_json(payload).unwrap(), 1);
        assert_eq!(km.scheme, KeymapScheme::Iina);
    }

    #[test]
    fn keymap_save_to_fails_closed_on_late_disk_corruption_or_future_unknown_field() {
        let dir = TestDir::new("keymap-late-corrupt");
        let path = dir.join("keymap.json");
        let mut km = Keymap::load_from(&path);
        bind(&mut km, "toggle_favorite", Replace(None), "shift-f");
        assert!(!km.is_write_blocked());

        // Corrupt the on-disk file AFTER startup load -> save must NOT overwrite and must latch block.
        let future_json = r#"{"scheme":"iina","overrides":{},"future_field":123}"#;
        std::fs::write(&path, future_json).unwrap();
        let err = km.save_to(&path).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(km.is_write_blocked());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), future_json);

        // Late corruption discovered during `import_json` immediately returns `WriteBlocked`.
        let mut live_import = Keymap::load_from(&dir.join("keymap-late-import.json"));
        bind(
            &mut live_import,
            "toggle_favorite",
            Replace(None),
            "shift-f",
        );
        std::fs::write(dir.join("keymap-late-import.json"), future_json).unwrap();
        assert!(matches!(
            live_import.import_json(r#"{"scheme":"mpv_classic","overrides":{}}"#),
            Err(KeymapImportError::WriteBlocked)
        ));
        assert!(live_import.is_write_blocked());
        assert_eq!(
            std::fs::read_to_string(dir.join("keymap-late-import.json")).unwrap(),
            future_json
        );

        // Subsequent mutations remain blocked.
        bind(&mut km, "toggle_loop", Replace(None), "m");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), future_json);

        // Duplicate keys on disk also fail closed at load_from.
        let dup_path = dir.join("keymap-dup.json");
        std::fs::write(
            &dup_path,
            r#"{"scheme":"iina","scheme":"mpv_classic","overrides":{}}"#,
        )
        .unwrap();
        assert!(Keymap::load_from(&dup_path).is_write_blocked());
    }

    #[test]
    fn pending_profile_restore_arms_restore_conflict_on_keymap_load() {
        let dir = TestDir::new("keymap-restore-pending");
        let path = dir.join("keymap.json");
        std::fs::write(&path, r#"{"scheme":"iina","overrides":{}}"#).unwrap();
        std::fs::write(crate::profile_restore::journal_path(&path), b"{}").unwrap();

        let km = Keymap::load_from(&path);
        assert!(km.is_write_blocked());
        assert!(km.has_restore_conflict());
        assert_eq!(km.scheme, KeymapScheme::default());
        assert_eq!(
            km.save_to(&path).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn hold_speed_boost_is_unbound_by_default_and_rebindable_without_conflict() {
        let entry = find_action("hold_speed_boost").expect("hold_speed_boost action registered");
        assert_eq!(entry.category, super::ActionCategory::Playback);
        assert_eq!(entry.scope_mask(), 0b0011);
        for &scheme in KeymapScheme::ALL {
            assert_eq!(entry.key_for_scheme(scheme), "");
        }
        assert!(entry.gpui_contexts("").is_empty());
        assert_eq!(
            entry.gpui_contexts("d"),
            &["Viewport && media == video", "Viewport && media == audio"]
        );

        let dir = TestDir::new("keymap-hold-speed-boost");
        let path = dir.join("keymap.json");
        let mut km = Keymap::load_from(&path);
        assert_eq!(km.effective_key("hold_speed_boost"), "");
        assert!(!km.is_overridden("hold_speed_boost"));

        // Under IrisDefault, `d` has no conflict in video/audio scope and binds cleanly.
        assert_eq!(conflicts(&km, "hold_speed_boost", "d", MAC), []);
        assert!(bind(&mut km, "hold_speed_boost", Replace(None), "d"));
        assert_eq!(km.effective_key("hold_speed_boost"), "d");
        assert!(km.is_overridden("hold_speed_boost"));

        // Persists across disk reload.
        let reloaded = Keymap::load_from(&path);
        assert_eq!(reloaded.effective_key("hold_speed_boost"), "d");

        // Under PotPlayer, `d` is default `frame_back`, so binding `d` reports the conflict cleanly.
        let pot_km = Keymap {
            scheme: KeymapScheme::PotPlayer,
            ..Keymap::default()
        };
        assert_eq!(
            conflicts(&pot_km, "hold_speed_boost", "d", MAC),
            [ConflictTarget::Action("frame_back")]
        );

        // Unbinding or resetting an action with no scheme default removes the override cleanly.
        assert!(km.unbind("hold_speed_boost"));
        assert_eq!(km.effective_key("hold_speed_boost"), "");
        assert!(!km.is_overridden("hold_speed_boost"));

        assert!(bind(&mut km, "hold_speed_boost", Replace(None), "shift-d"));
        assert!(km.reset_binding("hold_speed_boost"));
        assert_eq!(km.effective_key("hold_speed_boost"), "");
        assert!(!km.is_overridden("hold_speed_boost"));
    }

    #[test]
    fn toggle_stats_hud_binds_shift_i_with_zero_conflicts_across_all_schemes() {
        let entry = find_action("toggle_stats_hud").expect("toggle_stats_hud action registered");
        assert_eq!(entry.category, super::ActionCategory::Window);
        assert_eq!(entry.context, "Viewport");
        assert_eq!(entry.scope_mask(), super::SCOPE_ALL);
        for &scheme in KeymapScheme::ALL {
            assert_eq!(entry.key_for_scheme(scheme), "shift-i");
            let km = Keymap {
                scheme,
                ..Keymap::default()
            };
            assert_eq!(km.effective_key("toggle_stats_hud"), "shift-i");
            for is_macos in [true, false] {
                assert_eq!(
                    conflicts(&km, entry.id, "shift-i", is_macos),
                    [],
                    "toggle_stats_hud conflict in {scheme:?} (macos={is_macos})"
                );
                assert_eq!(
                    entry.gpui_contexts_for_os("shift-i", is_macos),
                    &["Viewport"]
                );
            }
        }
        assert_eq!(format_keystroke_display("shift-i", false), "Shift+I");
        assert_eq!(format_keystroke_display("shift-i", true), "⇧I");
    }

    #[test]
    fn scheme_defaults_never_rewrite_secondary_bindings_on_reload_or_import() {
        let dir = TestDir::new("keymap-scheme-extras");
        let file = dir.join("keymap.json");
        for (action, extra, temporary) in [
            ("frame_back", "d", KeymapScheme::PotPlayer),
            ("ui_size_up", "alt-9", KeymapScheme::MpvClassic),
        ] {
            let mut km = Keymap::default();
            assert!(bind(&mut km, action, Add, extra));
            let original = km.effective_keys(action);
            assert_eq!(original.len(), 2);
            assert!(km.set_scheme(temporary));
            assert_eq!(km.effective_keys(action), [extra]);
            km.save_to(&file).unwrap();
            let mut imported = Keymap::default();
            imported.import_json(&km.export_json().unwrap()).unwrap();
            // Changing a disk-backed copy's scheme also rewrites its file.
            // Exercise replacement on the temporary scheme before switching back.
            let mut edited = Keymap::load_from(&file);
            assert_eq!(edited.scheme, temporary);
            assert!(bind(
                &mut edited,
                action,
                Replace(Some(extra.into())),
                "alt-5"
            ));
            assert_eq!(Keymap::load_from(&file).effective_keys(action), ["alt-5"]);

            assert!(imported.set_scheme(KeymapScheme::IrisDefault));
            assert_eq!(imported.effective_keys(action), original);
            km.save_to(&file).unwrap();
            let mut reloaded = Keymap::load_from(&file);
            assert!(reloaded.set_scheme(KeymapScheme::IrisDefault));
            assert_eq!(Keymap::load_from(&file).effective_keys(action), original);

            for key in ["alt-7", "alt-8", "alt-6"] {
                assert!(bind(&mut km, action, Add, key));
            }
            km.save_to(&file).unwrap();
            assert_eq!(
                Keymap::load_from(&file).effective_keys(action),
                [extra, "alt-7", "alt-8", "alt-6"]
            );
        }
    }

    #[test]
    fn resetting_a_recorded_slot_rejects_stale_replacements_and_preserves_conflicts() {
        let dir = TestDir::new("keymap-stale-replacement");
        let file = dir.join("keymap.json");
        let mut km = Keymap::load_from(&file);

        assert!(bind(&mut km, "seek_back", Replace(None), "alt-9"));
        assert_eq!(
            conflicts(&km, "seek_back", "a", MAC),
            [ConflictTarget::Action("cycle_audio")]
        );
        assert!(km.reset_binding("seek_back"));
        assert!(!bind(
            &mut km,
            "seek_back",
            Replace(Some("alt-9".into())),
            "alt-8"
        ));
        assert!(!bind(
            &mut km,
            "seek_back",
            Replace(Some("alt-9".into())),
            "a"
        ));
        assert_eq!(km.effective_keys("seek_back"), ["left"]);
        assert_eq!(km.effective_keys("cycle_audio"), ["a"]);
        assert_eq!(Keymap::load_from(&file), km);
    }

    #[test]
    fn reclaiming_a_shadowed_scheme_default_persists_the_recorded_binding() {
        let dir = TestDir::new("keymap-reclaim-default");

        for replace in [false, true] {
            let file = dir.join(if replace { "replace.json" } else { "add.json" });
            let mut km = Keymap::load_from(&file);
            assert!(bind(&mut km, "seek_forward", Add, "d"));
            if replace {
                assert!(bind(&mut km, "frame_back", Add, "alt-7"));
            }
            assert!(km.set_scheme(KeymapScheme::PotPlayer));
            assert_eq!(
                conflicts(&km, "frame_back", "d", MAC),
                [ConflictTarget::Action("seek_forward")]
            );
            if replace {
                assert_eq!(km.effective_keys("frame_back"), ["alt-7"]);
                assert!(bind(
                    &mut km,
                    "frame_back",
                    Replace(Some("alt-7".into())),
                    "d"
                ));
            } else {
                assert!(km.effective_keys("frame_back").is_empty());
                assert!(bind(&mut km, "frame_back", Add, "d"));
            }
            let mut reloaded = Keymap::load_from(&file);
            assert_eq!(
                reloaded.effective_keys_in_scope("seek_forward", super::SCOPE_VIDEO),
                ["right"]
            );
            assert_eq!(
                reloaded.effective_keys_in_scope("seek_forward", super::SCOPE_AUDIO),
                ["right", "d"]
            );
            assert_eq!(reloaded.effective_keys("frame_back"), ["d"]);
            assert!(reloaded.set_scheme(KeymapScheme::IrisDefault));
            if replace {
                assert_eq!(reloaded.effective_keys("frame_back"), [",", "d"]);
            } else {
                assert_eq!(reloaded.effective_keys("frame_back"), ["d"]);
            }
        }
    }

    #[test]
    fn multi_binding_persistence_dedup_promotion_cap_and_conflicts() {
        let dir = TestDir::new("keymap-multibind");
        let file = dir.join("keymap.json");

        // 1. Existing on-disk `keymap.json` WITHOUT `extra_bindings` loads cleanly without errors.
        std::fs::write(
            &file,
            r#"{"scheme":"iris_default","overrides":{"toggle_loop":"k"}}"#,
        )
        .unwrap();
        let mut km = Keymap::load_from(&file);
        assert!(!km.is_write_blocked());
        assert_eq!(km.effective_keys("toggle_loop"), vec!["k"]);
        assert_eq!(km.effective_keys("seek_forward"), vec!["right"]);
        assert!(km.extra_bindings.is_empty());
        // Serializing without extra bindings omits `extra_bindings` field.
        assert!(!km.export_json().unwrap().contains("extra_bindings"));

        // 2. Add secondary binding `d` to `seek_forward` (`[right, d]`) and `a` to `seek_back`.
        assert!(bind(&mut km, "seek_forward", Add, "d"));
        assert_eq!(km.effective_keys("seek_forward"), vec!["right", "d"]);
        assert_eq!(km.effective_key("seek_forward"), "right");
        assert!(km.is_overridden("seek_forward"));
        assert!(km.has_overrides());
        assert_eq!(km.custom_target_count(), 2);

        // Duplicate or reserved extra bindings are ignored/rejected cleanly.
        assert!(bind(&mut km, "seek_forward", Add, "ArrowRight"));
        assert_eq!(km.effective_keys("seek_forward"), vec!["right", "d"]);
        assert!(!bind(&mut km, "seek_forward", Add, "escape"));
        assert!(!bind(&mut km, "seek_forward", Add, "secondary-i"));

        // Enforce MAX_BINDINGS_PER_ACTION = 4 cap.
        assert!(bind(&mut km, "seek_forward", Add, "alt-d"));
        assert!(bind(&mut km, "seek_forward", Add, "shift-d"));
        assert_eq!(
            km.effective_keys("seek_forward").len(),
            super::MAX_BINDINGS_PER_ACTION
        );
        assert!(!bind(&mut km, "seek_forward", Add, "ctrl-alt-d"));

        // 3. Conflict detection checks BOTH primary and extra bindings across actions, presets, plugins.

        assert_eq!(
            conflicts(&km, "toggle_mute", "d", MAC),
            [ConflictTarget::Action("seek_forward")]
        );
        assert_eq!(
            conflicts(&km, "toggle_mute", "shift-d", MAC),
            [ConflictTarget::Action("seek_forward")]
        );
        assert!(bind(&mut km, "preset:cinema", Add, "alt-1"));
        assert!(bind(&mut km, "preset:cinema", Add, "alt-2"));
        assert_eq!(
            km.bindings().preset_bindings(),
            vec![("cinema", "alt-1"), ("cinema", "alt-2")]
        );
        assert_eq!(
            conflicts(&km, "toggle_mute", "alt-2", MAC),
            [ConflictTarget::Preset("cinema".into())]
        );
        assert!(bind(&mut km, "plugin:iris.guides:thirds", Add, "alt-3"));
        assert!(bind(&mut km, "plugin:iris.guides:thirds", Add, "alt-4"));
        assert_eq!(
            km.bindings().plugin_bindings(),
            vec![
                ("iris.guides", "thirds", "alt-3"),
                ("iris.guides", "thirds", "alt-4"),
            ]
        );
        assert_eq!(
            conflicts(&km, "toggle_mute", "alt-4", MAC),
            [ConflictTarget::Plugin("iris.guides:thirds".into())]
        );

        // 4. Disk save/load and export/import JSON round-trip preserve `extra_bindings`.
        let reloaded = Keymap::load_from(&file);
        assert_eq!(
            reloaded.effective_keys("seek_forward"),
            vec!["right", "d", "alt-d", "shift-d"]
        );
        assert_eq!(
            reloaded.bindings().preset_bindings(),
            km.bindings().preset_bindings()
        );
        assert_eq!(
            reloaded.bindings().plugin_bindings(),
            km.bindings().plugin_bindings()
        );

        let exported = km.export_json().unwrap();
        assert!(exported.contains("extra_bindings"));
        let file2 = dir.join("keymap2.json");
        let mut km2 = Keymap::load_from(&file2);
        let imported_count = km2.import_json(&exported).unwrap();
        assert_eq!(imported_count, km.custom_target_count());
        assert_eq!(
            km2.effective_keys("seek_forward"),
            vec!["right", "d", "alt-d", "shift-d"]
        );
        assert_eq!(
            km2.bindings().preset_bindings(),
            km.bindings().preset_bindings()
        );

        // 5. Removing primary promotes the first extra binding to primary!
        assert!(km.remove_binding("seek_forward", "right"));
        assert_eq!(
            km.effective_keys("seek_forward"),
            vec!["d", "alt-d", "shift-d"]
        );
        assert_eq!(km.effective_key("seek_forward"), "d");
        // Removing an extra leaves primary and remaining extras intact.
        assert!(km.remove_binding("seek_forward", "alt-d"));
        assert_eq!(km.effective_keys("seek_forward"), vec!["d", "shift-d"]);

        // Replacing a specific extra slot updates in-place; replacing with primary deduplicates.
        assert!(bind(
            &mut km,
            "seek_forward",
            Replace(Some("shift-d".into())),
            "right"
        ));
        assert_eq!(km.effective_keys("seek_forward"), vec!["d", "right"]);
        assert!(bind(
            &mut km,
            "seek_forward",
            Replace(Some("right".into())),
            "d"
        ));
        assert_eq!(km.effective_keys("seek_forward"), vec!["d"]);
        assert!(!km.extra_bindings.contains_key("seek_forward"));

        // 6. Confirmed additions take over only the selected extra or primary slot.
        // A narrower claim leaves the preset extra active outside audio/video.
        assert!(bind(&mut km, "seek_forward", Add, "alt-2"));
        assert_eq!(km.effective_keys("seek_forward"), vec!["d", "alt-2"]);
        assert_eq!(
            km.effective_keys_in_scope("preset:cinema", super::SCOPE_VIDEO),
            ["alt-1"]
        );
        assert_eq!(
            km.effective_keys_in_scope("preset:cinema", super::SCOPE_IMAGE),
            ["alt-1", "alt-2"]
        );
        // The same rule applies to plugin primaries.
        assert!(bind(&mut km, "seek_forward", Add, "alt-3"));
        assert_eq!(
            km.effective_keys("seek_forward"),
            vec!["d", "alt-2", "alt-3"]
        );
        assert_eq!(
            km.effective_keys_in_scope("plugin:iris.guides:thirds", super::SCOPE_VIDEO),
            ["alt-4"]
        );
        // A custom extra can also shadow the sole scheme default of another action.
        assert!(bind(&mut km, "seek_forward", Add, "m"));
        assert_eq!(
            km.effective_keys("seek_forward"),
            vec!["d", "alt-2", "alt-3", "m"]
        );
        assert!(km.effective_keys("toggle_mute").is_empty());

        // 7. `reset_binding` and `reset_all` clear both `overrides` and `extra_bindings`.
        assert!(km.reset_binding("seek_forward"));
        assert_eq!(km.effective_keys("seek_forward"), vec!["right"]);
        assert!(!km.is_overridden("seek_forward"));
        assert!(km.reset_all());
        assert!(!km.has_overrides());
        assert!(km.extra_bindings.is_empty());
        assert!(km.overrides.is_empty());
    }

    #[test]
    fn held_key_matches_aliases_shifted_symbols_and_modifiers() {
        use super::HeldKey;
        let right = HeldKey::bare("right");
        assert!(right.matches_key_up("right"));
        assert!(right.matches_key_up("ArrowRight"));
        assert!(!right.matches_key_up("left"));
        assert!(HeldKey::bare("space").matches_key_up(" "));
        assert!(HeldKey::bare("enter").matches_key_up("Return"));
        assert!(HeldKey::from_parts("k", false, false, false, true).matches_key_up("command"));
        assert!(!HeldKey::from_parts("ArrowRight", false, false, false, false).has_modifiers());
        for glyph in super::SHIFTED_KEYS.chars() {
            let symbol = glyph.to_string();
            let base =
                super::punctuation_equivalent(&symbol, super::SHIFTED_KEYS, super::UNSHIFTED_KEYS)
                    .unwrap();
            let held = HeldKey::from_parts(&symbol, false, false, false, false);
            assert!(held.matches_key_up(base) && held.matches_key_up("shift"));
            assert!(HeldKey::bare(base).matches_key_up(&symbol));
        }
        assert!(!right.matches_modifiers_released(false, false, false, false));

        let shifted = HeldKey::from_parts("d", true, false, false, false);
        assert!(shifted.matches_key_up("d"));
        assert!(shifted.matches_key_up("D"));
        assert!(shifted.matches_key_up("shift"));
        assert!(!shifted.matches_key_up("control"));
        assert!(shifted.matches_modifiers_released(false, false, false, false));
        assert!(!shifted.matches_modifiers_released(true, false, false, false));

        let bang = HeldKey::from_parts("!", false, false, false, false);
        assert!(bang.matches_key_up("!"));
        assert!(bang.matches_key_up("1"));
        assert!(bang.matches_key_up("shift"));
        assert!(bang.matches_modifiers_released(false, false, false, false));

        let chord = HeldKey::from_parts("d", false, true, false, false);
        assert!(chord.matches_key_up("ctrl"));
        assert!(chord.matches_key_up("control"));
        assert!(chord.matches_modifiers_released(false, false, false, false));
        assert!(!chord.matches_modifiers_released(false, true, false, false));
    }

    #[test]
    fn unmodified_single_key_classifies_bare_keys_vs_modifiers_and_shifted_symbols() {
        assert_eq!(
            super::unmodified_single_key("right").as_deref(),
            Some("right")
        );
        assert_eq!(
            super::unmodified_single_key("ArrowRight").as_deref(),
            Some("right")
        );
        assert_eq!(super::unmodified_single_key("d").as_deref(), Some("d"));
        assert_eq!(super::unmodified_single_key("=").as_deref(), Some("="));
        assert_eq!(super::unmodified_single_key("shift-d"), None);
        assert_eq!(super::unmodified_single_key("D"), None);
        assert_eq!(super::unmodified_single_key("ctrl-d"), None);
        assert_eq!(super::unmodified_single_key("alt-right"), None);
        assert_eq!(super::unmodified_single_key("secondary-right"), None);
        assert_eq!(super::unmodified_single_key("+"), None);
        assert_eq!(super::unmodified_single_key("!"), None);
        assert_eq!(super::unmodified_single_key(""), None);
    }

    #[test]
    fn photo_trash_binds_delete_in_image_viewport_without_conflicts_or_typing_leaks() {
        let entry = find_action("photo_trash").expect("photo_trash action registered");
        assert_eq!(entry.category, super::ActionCategory::Photo);
        assert_eq!(entry.context, "Viewport && media == image");
        assert_eq!(entry.scope_mask(), 0b0100);
        for &scheme in KeymapScheme::ALL {
            let km = Keymap {
                scheme,
                ..Keymap::default()
            };
            assert_eq!(km.effective_key("photo_trash"), "delete");
            for is_macos in [true, false] {
                assert_eq!(conflicts(&km, "photo_trash", "delete", is_macos), []);
                assert_eq!(
                    entry.gpui_contexts_for_os("delete", is_macos),
                    &["Viewport && media == image"]
                );
                assert!(!safe_while_typing(
                    &canonicalize_for_host("delete", is_macos).unwrap(),
                    is_macos
                ));
            }
        }
        assert_eq!(format_keystroke_display("delete", false), "Del");
        assert_eq!(format_keystroke_display("delete", true), "⌦");
    }
}
