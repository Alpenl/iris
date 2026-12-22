//! Customizable keyboard shortcut schemes, `!TextInput` typing safety firewall,
//! conflict detection, and per-action/preset/plugin key bindings (`keymap.json`).

mod catalog;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs_util;
use crate::text::{has_control_or_bidi, is_control_or_bidi};
use crate::write_guard::{WriteGuard, commit_shadow_write, save_fail_closed_json};

const MAX_KEYMAP_JSON_BYTES: usize = 256 * 1024;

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
    Other(String),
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

fn parse_mod_flags(mods: Option<&str>, is_macos: bool) -> Option<ModFlags> {
    let mut flags = ModFlags::default();
    let Some(prefix) = mods else {
        return Some(flags);
    };
    for m in prefix.split('-') {
        if m.eq_ignore_ascii_case("secondary") {
            flags.secondary = true;
            if is_macos {
                flags.cmd = true;
            } else {
                flags.ctrl = true;
            }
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

/// Normalizes spelling and rejects malformed chords for storage and conflict checks.
pub fn canonical_binding(spec: &str) -> Option<String> {
    let (mods, raw_key) = split_keystroke_parts(spec)?;
    let mut flags = parse_mod_flags(mods, false)?;
    let normalized_key = normalize_key_cow(raw_key)?;
    let mut key = normalized_key.as_ref();
    flags.shift |= raw_key.len() == 1 && raw_key.as_bytes()[0].is_ascii_uppercase();
    if flags.cmd || flags.ctrl || flags.alt {
        // Modified glyph aliases carry an implicit Shift: Ctrl+? is Ctrl+Shift+/.
        if let Some(base) = punctuation_equivalent(key, SHIFTED_KEYS, UNSHIFTED_KEYS) {
            key = base;
            flags.shift = true;
        }
    } else if flags.shift {
        // Bare symbols keep their glyph spelling (e.g. the default + binding).
        if let Some(glyph) = punctuation_equivalent(key, UNSHIFTED_KEYS, SHIFTED_KEYS) {
            key = glyph;
            flags.shift = false;
        } else if key.len() == 1 && SHIFTED_KEYS.contains(key) {
            flags.shift = false;
        }
    }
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
    out.push_str(key);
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
    let (mods, raw_key) = split_keystroke_parts(spec)?;
    let mut flags = parse_mod_flags(mods, false)?;
    let mut key = normalize_key_cow(raw_key)?;
    flags.shift |= raw_key.len() == 1 && raw_key.as_bytes()[0].is_ascii_uppercase();
    if flags.cmd || flags.ctrl || flags.alt {
        if let Some(base) = punctuation_equivalent(&key, SHIFTED_KEYS, UNSHIFTED_KEYS) {
            key = Cow::Borrowed(base);
            flags.shift = true;
        }
    } else if flags.shift {
        if let Some(glyph) = punctuation_equivalent(&key, UNSHIFTED_KEYS, SHIFTED_KEYS) {
            key = Cow::Borrowed(glyph);
            flags.shift = false;
        } else if key.len() == 1 && SHIFTED_KEYS.contains(key.as_ref()) {
            flags.shift = false;
        }
    }
    let cmd = flags.cmd || (flags.secondary && is_macos);
    let ctrl = flags.explicit_ctrl || (flags.secondary && !is_macos);
    Some(CanonicalChord {
        cmd,
        ctrl,
        alt: flags.alt,
        shift: flags.shift,
        key,
    })
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    let hb = haystack.as_bytes();
    let n = needle_lower.len();
    if n > hb.len() {
        return false;
    }
    hb.windows(n).any(|w| w.eq_ignore_ascii_case(needle_lower))
}

pub(super) fn scope_mask_for_context(ctx: &str) -> u8 {
    let has_v = contains_ascii_ci(ctx, b"video");
    let has_a = contains_ascii_ci(ctx, b"audio");
    let has_i = contains_ascii_ci(ctx, b"image") || contains_ascii_ci(ctx, b"photo");
    if !has_v && !has_a && !has_i {
        return 0b1111;
    }
    (u8::from(has_v)) | (u8::from(has_a) << 1) | (u8::from(has_i) << 2)
}

#[inline]
fn scope_mask_for_action(entry: &ActionEntry) -> u8 {
    entry.scope_mask()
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
    (preset_target(id).is_some() || plugin_target(id).is_some())
        .then(|| scope_mask_for_context("Workspace"))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedKeymap {
    scheme: KeymapScheme,
    overrides: BTreeMap<String, String>,
}

impl PersistedKeymap {
    /// Disk and clipboard input share one normalization policy. An empty
    /// binding disables a built-in default but has no meaning for plugins.
    fn into_bindings(self) -> (KeymapScheme, BTreeMap<String, String>) {
        let mut bindings = BTreeMap::new();
        for (id, spec) in self.overrides {
            let id = id.trim();
            if id.is_empty() || has_control_or_bidi(id) {
                continue;
            }
            let spec = spec.trim();
            if spec.is_empty() {
                if find_action(id).is_some() {
                    bindings.insert(id.to_owned(), String::new());
                }
            } else if let Some(spec) = canonical_binding(spec)
                && reserved_shortcut(&spec).is_none()
            {
                bindings.insert(id.to_owned(), spec);
            }
        }
        (self.scheme, bindings)
    }
}

/// Manages active shortcut scheme and user key overrides for core actions,
/// workspace presets (`"preset:<id>"`), and plugin commands (`"plugin:<plugin_id>:<cmd_id>"`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keymap {
    pub scheme: KeymapScheme,
    pub overrides: BTreeMap<String, String>,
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
            backing_path: Some(path.to_path_buf()),
            write_guard: WriteGuard::default(),
        };
        match fs_util::read_regular_file_bounded(path, MAX_KEYMAP_JSON_BYTES) {
            Ok(Some(bytes)) => {
                match crate::bounded_json::decode::<PersistedKeymap>(&bytes, MAX_KEYMAP_JSON_BYTES)
                {
                    Ok(parsed) => {
                        (km.scheme, km.overrides) = parsed.into_bindings();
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
        self.scheme == scheme || self.commit(scheme, self.overrides.clone()).is_ok()
    }

    pub fn is_overridden(&self, target_id: &str) -> bool {
        self.overrides.contains_key(target_id)
    }

    pub fn effective_key(&self, action_id: &str) -> String {
        match find_action(action_id) {
            Some(entry) => self.action_key(entry, cfg!(target_os = "macos")).to_owned(),
            None => self.overrides.get(action_id).cloned().unwrap_or_default(),
        }
    }

    // A scheme supplies defaults only where there is no explicit binding.
    // Resolve on read so resetting a binding (or changing schemes again)
    // restores its defaults without ever mutating the user's overrides.
    fn action_key(&self, entry: &ActionEntry, is_macos: bool) -> &str {
        if let Some(custom) = self.overrides.get(entry.id) {
            return custom;
        }
        let default = entry.key_for_scheme(self.scheme);
        if !self.overrides.is_empty()
            && let Some(chord) = canonicalize_for_host(default, is_macos)
            && self.overrides.iter().any(|(id, spec)| {
                canonicalize_for_host(spec, is_macos).as_ref() == Some(&chord)
                    && override_scope(id).is_some_and(|scope| scope & entry.scope_mask() != 0)
            })
        {
            return "";
        }
        default
    }

    pub fn set_binding(&mut self, target_id: &str, keystroke: String) -> bool {
        let target = target_id.trim();
        if target.is_empty() || has_control_or_bidi(target) {
            return false;
        }
        let clean = if keystroke.trim().is_empty() {
            String::new()
        } else if let Some(spec) = canonical_binding(&keystroke) {
            if reserved_shortcut(&spec).is_some() {
                return false;
            }
            spec
        } else {
            return false;
        };
        let mut overrides = self.overrides.clone();
        let no_scheme_default = find_action(target).is_none_or(|entry| {
            KeymapScheme::ALL
                .iter()
                .all(|&s| entry.key_for_scheme(s).is_empty())
        });
        if clean.is_empty() && no_scheme_default {
            overrides.remove(target);
        } else {
            overrides.insert(target.to_string(), clean);
        }
        self.commit(self.scheme, overrides).is_ok()
    }

    pub fn unbind(&mut self, target_id: &str) -> bool {
        self.set_binding(target_id, String::new())
    }

    /// Binds `keystroke` to `target_id`, automatically unbinding any conflicting non-reserved
    /// bindings in overlapping scopes. Returns `false` if `keystroke` is invalid, reserved or cannot be saved.
    pub fn force_set_binding(&mut self, target_id: &str, context: &str, keystroke: String) -> bool {
        let target = target_id.trim();
        if has_control_or_bidi(target) || override_scope(target).is_none() {
            return false;
        }
        let Some(spec) = canonical_binding(&keystroke) else {
            return false;
        };
        if reserved_shortcut(&spec).is_some() {
            return false;
        }
        let mut next = self.clone();
        let mut guard = 0usize;
        while let Some(conflict) = next.find_conflict(context, &spec, target) {
            guard += 1;
            if guard > 64 {
                return false;
            }
            match conflict {
                ConflictTarget::Reserved(_) => return false,
                ConflictTarget::Action(other_id) => {
                    next.overrides.insert(other_id.to_string(), String::new());
                }
                ConflictTarget::Preset(pid) => {
                    next.overrides.remove(&format!("preset:{pid}"));
                }
                ConflictTarget::Plugin(pref) => {
                    next.overrides.remove(&format!("plugin:{pref}"));
                }
                ConflictTarget::Other(other) => {
                    next.overrides.remove(&other);
                }
            }
        }
        next.overrides.insert(target.into(), spec);
        self.commit(self.scheme, next.overrides).is_ok()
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
        };
        let json = serde_json::to_string_pretty(&payload).map_err(std::io::Error::other)?;
        if json.len() > MAX_KEYMAP_JSON_BYTES {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        Ok(json)
    }

    /// Validates a serialized keymap JSON payload using bounded JSON decoding (`<= 256 KiB`,
    /// duplicate-key and nesting checks) without mutating any state.
    pub fn validate_import_json(
        raw: &str,
    ) -> Result<(KeymapScheme, BTreeMap<String, String>), KeymapImportError> {
        if raw.len() > MAX_KEYMAP_JSON_BYTES {
            return Err(KeymapImportError::TooLarge);
        }
        let parsed: PersistedKeymap =
            crate::bounded_json::decode(raw.as_bytes(), MAX_KEYMAP_JSON_BYTES)
                .map_err(|e| KeymapImportError::InvalidJson(e.to_string()))?;
        Ok(parsed.into_bindings())
    }

    /// Applies pre-validated scheme and overrides, persisting to `keymap.json` BEFORE mutating
    /// in-memory state. Returns `WriteBlocked` if the backing file failed to load, or `Io` if
    /// persisting fails (leaving prior in-memory bindings untouched).
    fn commit(
        &mut self,
        scheme: KeymapScheme,
        overrides: BTreeMap<String, String>,
    ) -> Result<usize, KeymapImportError> {
        if self.is_write_blocked() {
            return Err(KeymapImportError::WriteBlocked);
        }
        let next = commit_shadow_write(&self.write_guard, |candidate_guard| {
            let next = Self {
                scheme,
                overrides,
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
        let count = next.overrides.len();
        self.scheme = next.scheme;
        self.overrides = next.overrides;
        Ok(count)
    }

    pub fn import_json(&mut self, raw: &str) -> Result<usize, KeymapImportError> {
        let (scheme, overrides) = Self::validate_import_json(raw)?;
        self.commit(scheme, overrides)
    }

    pub fn reset_binding(&mut self, target_id: &str) -> bool {
        let mut overrides = self.overrides.clone();
        overrides.remove(target_id.trim()).is_none() || self.commit(self.scheme, overrides).is_ok()
    }

    pub fn reset_all(&mut self) -> bool {
        self.overrides.is_empty() || self.commit(self.scheme, BTreeMap::new()).is_ok()
    }

    pub fn preset_bindings(&self) -> Vec<(&str, &str)> {
        self.overrides
            .iter()
            .filter_map(|(k, v)| {
                let id = preset_target(k)?;
                (!v.is_empty()).then_some((id, v.as_str()))
            })
            .collect()
    }

    pub fn plugin_bindings(&self) -> Vec<(&str, &str, &str)> {
        self.overrides
            .iter()
            .filter_map(|(k, v)| {
                let (plugin_id, cmd_id) = plugin_target(k)?;
                (!v.is_empty()).then_some((plugin_id, cmd_id, v.as_str()))
            })
            .collect()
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
        let target_mask = if let Some(entry) = find_action(ignore_id) {
            if context.trim().is_empty() {
                scope_mask_for_action(entry)
            } else {
                scope_mask_for_context(context) | scope_mask_for_action(entry)
            }
        } else {
            scope_mask_for_context(context)
        };

        for entry in ACTIONS {
            if entry.id == ignore_id || (scope_mask_for_action(entry) & target_mask) == 0 {
                continue;
            }
            let key = self.action_key(entry, is_macos);
            if !key.is_empty() && canonicalize_for_host(key, is_macos).as_ref() == Some(&needle) {
                return Some(ConflictTarget::Action(entry.id));
            }
        }

        for (id, spec) in &self.overrides {
            if id == ignore_id || spec.is_empty() || find_action(id).is_some() {
                continue;
            }
            if canonicalize_for_host(spec, is_macos).as_ref() == Some(&needle) {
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
        assert_eq!(ACTIONS.len(), 90);
        for &scheme in KeymapScheme::ALL {
            let km = Keymap {
                scheme,
                overrides: BTreeMap::new(),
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
    fn unbind_force_override_and_json_import_export_roundtrip() {
        let dir = TestDir::new("keymap-ops");
        let file = dir.join("keymap.json");
        let mut km = Keymap::load_from(&file);
        assert!(!km.is_write_blocked());

        km.unbind("toggle_loop");
        assert_eq!(km.effective_key("toggle_loop"), "");

        // Force-binding `m` (currently `toggle_mute`) to `toggle_loop` unbinds `toggle_mute`.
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
        assert_eq!(count, 2);
        assert_eq!(km2.scheme, KeymapScheme::Iina);
        assert_eq!(km2.effective_key("toggle_loop"), "m");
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
        assert_eq!(entry.scope_mask(), 0b1111);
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
}
