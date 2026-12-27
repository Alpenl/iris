//! Customizable keyboard shortcut schemes, `!TextInput` typing safety firewall,
//! conflict detection, and per-action/preset/plugin key bindings (`keymap.json`).

mod catalog;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs_util;
use crate::text::{has_control_or_bidi, is_control_or_bidi};
use crate::write_guard::{WriteGuard, commit_shadow_write, save_fail_closed_json};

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

/// Semantic owner of an existing conflicting shortcut binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictTarget {
    Reserved(&'static str),
    Action(&'static str),
    Preset(String),
    Plugin(String),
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
    if let Some(p) = std::env::var_os("IRIS_KEYMAP") {
        return Some(PathBuf::from(p));
    }
    fs_util::data_dir().map(|d| d.join("keymap.json"))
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
    let mut spec = String::new();
    for (on, prefix) in [
        (
            if is_macos {
                modifiers_cmd
            } else {
                modifiers_ctrl
            },
            "secondary-",
        ),
        (modifiers_cmd && !is_macos, "cmd-"),
        (modifiers_ctrl && is_macos, "ctrl-"),
        (modifiers_alt, "alt-"),
        (modifiers_shift, "shift-"),
    ] {
        if on {
            spec.push_str(prefix);
        }
    }
    spec.push_str(key);
    canonical_binding(&spec)
}

#[derive(Default)]
struct ModFlags {
    cmd: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
    secondary: bool,
    explicit_ctrl: bool,
}

fn parse_mod_flags(mods: Option<&str>) -> Option<ModFlags> {
    let mut flags = ModFlags::default();
    let Some(prefix) = mods else {
        return Some(flags);
    };
    for m in prefix.split('-') {
        if m.eq_ignore_ascii_case("secondary") {
            flags.secondary = true;
            flags.ctrl = true;
        } else if m.eq_ignore_ascii_case("cmd")
            || m.eq_ignore_ascii_case("command")
            || m.eq_ignore_ascii_case("platform")
            || m.eq_ignore_ascii_case("super")
            || m.eq_ignore_ascii_case("meta")
            || m.eq_ignore_ascii_case("win")
        {
            flags.cmd = true;
        } else if m.eq_ignore_ascii_case("ctrl") || m.eq_ignore_ascii_case("control") {
            flags.ctrl = true;
            flags.explicit_ctrl = true;
        } else if m.eq_ignore_ascii_case("alt") || m.eq_ignore_ascii_case("option") {
            flags.alt = true;
        } else if m.eq_ignore_ascii_case("shift") {
            flags.shift = true;
        } else {
            return None;
        }
    }
    Some(flags)
}

fn normalize_key_cow(raw: &str) -> Option<Cow<'_, str>> {
    if raw.is_empty()
        || (raw.as_bytes().contains(&b'-') && raw != "-")
        || raw
            .chars()
            .any(|c| c.is_whitespace() || is_control_or_bidi(c))
    {
        return None;
    }
    // Reject bare modifier tokens and map common key aliases without heap allocation.
    if raw.eq_ignore_ascii_case("shift")
        || raw.eq_ignore_ascii_case("control")
        || raw.eq_ignore_ascii_case("ctrl")
        || raw.eq_ignore_ascii_case("alt")
        || raw.eq_ignore_ascii_case("option")
        || raw.eq_ignore_ascii_case("cmd")
        || raw.eq_ignore_ascii_case("command")
        || raw.eq_ignore_ascii_case("platform")
        || raw.eq_ignore_ascii_case("super")
        || raw.eq_ignore_ascii_case("meta")
        || raw.eq_ignore_ascii_case("win")
        || raw.eq_ignore_ascii_case("capslock")
        || raw.eq_ignore_ascii_case("fn")
        || raw.eq_ignore_ascii_case("function")
        || raw.eq_ignore_ascii_case("secondary")
    {
        return None;
    }
    if raw.eq_ignore_ascii_case("esc") {
        return Some(Cow::Borrowed("escape"));
    }
    if raw.eq_ignore_ascii_case("return") {
        return Some(Cow::Borrowed("enter"));
    }
    if raw.eq_ignore_ascii_case("pgup") {
        return Some(Cow::Borrowed("pageup"));
    }
    if raw.eq_ignore_ascii_case("pgdn") {
        return Some(Cow::Borrowed("pagedown"));
    }
    if raw.eq_ignore_ascii_case("del") {
        return Some(Cow::Borrowed("delete"));
    }
    if raw.eq_ignore_ascii_case("ins") {
        return Some(Cow::Borrowed("insert"));
    }
    if raw.eq_ignore_ascii_case("arrowleft") {
        return Some(Cow::Borrowed("left"));
    }
    if raw.eq_ignore_ascii_case("arrowright") {
        return Some(Cow::Borrowed("right"));
    }
    if raw.eq_ignore_ascii_case("arrowup") {
        return Some(Cow::Borrowed("up"));
    }
    if raw.eq_ignore_ascii_case("arrowdown") {
        return Some(Cow::Borrowed("down"));
    }
    if !raw.bytes().any(|b| b.is_ascii_uppercase()) {
        Some(Cow::Borrowed(raw))
    } else {
        Some(Cow::Owned(raw.to_ascii_lowercase()))
    }
}

fn parse_normalized_chord(spec: &str) -> Option<(ModFlags, Cow<'_, str>)> {
    let (mods, raw_key) = split_keystroke_parts(spec)?;
    let mut flags = parse_mod_flags(mods)?;
    let mut key = normalize_key_cow(raw_key)?;
    flags.shift |= raw_key.len() == 1 && raw_key.as_bytes()[0].is_ascii_uppercase();
    if flags.cmd || flags.ctrl || flags.alt {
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
    let (flags, key) = parse_normalized_chord(spec)?;
    let mut out = String::with_capacity(spec.len());
    for (on, prefix) in [
        (flags.secondary, "secondary-"),
        (flags.cmd, "cmd-"),
        (flags.ctrl && flags.explicit_ctrl, "ctrl-"),
        (flags.alt, "alt-"),
        (flags.shift, "shift-"),
    ] {
        if on {
            out.push_str(prefix);
        }
    }
    out.push_str(&key);
    Some(out)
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
        fn base(key: &str) -> Cow<'_, str> {
            if key == " " {
                return Cow::Borrowed("space");
            }
            if let Some(unshifted) = punctuation_equivalent(key, SHIFTED_KEYS, UNSHIFTED_KEYS) {
                return Cow::Borrowed(unshifted);
            }
            normalize_key_cow(key).unwrap_or(Cow::Borrowed(key))
        }
        base(&self.key) == base(raw)
            || (!raw.contains('-')
                && parse_mod_flags(Some(raw)).is_some_and(|m| {
                    (self.shift && m.shift)
                        || (self.control && m.ctrl)
                        || (self.alt && m.alt)
                        || (self.platform && m.cmd)
                }))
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
    let mut binding = canonical_binding(spec)?;
    if let Some((prefix, key)) = binding.rsplit_once("shift-")
        && let Some(glyph) = punctuation_equivalent(key, UNSHIFTED_KEYS, SHIFTED_KEYS)
    {
        binding.truncate(prefix.len());
        binding.push_str(glyph);
    }
    Some(binding)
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

fn reserved_for_chord(needle: &CanonicalChord<'_>, is_macos: bool) -> Option<&'static str> {
    let (primary, other) = if is_macos {
        (needle.cmd, needle.ctrl)
    } else {
        (needle.ctrl, needle.cmd)
    };
    if !primary && !other && !needle.alt && !needle.shift && needle.key == "escape" {
        return Some("exit_fullscreen");
    }
    if primary && !other {
        if !needle.alt && !needle.shift && needle.key == "i" {
            return Some("toggle_info");
        }
        if !needle.alt && needle.shift && needle.key == "p" {
            return Some("open_palette");
        }
        if needle.alt && needle.shift && needle.key == "r" {
            return Some("reset_appearance");
        }
    }
    None
}

fn reserved_for_os(keystroke: &str, is_macos: bool) -> Option<&'static str> {
    let needle = canonicalize_for_host(keystroke, is_macos)?;
    reserved_for_chord(&needle, is_macos)
}

/// Formats a GPUI keystroke string for UI badges and menus.
pub fn format_keystroke_display(spec: &str, is_macos: bool) -> String {
    let Some(chord) = canonicalize_for_host(spec, is_macos) else {
        return String::new();
    };
    let (has_cmd, has_ctrl, has_alt, has_shift) = (chord.cmd, chord.ctrl, chord.alt, chord.shift);
    let key_lower = chord.key.as_ref();
    let is_fkey = key_lower
        .strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n));
    let key_label: String = match key_lower {
        "space" => "Space".into(),
        "left" => "←".into(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        "enter" | "return" => if is_macos { "↩" } else { "Enter" }.into(),
        "escape" | "esc" => "Esc".into(),
        "backspace" => if is_macos { "⌫" } else { "Backspace" }.into(),
        "delete" => if is_macos { "⌦" } else { "Del" }.into(),
        "insert" => "Ins".into(),
        "tab" => "Tab".into(),
        "pageup" => "PgUp".into(),
        "pagedown" => "PgDn".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        other if other.len() == 1 || is_fkey => other.to_ascii_uppercase(),
        other => other.to_string(),
    };

    if is_macos {
        let mut out = String::new();
        for (on, sym) in [
            (has_ctrl, '⌃'),
            (has_alt, '⌥'),
            (has_shift, '⇧'),
            (has_cmd, '⌘'),
        ] {
            if on {
                out.push(sym);
            }
        }
        out.push_str(&key_label);
        out
    } else {
        let mut tokens: Vec<String> = [
            (has_ctrl, "Ctrl"),
            (has_alt, "Alt"),
            (has_shift, "Shift"),
            (has_cmd, "Win"),
        ]
        .into_iter()
        .filter(|&(on, _)| on)
        .map(|(_, t)| t.to_string())
        .collect();
        tokens.push(key_label);
        tokens.join("+")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
        ctrl: flags.explicit_ctrl || (flags.secondary && !is_macos),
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ValidatedKeymap {
    pub scheme: KeymapScheme,
    pub overrides: BTreeMap<String, String>,
    pub extra_bindings: BTreeMap<String, Vec<String>>,
}

impl ValidatedKeymap {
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
    if reserved_for_chord(&chord, is_macos).is_none()
        && !out.iter().any(|existing| {
            canonicalize_for_host(existing.as_ref(), is_macos).as_ref() == Some(&chord)
        })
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedKeymap {
    scheme: KeymapScheme,
    overrides: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    extra_bindings: BTreeMap<String, Vec<String>>,
}

impl PersistedKeymap {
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

            let mut seen_specs: Vec<String> = Vec::with_capacity(MAX_BINDINGS_PER_ACTION);
            if let Some(p) = primary_spec
                && !p.is_empty()
            {
                seen_specs.push(p.to_owned());
            }
            let mut promoted: Option<String> = None;
            let mut cleaned: Vec<String> = Vec::new();
            for raw_spec in raw_specs {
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
                if seen_specs.iter().any(|existing| {
                    canonicalize_for_host(existing, is_macos).as_ref() == Some(&chord)
                }) {
                    continue;
                }
                seen_specs.push(spec.clone());
                if promote && promoted.is_none() {
                    promoted = Some(spec);
                } else if cleaned.len() < max_extras {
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
            scheme: KeymapScheme::default(),
            overrides: BTreeMap::new(),
            extra_bindings: BTreeMap::new(),
            backing_path: Some(path.to_path_buf()),
            write_guard: WriteGuard::default(),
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
            |existing| self.to_persisted_json(existing),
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

    fn key_specs_in_scope(
        &self,
        id: &str,
        scope: u8,
        is_macos: bool,
    ) -> impl Iterator<Item = &str> {
        let active = scope == SCOPE_ALL || override_scope(id).is_none_or(|mask| mask & scope != 0);
        let primary = active.then(|| self.primary_key_in_scope(id, scope, is_macos));
        let extras = self.extra_bindings.get(id).filter(|_| active);
        primary
            .into_iter()
            .chain(extras.into_iter().flatten().map(String::as_str))
    }

    /// Returns the primary display key for `action_id` (first active binding, or `""`).
    pub fn effective_key(&self, action_id: &str) -> String {
        self.effective_key_in_scope(action_id, SCOPE_ALL)
    }

    /// The first binding active on the requested surface, including secondary keys
    /// when the scheme's primary is only available on a different surface.
    pub fn effective_key_in_scope(&self, action_id: &str, scope: u8) -> String {
        let is_macos = cfg!(target_os = "macos");
        self.key_specs_in_scope(action_id, scope, is_macos)
            .find(|spec| {
                !spec.is_empty()
                    && canonicalize_for_host(spec, is_macos)
                        .is_some_and(|chord| reserved_for_chord(&chord, is_macos).is_none())
            })
            .unwrap_or_default()
            .to_owned()
    }

    fn primary_key_raw(&self, target_id: &str, is_macos: bool) -> &str {
        self.primary_key_in_scope(target_id, SCOPE_ALL, is_macos)
    }

    fn primary_key_in_scope(&self, target_id: &str, scope: u8, is_macos: bool) -> &str {
        if let Some(custom) = self.overrides.get(target_id) {
            return custom;
        }
        let Some(entry) = find_action(target_id) else {
            return "";
        };
        let default = entry.key_for_scheme(self.scheme);
        if self.binding_scope_for_os(entry, default, is_macos) & scope == 0 {
            return "";
        }
        default
    }

    fn custom_claims<'a>(
        &'a self,
        owner: &str,
        chord: &CanonicalChord<'_>,
        is_macos: bool,
    ) -> impl Iterator<Item = (&'a str, u8)> {
        self.overrides
            .iter()
            .chain(
                self.extra_bindings
                    .iter()
                    .flat_map(|(id, keys)| keys.iter().map(move |key| (id, key))),
            )
            .filter(move |(id, key)| {
                id.as_str() != owner && canonicalize_for_host(key, is_macos).as_ref() == Some(chord)
            })
            .filter_map(|(id, _)| Some((id.as_str(), override_scope(id)?)))
    }

    // A custom chord only displaces the intersecting part of a scheme default.
    // Never persist this shadow as a user-requested unbind: changing schemes or
    // resetting the claimant must bring the original key back.
    fn binding_scope_for_os(&self, entry: &ActionEntry, key: &str, is_macos: bool) -> u8 {
        let mut scope = entry.scope_mask();
        if (!self.overrides.is_empty() || !self.extra_bindings.is_empty())
            && !self.overrides.contains_key(entry.id)
            && key == entry.key_for_scheme(self.scheme)
            && let Some(chord) = canonicalize_for_host(key, is_macos)
        {
            for (_, claimed) in self.custom_claims(entry.id, &chord, is_macos) {
                scope &= !claimed;
                if scope == 0 {
                    break;
                }
            }
        }
        scope
    }

    /// Narrow an existing GPUI predicate, preserving its focus and navigation guards.
    /// A broad Workspace/Viewport predicate must still work when no media is open.
    pub fn binding_context(
        &self,
        entry: &ActionEntry,
        key: &str,
        context: &'static str,
    ) -> Option<Cow<'static, str>> {
        let active = self.binding_scope_for_os(entry, key, cfg!(target_os = "macos"));
        if active == entry.scope_mask() {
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

    fn clear_conflicts(&mut self, target: &str, context: &str, spec: &str, is_macos: bool) -> bool {
        let Some(needle) = canonicalize_for_host(spec, is_macos) else {
            return false;
        };
        let target_mask = override_scope(target).unwrap_or_else(|| scope_mask_for_context(context));
        // Scheme defaults are resolved on read. Only explicit collisions need
        // an edit; removing an extra must not also disable a matching default.
        let conflicts: Vec<_> = self
            .custom_claims(target, &needle, is_macos)
            .filter(|(_, mask)| mask & target_mask != 0)
            .map(|(id, _)| id.to_owned())
            .collect();
        for id in conflicts {
            if self.overrides.contains_key(&id) {
                self.remove_key_from_target(&id, &needle, is_macos);
            } else {
                strip_matching_extra(&mut self.extra_bindings, &id, &needle, is_macos);
            }
        }
        true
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
        if existing.len() >= MAX_BINDINGS_PER_ACTION {
            return None;
        }
        if existing.is_empty() {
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
                self.apply_set_primary(target, existing[0].clone(), is_macos);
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

    fn mutate_target_binding(
        &mut self,
        target_id: &str,
        keystroke: &str,
        allow_empty_key: bool,
        force_context: Option<&str>,
        edit: impl FnOnce(&mut Self, &Self, &str, String, bool) -> Option<bool>,
    ) -> bool {
        let target = target_id.trim();
        if target.is_empty()
            || has_control_or_bidi(target)
            || (force_context.is_some() && override_scope(target).is_none())
        {
            return false;
        }
        let clean = if allow_empty_key && keystroke.trim().is_empty() {
            String::new()
        } else {
            let Some(spec) = canonical_binding(keystroke) else {
                return false;
            };
            if reserved_shortcut(&spec).is_some() {
                return false;
            }
            spec
        };
        let is_macos = cfg!(target_os = "macos");
        let mut next = self.clone();
        if let Some(ctx) = force_context
            && !next.clear_conflicts(target, ctx, &clean, is_macos)
        {
            return false;
        }
        match edit(&mut next, self, target, clean, is_macos) {
            None => false,
            Some(false) if force_context.is_none() => !self.is_write_blocked(),
            Some(_) => self
                .commit(self.scheme, next.overrides, next.extra_bindings)
                .is_ok(),
        }
    }

    pub fn set_binding(&mut self, target_id: &str, keystroke: String) -> bool {
        self.mutate_target_binding(
            target_id,
            &keystroke,
            true,
            None,
            |next, _, target, clean, is_macos| {
                next.apply_set_primary(target, clean, is_macos);
                Some(true)
            },
        )
    }

    /// Adds an additional key binding to `target_id` (or sets its primary binding if currently
    /// unbound), up to [`MAX_BINDINGS_PER_ACTION`]. Returns `false` if invalid, reserved,
    /// already at capacity, or cannot be saved.
    pub fn add_binding(&mut self, target_id: &str, keystroke: String) -> bool {
        self.mutate_target_binding(
            target_id,
            &keystroke,
            false,
            None,
            |next, before, target, clean, is_macos| {
                next.apply_add_binding(before, target, clean, is_macos)
            },
        )
    }

    /// Replaces one specific bound key (`old_key`) on `target_id` with `new_key` in place.
    /// Passing an empty `new_key` removes `old_key`.
    pub fn replace_binding(&mut self, target_id: &str, old_key: &str, new_key: String) -> bool {
        if new_key.trim().is_empty() {
            return self.remove_binding(target_id, old_key);
        }
        self.mutate_target_binding(
            target_id,
            &new_key,
            false,
            None,
            |next, before, target, clean, is_macos| {
                next.apply_replace_binding(before, target, old_key, clean, is_macos)
                    .then_some(true)
            },
        )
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

    pub fn unbind(&mut self, target_id: &str) -> bool {
        self.set_binding(target_id, String::new())
    }

    /// Binds `keystroke` as `target_id`'s primary binding, automatically removing any conflicting
    /// non-reserved key bindings in overlapping scopes (promoting extras on other targets).
    /// Returns `false` if `keystroke` is invalid, reserved, or cannot be saved.
    pub fn force_set_binding(&mut self, target_id: &str, context: &str, keystroke: String) -> bool {
        self.mutate_target_binding(
            target_id,
            &keystroke,
            false,
            Some(context),
            |next, _, target, clean, is_macos| {
                next.apply_set_primary(target, clean, is_macos);
                Some(true)
            },
        )
    }

    /// Adds `keystroke` as an additional binding on `target_id`, automatically removing any
    /// conflicting non-reserved key bindings in overlapping scopes (from either primary or extra
    /// slots on other targets).
    pub fn force_add_binding(&mut self, target_id: &str, context: &str, keystroke: String) -> bool {
        self.mutate_target_binding(
            target_id,
            &keystroke,
            false,
            Some(context),
            |next, before, target, clean, is_macos| {
                next.apply_add_binding(before, target, clean, is_macos)
            },
        )
    }

    /// Replaces `old_key` on `target_id` with `new_key`, automatically removing any conflicting
    /// non-reserved key bindings in overlapping scopes.
    pub fn force_replace_binding(
        &mut self,
        target_id: &str,
        context: &str,
        old_key: &str,
        new_key: String,
    ) -> bool {
        self.mutate_target_binding(
            target_id,
            &new_key,
            false,
            Some(context),
            |next, before, target, clean, is_macos| {
                next.apply_replace_binding(before, target, old_key, clean, is_macos)
                    .then_some(true)
            },
        )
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
            crate::bounded_json::decode::<PersistedKeymap>(text.as_bytes(), MAX_KEYMAP_JSON_BYTES)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        }
        let payload = PersistedKeymap {
            scheme: self.scheme,
            overrides: self.overrides.clone(),
            extra_bindings: self.extra_bindings.clone(),
        };
        let json = serde_json::to_string_pretty(&payload).map_err(std::io::Error::other)?;
        if json.len() > MAX_KEYMAP_JSON_BYTES {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        Ok(json)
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

    /// Applies pre-validated scheme, overrides, and extra bindings, persisting to `keymap.json`
    /// BEFORE mutating in-memory state. Returns `WriteBlocked` if the backing file failed to
    /// load, or `Io` if persisting fails (leaving prior in-memory bindings untouched).
    fn commit(
        &mut self,
        scheme: KeymapScheme,
        overrides: BTreeMap<String, String>,
        extra_bindings: BTreeMap<String, Vec<String>>,
    ) -> Result<usize, KeymapImportError> {
        if self.is_write_blocked() {
            return Err(KeymapImportError::WriteBlocked);
        }
        let next = commit_shadow_write(&self.write_guard, |candidate_guard| {
            let next = Self {
                scheme,
                overrides,
                extra_bindings,
                backing_path: self.backing_path.clone(),
                write_guard: candidate_guard.clone(),
            };
            let saved = match next.persistence_path() {
                Some(path) => next.save_to(&path),
                None => next.export_json().map(drop),
            };
            if let Err(err) = saved {
                candidate_guard.merge_from(&next.write_guard);
                if next.is_write_blocked() {
                    log::warn!(
                        "keymap save blocked by unreadable or incompatible disk file: {err}"
                    );
                    return Err(KeymapImportError::WriteBlocked);
                }
                if err.kind() == std::io::ErrorKind::FileTooLarge {
                    return Err(KeymapImportError::TooLarge);
                }
                log::error!("saving keymap failed: {err}");
                return Err(KeymapImportError::Io(err));
            }
            Ok(next)
        })?;
        let count = next.custom_target_count();
        self.scheme = next.scheme;
        self.overrides = next.overrides;
        self.extra_bindings = next.extra_bindings;
        Ok(count)
    }

    pub fn import_json(&mut self, raw: &str) -> Result<usize, KeymapImportError> {
        let validated = Self::validate_import_json(raw)?;
        self.commit(
            validated.scheme,
            validated.overrides,
            validated.extra_bindings,
        )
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

    fn custom_target_keys<'a>(&'a self, id: &'a str, is_macos: bool) -> Vec<&'a str> {
        let mut out = Vec::new();
        if let Some(primary) = self.overrides.get(id) {
            push_unique_host_key(&mut out, primary, is_macos, |s| s);
        }
        if let Some(extras) = self.extra_bindings.get(id) {
            for spec in extras {
                push_unique_host_key(&mut out, spec, is_macos, |s| s);
            }
        }
        out
    }

    fn bindings_with_prefix<'a, T: 'a, R>(
        &'a self,
        parse_id: impl Fn(&'a str) -> Option<T>,
        mut map_pair: impl FnMut(&T, &'a str) -> R,
    ) -> Vec<R> {
        let is_macos = cfg!(target_os = "macos");
        let ids: BTreeSet<&str> = self
            .overrides
            .keys()
            .chain(self.extra_bindings.keys())
            .map(String::as_str)
            .collect();
        let mut out = Vec::new();
        for id in ids {
            if let Some(parsed) = parse_id(id) {
                for key in self.custom_target_keys(id, is_macos) {
                    out.push(map_pair(&parsed, key));
                }
            }
        }
        out
    }

    pub fn preset_bindings(&self) -> Vec<(&str, &str)> {
        self.bindings_with_prefix(preset_target, |&preset_id, key| (preset_id, key))
    }

    pub fn plugin_bindings(&self) -> Vec<(&str, &str, &str)> {
        self.bindings_with_prefix(plugin_target, |&(plugin_id, cmd_id), key| {
            (plugin_id, cmd_id, key)
        })
    }

    pub fn find_conflict(
        &self,
        context: &str,
        keystroke: &str,
        ignore_id: &str,
    ) -> Option<ConflictTarget> {
        self.find_conflict_for_os(context, keystroke, ignore_id, cfg!(target_os = "macos"))
    }

    fn find_conflict_for_os(
        &self,
        context: &str,
        keystroke: &str,
        ignore_id: &str,
        is_macos: bool,
    ) -> Option<ConflictTarget> {
        let needle = canonicalize_for_host(keystroke, is_macos)?;
        if let Some(id) = reserved_for_chord(&needle, is_macos) {
            return Some(ConflictTarget::Reserved(id));
        }
        let target_mask =
            override_scope(ignore_id).unwrap_or_else(|| scope_mask_for_context(context));

        for entry in ACTIONS {
            if entry.id == ignore_id || (entry.scope_mask() & target_mask) == 0 {
                continue;
            }
            if self
                .effective_keys_for_os(entry.id, target_mask, is_macos)
                .iter()
                .any(|key| canonicalize_for_host(key, is_macos).as_ref() == Some(&needle))
            {
                return Some(ConflictTarget::Action(entry.id));
            }
        }

        let custom_ids: BTreeSet<&str> = self
            .overrides
            .keys()
            .chain(self.extra_bindings.keys())
            .map(String::as_str)
            .filter(|&id| id != ignore_id && find_action(id).is_none())
            .collect();
        for id in custom_ids {
            let matches = self
                .custom_target_keys(id, is_macos)
                .into_iter()
                .any(|spec| canonicalize_for_host(spec, is_macos).as_ref() == Some(&needle));
            if matches {
                if let Some(preset_id) = preset_target(id) {
                    return Some(ConflictTarget::Preset(preset_id.to_string()));
                }
                if let Some((plugin, command)) = plugin_target(id) {
                    return Some(ConflictTarget::Plugin(format!("{plugin}:{command}")));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ACTIONS, ConflictTarget, Keymap, KeymapImportError, KeymapScheme, RESERVED_SHORTCUTS,
        canonical_binding, canonicalize_for_host, effective_gpui_context,
        effective_gpui_context_for_os, find_action, format_keystroke_display,
        normalize_gpui_keystroke, os_reserved_window_shortcut, reserved_for_os, safe_while_typing,
    };
    use crate::test_util::TestDir;
    use std::collections::BTreeMap;

    #[test]
    fn photo_rating_defaults_and_mpv_scheme_bindings() {
        let mut km = Keymap::default();
        assert_eq!(km.effective_key("rate_photo_1"), "1");
        assert_eq!(km.effective_key("clear_photo_rating"), "x");
        let image = "Viewport && media == image";
        assert_eq!(
            km.find_conflict(image, "1", "photo_next"),
            Some(ConflictTarget::Action("rate_photo_1"))
        );
        km.set_binding("toggle_pause", "1".into()); // Disjoint audio/video scope.
        assert_eq!(km.effective_key("rate_photo_1"), "1");
        km.unbind("rate_photo_1");
        assert!(km.find_conflict(image, "1", "photo_next").is_none());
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
        let image = "Viewport && media == image";
        km.import_json(r#"{
            "scheme":"iris_default",
            "overrides":{"retired_action":"2","preset:":"2","plugin:broken":"2","plugin::cmd":"2","plugin:demo:":"2","plugin:demo\u202e:cmd":"2","toggle_loop":"m\u202e"}
        }"#).unwrap();
        let original = km.overrides.clone();
        assert_eq!(original.len(), 5);
        assert!(!original.keys().any(|id| id.contains('\u{202e}')));
        assert!(!original.values().any(|spec| spec.contains('\u{202e}')));
        assert!(km.preset_bindings().is_empty() && km.plugin_bindings().is_empty());
        assert_eq!(km.effective_key("rate_photo_2"), "2");
        assert_eq!(km.find_conflict(image, "2", "rate_photo_2"), None);
        assert!(!km.force_set_binding("retired_action", image, "2".into()));
        assert!(km.force_set_binding("rate_photo_2", image, "2".into()));
        km.reset_binding("rate_photo_2");
        assert_eq!(Keymap::load_from(&file).overrides, original);

        assert!(!km.set_binding("plugin:demo\u{202e}:cmd", "m".into()));
        assert!(!km.set_binding("plugin:demo:cmd", "m\u{202e}".into()));

        for (target, conflict) in [
            ("preset:photo", ConflictTarget::Preset("photo".into())),
            ("plugin:demo:cmd", ConflictTarget::Plugin("demo:cmd".into())),
        ] {
            km.set_binding(target, "2".into());
            assert_eq!(km.effective_key("rate_photo_2"), "");
            assert_eq!(km.find_conflict(image, "2", "rate_photo_2"), Some(conflict));
            km.reset_binding(target);
            assert_eq!(km.effective_key("rate_photo_2"), "2");
        }
    }

    #[test]
    fn builtin_schemes_have_zero_conflicts_and_lock_text_input_firewall() {
        assert_eq!(ACTIONS.len(), 100);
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
                    if entry.id == "hold_speed_boost"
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
                    assert_eq!(
                        km.find_conflict_for_os(entry.context, &key, entry.id, is_macos),
                        None
                    );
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
                    km.find_conflict_for_os("Viewport", &physical, "zoom_in", is_macos),
                    Some(ConflictTarget::Reserved(action)),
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
                km.find_conflict_for_os("Workspace", &query, "plugin:iris.guides:thirds", is_macos),
                Some(ConflictTarget::Action("take_screenshot")),
            );
            assert!(
                km.find_conflict_for_os(
                    "Workspace",
                    &format!("{primary}-/"),
                    "plugin:iris.guides:thirds",
                    is_macos,
                )
                .is_none()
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
        assert_eq!(
            normalize_gpui_keystroke(" ", false, false, false, false),
            Some("space".into())
        );

        let dir = TestDir::new("keymap-split");
        let file = dir.join("keymap.json");

        let mut km = Keymap::load_from(&file);
        // Photo left/right navigation participates in conflict detection against image-only actions.
        assert_eq!(
            km.find_conflict("Viewport && media == image", "left", "toggle_filmstrip"),
            Some(ConflictTarget::Action("photo_prev"))
        );
        // `zoom_in` spans both video and image scopes, so `left` conflicts with video `seek_back`.
        assert_eq!(
            km.find_conflict("Viewport && media == image", "left", "zoom_in"),
            Some(ConflictTarget::Action("seek_back"))
        );
        // Video `left` does not conflict with photo `left` (disjoint media scopes).
        assert!(
            km.find_conflict("Viewport && media == image", "left", "photo_prev")
                .is_none()
        );

        km.set_binding("plugin:iris.guides:thirds", "shift-g".into());
        let reloaded = Keymap::load_from(&file);
        assert_eq!(
            reloaded.plugin_bindings(),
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
        km.set_binding("toggle_favorite", "shift-f".into());
        let err = km
            .save_to(&file)
            .expect_err("write-blocked keymap must reject direct save_to");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), corrupt);
    }

    #[test]
    fn frame_forward_space_only_takes_the_video_part_of_pause() {
        let video = "Viewport && media == video";
        let audio = "Viewport && media == audio";
        let image = "Viewport && media == image";
        let mut km = Keymap::default();
        assert!(km.add_binding("toggle_pause", "alt-7".into()));
        assert!(km.force_replace_binding("frame_forward", video, ".", "space".into()));
        assert_eq!(
            km.find_conflict(video, "space", ""),
            Some(ConflictTarget::Action("frame_forward"))
        );
        assert_eq!(
            km.find_conflict(audio, "space", ""),
            Some(ConflictTarget::Action("toggle_pause"))
        );
        assert_eq!(
            km.find_conflict(image, "space", ""),
            Some(ConflictTarget::Action("photo_advance"))
        );
        assert_eq!(km.find_conflict(video, "space", "frame_forward"), None);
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
            km.find_conflict(video, "space", ""),
            Some(ConflictTarget::Action("toggle_pause"))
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
        assert!(km.force_set_binding("toggle_loop", "Viewport && media == video", "m".into()));
        assert_eq!(km.effective_key("toggle_loop"), "m");
        assert_eq!(km.effective_key("toggle_mute"), "");

        // Cannot force-override reserved shortcuts.
        assert!(!km.force_set_binding("toggle_loop", "Workspace", "escape".into()));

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
        assert!(km2.force_set_binding("toggle_loop", "Viewport", "m".into()));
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
        assert!(!km.set_binding("toggle_loop", "m".into()));
        assert!(!km.force_set_binding("toggle_loop", "Workspace", "m".into()));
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
    fn keymap_import_disk_write_failure_returns_io_error_and_preserves_memory() {
        let dir = TestDir::new("keymap-write-fail");
        let target = dir.join("keymap.json");
        let mut km = Keymap::load_from(&target);
        km.set_scheme(KeymapScheme::MpvClassic);
        km.set_binding("toggle_favorite", "shift-f".into());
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
        km.set_binding("toggle_favorite", "shift-f".into());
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
        live_import.set_binding("toggle_favorite", "shift-f".into());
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
        km.set_binding("toggle_loop", "m".into());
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
        assert_eq!(
            km.find_conflict(entry.context, "d", "hold_speed_boost"),
            None
        );
        assert!(km.set_binding("hold_speed_boost", "d".into()));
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
            pot_km.find_conflict(entry.context, "d", "hold_speed_boost"),
            Some(ConflictTarget::Action("frame_back"))
        );

        // Unbinding or resetting an action with no scheme default removes the override cleanly.
        assert!(km.unbind("hold_speed_boost"));
        assert_eq!(km.effective_key("hold_speed_boost"), "");
        assert!(!km.is_overridden("hold_speed_boost"));

        assert!(km.set_binding("hold_speed_boost", "shift-d".into()));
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
                    km.find_conflict_for_os(entry.context, "shift-i", entry.id, is_macos),
                    None,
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
            assert!(km.add_binding(action, extra.into()));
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
            assert!(edited.replace_binding(action, extra, "alt-5".into()));
            assert_eq!(Keymap::load_from(&file).effective_keys(action), ["alt-5"]);

            assert!(imported.set_scheme(KeymapScheme::IrisDefault));
            assert_eq!(imported.effective_keys(action), original);
            km.save_to(&file).unwrap();
            let mut reloaded = Keymap::load_from(&file);
            assert!(reloaded.set_scheme(KeymapScheme::IrisDefault));
            assert_eq!(Keymap::load_from(&file).effective_keys(action), original);

            for key in ["alt-7", "alt-8", "alt-6"] {
                assert!(km.add_binding(action, key.into()));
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
        let video = "Viewport && media == video";
        assert!(km.set_binding("seek_back", "alt-9".into()));
        assert_eq!(
            km.find_conflict(video, "a", "seek_back"),
            Some(ConflictTarget::Action("cycle_audio"))
        );
        assert!(km.reset_binding("seek_back"));
        assert!(!km.replace_binding("seek_back", "alt-9", "alt-8".into()));
        assert!(!km.force_replace_binding("seek_back", video, "alt-9", "a".into()));
        assert_eq!(km.effective_keys("seek_back"), ["left"]);
        assert_eq!(km.effective_keys("cycle_audio"), ["a"]);
        assert_eq!(Keymap::load_from(&file), km);
    }

    #[test]
    fn reclaiming_a_shadowed_scheme_default_persists_the_recorded_binding() {
        let dir = TestDir::new("keymap-reclaim-default");
        let video = "Viewport && media == video";
        for replace in [false, true] {
            let file = dir.join(if replace { "replace.json" } else { "add.json" });
            let mut km = Keymap::load_from(&file);
            assert!(km.add_binding("seek_forward", "d".into()));
            if replace {
                assert!(km.add_binding("frame_back", "alt-7".into()));
            }
            assert!(km.set_scheme(KeymapScheme::PotPlayer));
            assert_eq!(
                km.find_conflict(video, "d", "frame_back"),
                Some(ConflictTarget::Action("seek_forward"))
            );
            if replace {
                assert_eq!(km.effective_keys("frame_back"), ["alt-7"]);
                assert!(km.force_replace_binding("frame_back", video, "alt-7", "d".into()));
            } else {
                assert!(km.effective_keys("frame_back").is_empty());
                assert!(km.force_add_binding("frame_back", video, "d".into()));
            }
            let mut reloaded = Keymap::load_from(&file);
            assert_eq!(reloaded.effective_keys("seek_forward"), ["right"]);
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
        assert!(km.add_binding("seek_forward", "d".into()));
        assert_eq!(km.effective_keys("seek_forward"), vec!["right", "d"]);
        assert_eq!(km.effective_key("seek_forward"), "right");
        assert!(km.is_overridden("seek_forward"));
        assert!(km.has_overrides());
        assert_eq!(km.custom_target_count(), 2);

        // Duplicate or reserved extra bindings are ignored/rejected cleanly.
        assert!(km.add_binding("seek_forward", "ArrowRight".into()));
        assert_eq!(km.effective_keys("seek_forward"), vec!["right", "d"]);
        assert!(!km.add_binding("seek_forward", "escape".into()));
        assert!(!km.add_binding("seek_forward", "secondary-i".into()));

        // Enforce MAX_BINDINGS_PER_ACTION = 4 cap.
        assert!(km.add_binding("seek_forward", "alt-d".into()));
        assert!(km.add_binding("seek_forward", "shift-d".into()));
        assert_eq!(
            km.effective_keys("seek_forward").len(),
            super::MAX_BINDINGS_PER_ACTION
        );
        assert!(!km.add_binding("seek_forward", "ctrl-alt-d".into()));

        // 3. Conflict detection checks BOTH primary and extra bindings across actions, presets, plugins.
        let video = "Viewport && media == video";
        assert_eq!(
            km.find_conflict(video, "d", "toggle_mute"),
            Some(ConflictTarget::Action("seek_forward"))
        );
        assert_eq!(
            km.find_conflict(video, "shift-d", "toggle_mute"),
            Some(ConflictTarget::Action("seek_forward"))
        );
        assert!(km.add_binding("preset:cinema", "alt-1".into()));
        assert!(km.add_binding("preset:cinema", "alt-2".into()));
        assert_eq!(
            km.preset_bindings(),
            vec![("cinema", "alt-1"), ("cinema", "alt-2")]
        );
        assert_eq!(
            km.find_conflict("Workspace", "alt-2", "toggle_mute"),
            Some(ConflictTarget::Preset("cinema".into()))
        );
        assert!(km.add_binding("plugin:iris.guides:thirds", "alt-3".into()));
        assert!(km.add_binding("plugin:iris.guides:thirds", "alt-4".into()));
        assert_eq!(
            km.plugin_bindings(),
            vec![
                ("iris.guides", "thirds", "alt-3"),
                ("iris.guides", "thirds", "alt-4"),
            ]
        );
        assert_eq!(
            km.find_conflict("Workspace", "alt-4", "toggle_mute"),
            Some(ConflictTarget::Plugin("iris.guides:thirds".into()))
        );

        // 4. Disk save/load and export/import JSON round-trip preserve `extra_bindings`.
        let reloaded = Keymap::load_from(&file);
        assert_eq!(
            reloaded.effective_keys("seek_forward"),
            vec!["right", "d", "alt-d", "shift-d"]
        );
        assert_eq!(reloaded.preset_bindings(), km.preset_bindings());
        assert_eq!(reloaded.plugin_bindings(), km.plugin_bindings());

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
        assert_eq!(km2.preset_bindings(), km.preset_bindings());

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
        assert!(km.replace_binding("seek_forward", "shift-d", "right".into()));
        assert_eq!(km.effective_keys("seek_forward"), vec!["d", "right"]);
        assert!(km.replace_binding("seek_forward", "right", "d".into()));
        assert_eq!(km.effective_keys("seek_forward"), vec!["d"]);
        assert!(!km.extra_bindings.contains_key("seek_forward"));

        // 6. `force_add_binding` steals from another target's extra OR primary slot cleanly!
        // Steal `alt-2` (extra) from `preset:cinema` -> `preset:cinema` keeps `alt-1`!
        assert!(km.force_add_binding("seek_forward", video, "alt-2".into()));
        assert_eq!(km.effective_keys("seek_forward"), vec!["d", "alt-2"]);
        assert_eq!(km.effective_keys("preset:cinema"), vec!["alt-1"]);
        // Steal `alt-3` (primary) from `plugin:iris.guides:thirds` -> promotes `alt-4` to primary!
        assert!(km.force_add_binding("seek_forward", video, "alt-3".into()));
        assert_eq!(
            km.effective_keys("seek_forward"),
            vec!["d", "alt-2", "alt-3"]
        );
        assert_eq!(
            km.effective_keys("plugin:iris.guides:thirds"),
            vec!["alt-4"]
        );
        // A custom extra can also shadow the sole scheme default of another action.
        assert!(km.force_add_binding("seek_forward", video, "m".into()));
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
                assert_eq!(
                    km.find_conflict_for_os(entry.context, "delete", "photo_trash", is_macos),
                    None
                );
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
