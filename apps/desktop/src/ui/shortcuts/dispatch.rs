//! Select the existing control path only for a resolved command. An
//! unmatched or ambiguous physical key must never re-enter the hardcoded
//! Iris defaults after switching a scheme or clearing a binding.
use super::hints;
use crate::ui::kit::Appearance;
use gpui::{Keystroke, SharedString};
use iris_app::{
    LoadId,
    shortcuts::{Chord, Command, Content, Focus, HostKey, Keymap, Route, Scheme},
};
use std::{cell::RefCell, sync::LazyLock};

const MAX_INLINE_KEY: usize = 15;
const HELD_CAP: usize = 8;
const CACHE_SLOTS: usize = 64;
const SPEC_SLOTS: usize = 128;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct InlineKey {
    len: u8,
    bytes: [u8; MAX_INLINE_KEY],
}

impl InlineKey {
    #[inline]
    fn from_name(name: &str) -> Option<Self> {
        let raw = name.as_bytes();
        if raw.is_empty() || raw.len() > MAX_INLINE_KEY {
            return None;
        }
        let mut bytes = [0u8; MAX_INLINE_KEY];
        bytes[..raw.len()].copy_from_slice(raw);
        Some(Self {
            len: raw.len() as u8,
            bytes,
        })
    }

    #[inline]
    fn matches(&self, name: &str) -> bool {
        let len = usize::from(self.len);
        name.len() == len && self.bytes[..len] == *name.as_bytes()
    }
}

#[derive(Clone)]
struct HintSlot {
    epoch: u32,
    tag: u32,
    shortcut: Option<SharedString>,
    description: Option<SharedString>,
}

struct RouteSlot {
    epoch: u32,
    state: u16,
    hold_custom: bool,
    raw_key: InlineKey,
    chord: Chord,
    route: Route,
}

#[derive(Default)]
struct HeldKeys {
    len: usize,
    slots: [(InlineKey, Option<LoadId>, &'static str); HELD_CAP],
}

impl HeldKeys {
    #[inline]
    fn get(&self, name: &str) -> Option<(Option<LoadId>, &'static str)> {
        self.slots[..self.len]
            .iter()
            .find_map(|&(ref k, origin, spec)| k.matches(name).then_some((origin, spec)))
    }

    #[inline]
    fn remove(&mut self, name: &str) -> Option<(Option<LoadId>, &'static str)> {
        let idx = self.slots[..self.len]
            .iter()
            .position(|(k, ..)| k.matches(name))?;
        let (_, origin, canonical) = self.slots[idx];
        self.len -= 1;
        self.slots[idx] = self.slots[self.len];
        Some((origin, canonical))
    }

    #[inline]
    fn insert(&mut self, name: &str, (origin, spec): (Option<LoadId>, &'static str)) {
        let Some(inline) = InlineKey::from_name(name) else {
            return;
        };
        if let Some(slot) = self.slots[..self.len].iter_mut().find(|s| s.0 == inline) {
            *slot = (inline, origin, spec);
        } else if self.len < HELD_CAP {
            self.slots[self.len] = (inline, origin, spec);
            self.len += 1;
        } else {
            self.slots.copy_within(1..HELD_CAP, 0);
            self.slots[HELD_CAP - 1] = (inline, origin, spec);
        }
    }
}

#[inline]
fn spec_hash(spec: &str) -> usize {
    let b = spec.as_bytes();
    ((b[0] as usize).wrapping_mul(37) ^ ((b[b.len() - 1] as usize) << 2) ^ b.len())
        & (SPEC_SLOTS - 1)
}

static CANONICAL_KEYSTROKES: LazyLock<[Option<(&'static str, Keystroke)>; SPEC_SLOTS]> =
    LazyLock::new(|| {
        let mut table: [Option<(&'static str, Keystroke)>; SPEC_SLOTS] =
            std::array::from_fn(|_| None);
        let mut insert = |spec: &'static str| {
            let Some(ks) = (!spec.is_empty()).then(|| Keystroke::parse(spec).ok())? else {
                return Some(());
            };
            let mut idx = spec_hash(spec);
            for _ in 0..SPEC_SLOTS {
                match &table[idx] {
                    Some((existing, _)) if *existing == spec => break,
                    Some(_) => idx = (idx + 1) & (SPEC_SLOTS - 1),
                    None => {
                        table[idx] = Some((spec, ks));
                        break;
                    }
                }
            }
            Some(())
        };
        for spec in ["d", "z", "right", "left", "[", "]", "space", "=", "-"] {
            let _ = insert(spec);
        }
        for &cmd in Command::ALL {
            let _ = insert(cmd.default_key(Scheme::Iris));
        }
        table
    });

#[inline]
pub(super) fn canonical_keystroke(spec: &'static str) -> Option<&'static Keystroke> {
    if spec.is_empty() {
        return None;
    }
    let (table, mut idx) = (&*CANONICAL_KEYSTROKES, spec_hash(spec));
    for _ in 0..8 {
        match &table[idx] {
            Some((k, ks)) if *k == spec => return Some(ks),
            Some(_) => idx = (idx + 1) & (SPEC_SLOTS - 1),
            None => return None,
        }
    }
    None
}

pub struct WindowKeys {
    epoch: u32,
    held: HeldKeys,
    routes: [Option<RouteSlot>; CACHE_SLOTS],
    hints: RefCell<[Option<HintSlot>; CACHE_SLOTS]>,
    pub(super) pointer: super::pointer::Pointer,
}

impl Default for WindowKeys {
    fn default() -> Self {
        Self {
            epoch: 0,
            held: HeldKeys::default(),
            routes: std::array::from_fn(|_| None),
            hints: RefCell::new(std::array::from_fn(|_| None)),
            pointer: Default::default(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Command(Command),
    Control(&'static str),
    Original,
    Region(bool),
    ResetAppearance,
    Local,
    Blocked,
}

#[inline]
fn resolve_chord(map: &Keymap, content: Content, focus: Focus, key: &Chord) -> (Route, bool) {
    let route = if matches!(focus, Focus::Modal | Focus::Composing) {
        Route::Local
    } else {
        map.resolve(content, focus, key)
    };
    let hc = route == Route::Unbound
        && matches!(content, Content::Video | Content::Audio)
        && key.bare("d")
        && map.customized(Command::HoldSpeedBoost, content);
    (route, hc)
}

impl WindowKeys {
    pub fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.held.len = 0;
        self.pointer = Default::default();
    }

    #[inline]
    fn cached_hint(
        &self,
        tag: u32,
        build: impl FnOnce() -> (Option<SharedString>, Option<SharedString>),
    ) -> (Option<SharedString>, Option<SharedString>) {
        let idx = ((tag as usize).wrapping_mul(2654435761) >> 26) & (CACHE_SLOTS - 1);
        let mut cache = self.hints.borrow_mut();
        if let Some(s) = &cache[idx]
            && s.epoch == self.epoch
            && s.tag == tag
        {
            return (s.shortcut.clone(), s.description.clone());
        }
        let (shortcut, description) = build();
        cache[idx] = Some(HintSlot {
            epoch: self.epoch,
            tag,
            shortcut: shortcut.clone(),
            description: description.clone(),
        });
        (shortcut, description)
    }

    #[inline]
    pub(in crate::ui) fn cached_button_hint(
        &self,
        map: &Keymap,
        content: Content,
        command: Command,
        a: Appearance,
        sibling_available: bool,
    ) -> (Option<SharedString>, Option<SharedString>) {
        let tag = (command as u32)
            | ((content as u32) << 8)
            | (u32::from(a.english()) << 11)
            | (u32::from(sibling_available) << 12)
            | ((map.scheme() as u32) << 13)
            | ((map.host() as u32) << 15)
            | (1 << 16);
        self.cached_hint(tag, || {
            let b = hints::button(map, content, command, a, |_| sibling_available);
            (b.shortcut.map(Into::into), b.description.map(Into::into))
        })
    }

    #[inline]
    pub(in crate::ui) fn cached_key_hint(
        &self,
        map: &Keymap,
        content: Content,
        command: Command,
    ) -> Option<SharedString> {
        let tag = (command as u32)
            | ((content as u32) << 8)
            | ((map.scheme() as u32) << 13)
            | ((map.host() as u32) << 15);
        self.cached_hint(tag, || {
            let first = map
                .keys(command, content)
                .into_iter()
                .next()
                .map(Into::into);
            (first, None)
        })
        .0
    }

    #[inline]
    pub(super) fn decide_stroke(
        &mut self,
        map: &Keymap,
        owner: Option<LoadId>,
        content: Content,
        focus: Focus,
        stroke: &Keystroke,
        repeat: bool,
    ) -> Option<(Decision, Option<Chord>)> {
        let (m, raw) = (stroke.modifiers, stroke.key.as_bytes());
        let state = u16::from(m.platform)
            | (u16::from(m.control) << 1)
            | (u16::from(m.alt) << 2)
            | (u16::from(m.shift) << 3)
            | ((content as u16) << 4)
            | ((focus as u16) << 7)
            | ((map.scheme() as u16) << 11)
            | ((map.host() as u16) << 13);
        let fallback;
        let (chord, route, hc) = if let Some(raw_key) = InlineKey::from_name(&stroke.key) {
            let idx = ((usize::from(state).wrapping_mul(131))
                ^ (usize::from(raw[0]).wrapping_mul(31))
                ^ (usize::from(raw[raw.len() - 1]) << 3)
                ^ raw.len())
                & (CACHE_SLOTS - 1);
            if !matches!(&self.routes[idx], Some(s) if s.epoch == self.epoch && s.state == state && s.raw_key == raw_key)
            {
                let chord =
                    Chord::from_parts(&stroke.key, m.platform, m.control, m.alt, m.shift).ok()?;
                let (route, hold_custom) = resolve_chord(map, content, focus, &chord);
                self.routes[idx] = Some(RouteSlot {
                    epoch: self.epoch,
                    state,
                    hold_custom,
                    raw_key,
                    chord,
                    route,
                });
            }
            let s = self.routes[idx].as_ref()?;
            (&s.chord, s.route, s.hold_custom)
        } else {
            fallback =
                Chord::from_parts(&stroke.key, m.platform, m.control, m.alt, m.shift).ok()?;
            let (route, hc) = resolve_chord(map, content, focus, &fallback);
            (&fallback, route, hc)
        };
        let d = Self::apply_resolved(
            &mut self.held,
            owner,
            content,
            focus,
            chord,
            route,
            hc,
            repeat,
        );
        let blocked = matches!(d, Decision::Blocked if !repeat);
        Some((d, blocked.then(|| chord.clone())))
    }

    #[inline]
    pub(super) fn release_stroke(
        &mut self,
        owner: Option<LoadId>,
        stroke: &Keystroke,
    ) -> Option<&'static str> {
        if self.held.len == 0 {
            return None;
        }
        if let Some((origin, canonical)) = self.held.remove(&stroke.key) {
            return (origin == owner).then_some(canonical);
        }
        let raw = stroke.key.as_str();
        let plain_ascii = raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if plain_ascii
            && !matches!(
                raw,
                "esc" | "return" | "pgup" | "pgdn" | "del" | "ins" | "backtab"
            )
            && !raw.starts_with("arrow")
        {
            return None;
        }
        let m = stroke.modifiers;
        let c = Chord::from_parts(raw, m.platform, m.control, m.alt, m.shift).ok()?;
        self.held
            .remove(c.key())
            .and_then(|(origin, s)| (origin == owner).then_some(s))
    }

    #[cfg(test)]
    pub(super) fn decide(
        &mut self,
        map: &Keymap,
        owner: Option<LoadId>,
        content: Content,
        focus: Focus,
        key: &Chord,
        repeat: bool,
    ) -> Decision {
        let (route, hc) = resolve_chord(map, content, focus, key);
        Self::apply_resolved(
            &mut self.held,
            owner,
            content,
            focus,
            key,
            route,
            hc,
            repeat,
        )
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn apply_resolved(
        held: &mut HeldKeys,
        owner: Option<LoadId>,
        content: Content,
        focus: Focus,
        key: &Chord,
        route: Route,
        hold_custom: bool,
        repeat: bool,
    ) -> Decision {
        use Command::*;
        use HostKey::{
            CloseWindow, Escape, NextFocus, NextRegion, PreviousFocus, PreviousRegion,
            ResetAppearance,
        };
        if !repeat && held.len > 0 {
            held.remove(key.key());
        }
        if matches!(focus, Focus::Modal | Focus::Composing) {
            return Decision::Local;
        }
        if repeat
            && held.len > 0
            && focus != Focus::Text
            && let Some((origin, s)) = held.get(key.key())
        {
            return if owner == origin && matches!(s, "[" | "]" | "right") {
                Decision::Control(s)
            } else {
                Decision::Blocked
            };
        }
        if route == Route::Local {
            return match focus {
                Focus::Volume | Focus::Timeline => Decision::Original,
                Focus::InputList if matches!(key.key(), "left" | "right") => Decision::Original,
                _ => Decision::Local,
            };
        }
        let cmd = match route {
            Route::Host(ResetAppearance) => {
                return if repeat {
                    Decision::Blocked
                } else {
                    Decision::ResetAppearance
                };
            }
            Route::Host(NextRegion | PreviousRegion) => {
                return Decision::Region(route == Route::Host(PreviousRegion));
            }
            Route::Host(NextFocus | PreviousFocus | Escape | CloseWindow) => {
                return Decision::Original;
            }
            Route::Host(_) | Route::Local => return Decision::Local,
            Route::Blocked => return Decision::Blocked,
            Route::Unbound
                if content == Content::Image
                    && matches!(key.key(), "up" | "down")
                    && matches!(focus, Focus::Content | Focus::Button) =>
            {
                return Decision::Original;
            }
            Route::Unbound
                if matches!(content, Content::Video | Content::Audio)
                    && key.bare("d")
                    && matches!(
                        focus,
                        Focus::Content | Focus::Button | Focus::Timeline | Focus::Volume
                    )
                    && !hold_custom =>
            {
                HoldSpeedBoost
            }
            Route::Unbound => return Decision::Local,
            Route::Command(CyclePreset) if focus == Focus::Text => return Decision::Local,
            Route::Command(cmd) => cmd,
        };
        let repeatable = matches!(
            cmd,
            SeekBack
                | SeekForward
                | SeekBackLarge
                | SeekForwardLarge
                | FrameBack
                | FrameForward
                | SpeedUp
                | SpeedDown
                | VolumeUp
                | VolumeDown
                | AudioDelayBack
                | AudioDelayForward
                | ZoomIn
                | ZoomOut
        );
        if repeat && !repeatable {
            return Decision::Blocked;
        }
        let canonical = match cmd {
            ZoomIn | ZoomOut if content == Content::Video => return Decision::Command(cmd),
            HoldSpeedBoost => "d",
            SeekForward if !key.bare("right") => return Decision::Command(cmd),
            SeekForward | SpeedDown | SpeedUp | ResetSpeed | PhotoPeek | PhotoAdvance
            | PhotoPrev | PhotoNext | ToggleImageSize | FitImage | ZoomIn | ZoomOut
            | PhotoKeepView | PrevChapter | NextChapter | CycleAbLoop | ClearAbLoop
            | ToggleLoop | CyclePlaybackMode | AudioDelayBack | AudioDelayForward
            | AudioDelayReset | RotateCw | RotateCcw | ToggleHflip | ToggleVflip | CycleAspect
            | VideoWindowFit | VideoWindowHalf | VideoWindowActual | VideoWindowOneHalf
            | VideoWindowDouble | FullscreenDisplay1 | FullscreenDisplay2 | CycleWindowSize
            | ToggleAlwaysOnTop | ToggleWindowFrame => cmd.default_key(Scheme::Iris),
            _ => return Decision::Command(cmd),
        };
        if matches!(
            cmd,
            SeekForward | SpeedDown | SpeedUp | HoldSpeedBoost | PhotoPeek
        ) {
            held.insert(key.key(), (owner, canonical));
        }
        Decision::Control(canonical)
    }

    #[cfg(test)]
    pub(super) fn release(&mut self, owner: Option<LoadId>, key: &Chord) -> Option<&'static str> {
        self.held
            .remove(key.key())
            .and_then(|(origin, canonical)| (origin == owner).then_some(canonical))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::shortcuts::{Edit, Host};

    fn press(keys: &mut WindowKeys, map: &Keymap, content: Content, raw: &str) -> Decision {
        let chord = Chord::parse(raw).unwrap();
        keys.decide(map, None, content, Focus::Content, &chord, false)
    }

    #[test]
    fn legacy_keys_are_not_a_second_dispatcher_after_a_scheme_change_or_removal() {
        let (mut keys, mut map) = (
            WindowKeys::default(),
            Keymap::new(Host::Other, Scheme::PotPlayer),
        );
        for (raw, expected) in [
            ("d", Decision::Command(Command::FrameBack)),
            ("c", Decision::Control("]")),
            ("f6", Decision::Region(false)),
            ("shift-f6", Decision::Region(true)),
            ("tab", Decision::Original),
            ("[", Decision::Local),
            ("f5", Decision::Command(Command::OpenSettings)),
        ] {
            assert_eq!(press(&mut keys, &map, Content::Video, raw), expected);
        }
        map.confirm(
            map.edit(Command::TogglePause, Content::Video, Edit::Disable)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            press(&mut keys, &map, Content::Video, "space"),
            Decision::Local
        );
        assert_eq!(
            press(&mut keys, &map, Content::Image, "space"),
            Decision::Control("space")
        );
        assert_eq!(
            press(&mut keys, &map, Content::Audio, "space"),
            Decision::Command(Command::TogglePause)
        );
    }

    #[test]
    fn physical_release_tracks_the_press_across_scheme_modifier_and_focus_changes() {
        let (mut keys, mut map) = (WindowKeys::default(), Keymap::default());
        map.confirm(
            map.edit(Command::SpeedUp, Content::Video, Edit::Replace("shift-/"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            press(&mut keys, &map, Content::Video, "?"),
            Decision::Control("]")
        );
        map.confirm(map.switch(Scheme::Mpv)).unwrap();
        let slash = Keystroke::parse("/").unwrap();
        assert_eq!(keys.release_stroke(None, &slash), Some("]"));
        assert_eq!(keys.release_stroke(None, &slash), None);
        let right = Chord::parse("right").unwrap();
        assert_eq!(
            press(&mut keys, &map, Content::Video, "right"),
            Decision::Control("right")
        );
        assert_eq!(
            keys.decide(&map, None, Content::Video, Focus::Modal, &right, true),
            Decision::Local
        );
        keys.clear();
        assert_eq!(keys.release(None, &right), None);
        assert_eq!(
            press(&mut keys, &map, Content::Image, "z"),
            Decision::Control("z")
        );
        assert_eq!(keys.release(None, &Chord::parse("z").unwrap()), Some("z"));
    }

    #[test]
    fn a_rebound_preset_key_still_belongs_to_the_text_editor() {
        let (mut map, mut keys) = (Keymap::default(), WindowKeys::default());
        map.confirm(
            map.edit(Command::CyclePreset, Content::Idle, Edit::Replace("f9"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            press(&mut keys, &map, Content::Idle, "f9"),
            Decision::Command(Command::CyclePreset)
        );
        let f9 = Chord::parse("f9").unwrap();
        assert_eq!(
            keys.decide(&map, None, Content::Idle, Focus::Text, &f9, false),
            Decision::Local
        );
        assert_eq!(
            press(&mut keys, &map, Content::Idle, "alt-w"),
            Decision::Local
        );
    }

    #[test]
    fn preset_binding_respects_text_composition_modal_focus_and_key_repeat() {
        let (key, mut keys) = (Chord::parse("alt-w").unwrap(), WindowKeys::default());
        for host in [Host::Mac, Host::Other] {
            for scheme in Scheme::ALL {
                let map = Keymap::new(host, scheme);
                for content in Content::ALL {
                    for focus in [Focus::Text, Focus::Composing, Focus::Modal] {
                        assert_eq!(
                            keys.decide(&map, None, content, focus, &key, false),
                            Decision::Local
                        );
                    }
                    assert_eq!(
                        keys.decide(&map, None, content, Focus::Content, &key, false),
                        Decision::Command(Command::CyclePreset)
                    );
                    assert_eq!(
                        keys.decide(&map, None, content, Focus::Content, &key, true),
                        Decision::Blocked
                    );
                }
            }
        }
    }

    #[test]
    fn editable_bindings_never_steal_button_activation_text_or_slider_navigation() {
        let (map, mut keys) = (Keymap::default(), WindowKeys::default());
        for (focus, key, expected) in [
            (Focus::Button, "enter", Decision::Local),
            (Focus::Button, "space", Decision::Local),
            (Focus::Composing, "tab", Decision::Local),
            (Focus::Text, "space", Decision::Local),
            (Focus::InputList, "right", Decision::Original),
            (Focus::Volume, "right", Decision::Original),
            (Focus::Timeline, "end", Decision::Original),
            (Focus::Modal, "]", Decision::Local),
        ] {
            let chord = Chord::parse(key).unwrap();
            assert_eq!(
                keys.decide(&map, None, Content::Video, focus, &chord, false),
                expected
            );
        }
        assert_eq!(keys.held.len, 0);
    }

    #[test]
    fn an_explicit_unbind_disables_the_extra_m2_hold_even_on_the_iris_scheme() {
        let (mut map, mut keys) = (Keymap::default(), WindowKeys::default());
        assert_eq!(
            press(&mut keys, &map, Content::Video, "d"),
            Decision::Control("d")
        );
        let disable = map
            .edit(Command::HoldSpeedBoost, Content::Video, Edit::Disable)
            .unwrap();
        map.confirm(disable).unwrap();
        assert_eq!(press(&mut keys, &map, Content::Video, "d"), Decision::Local);
        assert_eq!(keys.release(None, &Chord::parse("d").unwrap()), None);
    }

    #[test]
    fn appearance_recovery_never_repeats_or_escapes_composition() {
        for host in [Host::Mac, Host::Other] {
            let (mut keys, map) = (WindowKeys::default(), Keymap::new(host, Scheme::Mpv));
            let spec = if host == Host::Mac {
                "cmd-alt-shift-r"
            } else {
                "ctrl-alt-shift-r"
            };
            let key = Chord::parse(spec).unwrap();
            for (focus, held, expected) in [
                (Focus::Content, false, Decision::ResetAppearance),
                (Focus::Workspace, true, Decision::Blocked),
                (Focus::Composing, false, Decision::Local),
                (Focus::Modal, false, Decision::Local),
            ] {
                assert_eq!(
                    keys.decide(&map, None, Content::Idle, focus, &key, held),
                    expected
                );
            }
        }
    }

    #[test]
    fn video_zoom_shortcuts_dispatch_commands_while_image_keeps_photo_controls() {
        let (map, mut keys) = (Keymap::default(), WindowKeys::default());
        for (content, raw, expected) in [
            (Content::Video, "=", Decision::Command(Command::ZoomIn)),
            (Content::Video, "-", Decision::Command(Command::ZoomOut)),
            (Content::Image, "=", Decision::Control("=")),
            (Content::Image, "-", Decision::Control("-")),
        ] {
            assert_eq!(press(&mut keys, &map, content, raw), expected);
        }
    }

    #[test]
    fn held_transport_repeats_do_not_leak_into_sliders_after_focus_drift() {
        let (map, mut keys) = (Keymap::default(), WindowKeys::default());
        let (right, d) = (Chord::parse("right").unwrap(), Chord::parse("d").unwrap());
        for (foc, rep, exp) in [
            (Focus::Content, false, Decision::Control("right")),
            (Focus::Volume, true, Decision::Control("right")),
            (Focus::Timeline, true, Decision::Control("right")),
        ] {
            assert_eq!(
                keys.decide(&map, None, Content::Video, foc, &right, rep),
                exp
            );
        }
        assert_eq!(keys.release(None, &right), Some("right"));
        assert_eq!(
            keys.decide(&map, None, Content::Video, Focus::Volume, &right, false),
            Decision::Original
        );
        assert_eq!(
            keys.decide(&map, None, Content::Video, Focus::Content, &d, false),
            Decision::Control("d")
        );
        assert_eq!(
            keys.decide(&map, None, Content::Video, Focus::Timeline, &d, true),
            Decision::Blocked
        );
        assert_eq!(keys.release(None, &d), Some("d"));
    }

    #[test]
    fn cached_dispatch_and_hints_follow_focus_release_and_rebinding() {
        let mut map = Keymap::new(Host::Other, Scheme::Iris);
        let mut cached = WindowKeys::default();
        let mut direct = WindowKeys::default();
        let look = Appearance::default();
        for rebound in [false, true] {
            if rebound {
                let edit = map
                    .edit(Command::TogglePause, Content::Video, Edit::Disable)
                    .unwrap();
                map.confirm(edit).unwrap();
                cached.clear();
                direct.clear();
            }
            for raw in ["space", "right", "d", "]", "escape"] {
                let stroke = Keystroke::parse(raw).unwrap();
                let chord = Chord::parse(raw).unwrap();
                for focus in [
                    Focus::Content,
                    Focus::Timeline,
                    Focus::Modal,
                    Focus::Content,
                ] {
                    for repeat in [false, true] {
                        let expected =
                            direct.decide(&map, None, Content::Video, focus, &chord, repeat);
                        let (actual, _) = cached
                            .decide_stroke(&map, None, Content::Video, focus, &stroke, repeat)
                            .unwrap();
                        assert_eq!(actual, expected, "{raw} {focus:?} repeat={repeat}");
                    }
                    assert_eq!(
                        cached.release_stroke(None, &stroke),
                        direct.release(None, &chord)
                    );
                }
            }
            for command in [Command::TogglePause, Command::CycleAbLoop] {
                for sibling in [true, true, false] {
                    let expected = hints::button(&map, Content::Video, command, look, |_| sibling);
                    let (key, description) =
                        cached.cached_button_hint(&map, Content::Video, command, look, sibling);
                    assert_eq!(key.as_deref(), expected.shortcut.as_deref());
                    assert_eq!(description.as_deref(), expected.description.as_deref());
                }
            }
        }
    }

    #[test]
    fn shortcut_lookup_and_held_dispatch_benchmark_100k_events() {
        use Command::{CycleAbLoop, OpenSettings, ToggleMute, TogglePause};
        use std::{collections::BTreeMap, hint::black_box, time::Instant};
        const HALF: usize = 50_000;
        let (map, look) = (Keymap::default(), Appearance::default());
        let strokes = ["right", "d", "]", "escape"].map(|s| Keystroke::parse(s).unwrap());
        let cmds = [TogglePause, ToggleMute, OpenSettings, CycleAbLoop];

        let t0 = Instant::now();
        let mut btree: BTreeMap<String, (Option<LoadId>, &'static str)> = BTreeMap::new();
        let mut before_acc = 0usize;
        for i in 0..HALF {
            let h = hints::button(&map, Content::Video, black_box(cmds[i & 3]), look, |_| true);
            before_acc = before_acc.wrapping_add(h.shortcut.as_ref().map_or(0, String::len));
            let (st, rep) = (black_box(&strokes[i & 3]), (i & 7) != 0);
            let foc = if (i & 15) == 15 {
                Focus::Modal
            } else {
                Focus::Content
            };
            let m = st.modifiers;
            let chord = Chord::from_parts(&st.key, m.platform, m.control, m.alt, m.shift).unwrap();
            let route = map.resolve(Content::Video, foc, &chord);
            if !rep {
                btree.remove(chord.key());
            }
            if route == Route::Local {
                before_acc = before_acc.wrapping_add(1);
                continue;
            }
            let spec = if rep && let Some(&(_, s)) = btree.get(chord.key()) {
                s
            } else {
                let s = match route {
                    Route::Command(c) => c.default_key(Scheme::Iris),
                    Route::Unbound if chord.bare("d") => "d",
                    _ => "right",
                };
                btree.insert(chord.key().to_owned(), (None, s));
                s
            };
            if let Ok(ks) = Keystroke::parse(spec) {
                before_acc = before_acc.wrapping_add(ks.key.len());
            }
            if (i & 7) == 7
                && let Some((_, s)) = btree.remove(chord.key())
                && let Ok(ks) = Keystroke::parse(s)
            {
                before_acc = before_acc.wrapping_add(ks.key.len());
            }
        }
        let before_elapsed = t0.elapsed();

        let t1 = Instant::now();
        let (mut keys, mut after_acc) = (WindowKeys::default(), 0usize);
        for i in 0..HALF {
            let (sh, _) =
                keys.cached_button_hint(&map, Content::Video, black_box(cmds[i & 3]), look, true);
            after_acc = after_acc.wrapping_add(sh.as_ref().map_or(0, |s| s.len()));
            let (st, rep) = (black_box(&strokes[i & 3]), (i & 7) != 0);
            let foc = if (i & 15) == 15 {
                Focus::Modal
            } else {
                Focus::Content
            };
            if let Some((d, _)) = keys.decide_stroke(&map, None, Content::Video, foc, st, rep) {
                after_acc = after_acc.wrapping_add(match d {
                    Decision::Control(s) => canonical_keystroke(s).map_or(0, |k| k.key.len()),
                    Decision::Command(c) => c.default_key(Scheme::Iris).len(),
                    _ => 1,
                });
            }
            if (i & 7) == 7
                && let Some(s) = keys.release_stroke(None, st)
            {
                after_acc =
                    after_acc.wrapping_add(canonical_keystroke(s).map_or(0, |k| k.key.len()));
            }
        }
        let after_elapsed = t1.elapsed();

        assert!(before_acc > 0 && after_acc > 0);
        let speedup = before_elapsed.as_secs_f64() / after_elapsed.as_secs_f64().max(1e-9);
        println!(
            "[BENCH shortcuts 100k lookups+dispatches] BEFORE={before_elapsed:?} AFTER={after_elapsed:?} SPEEDUP={speedup:.1}x"
        );
    }
}
