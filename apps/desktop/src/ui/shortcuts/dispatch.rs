//! Select the existing control path only for a resolved command. An
//! unmatched or ambiguous physical key must never re-enter the hardcoded
//! Iris defaults after switching a scheme or clearing a binding.
use iris_app::{
    LoadId,
    shortcuts::{Chord, Command, Content, Focus, HostKey, Keymap, Route, Scheme},
};
use std::collections::BTreeMap;

#[derive(Default)]
pub struct WindowKeys {
    held: BTreeMap<String, (Option<LoadId>, &'static str)>,
    pub(super) pointer: super::pointer::Pointer,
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

impl WindowKeys {
    pub fn clear(&mut self) {
        self.held.clear();
        self.pointer = Default::default();
    }

    pub(super) fn decide(
        &mut self,
        map: &Keymap,
        owner: Option<LoadId>,
        content: Content,
        focus: Focus,
        key: &Chord,
        repeat: bool,
    ) -> Decision {
        use Command::*;
        let route = map.resolve(content, focus, key);
        if !repeat {
            self.held.remove(key.key());
        }
        if route == Route::Local {
            return match focus {
                Focus::Volume | Focus::Timeline => Decision::Original,
                Focus::InputList if matches!(key.key(), "left" | "right") => Decision::Original,
                _ => Decision::Local,
            };
        }
        if repeat && let Some(&(origin, canonical)) = self.held.get(key.key()) {
            // A repeat after changing modifiers cannot become another command.
            return if owner == origin && matches!(canonical, "[" | "]" | "right") {
                Decision::Control(canonical)
            } else {
                Decision::Blocked
            };
        }
        let cmd = match route {
            Route::Host(HostKey::ResetAppearance) => {
                return if repeat {
                    Decision::Blocked
                } else {
                    Decision::ResetAppearance
                };
            }
            Route::Host(HostKey::NextRegion | HostKey::PreviousRegion) => {
                return Decision::Region(route == Route::Host(HostKey::PreviousRegion));
            }
            Route::Host(
                HostKey::NextFocus
                | HostKey::PreviousFocus
                | HostKey::Escape
                | HostKey::CloseWindow,
            ) => return Decision::Original,
            Route::Host(_) | Route::Local => return Decision::Local,
            Route::Blocked => return Decision::Blocked,
            Route::Unbound
                if content == Content::Image
                    && matches!(key.key(), "up" | "down")
                    && matches!(focus, Focus::Content | Focus::Button) =>
            {
                return Decision::Original;
            }
            // D is M2's opt-in gesture only if the selected scheme and user
            // have left it free. PotPlayer's D steps back a frame instead.
            Route::Unbound
                if matches!(content, Content::Video | Content::Audio)
                    && key.bare("d")
                    && matches!(
                        focus,
                        Focus::Content | Focus::Button | Focus::Timeline | Focus::Volume
                    )
                    && !map.customized(HoldSpeedBoost, content) =>
            {
                HoldSpeedBoost
            }
            Route::Unbound => return Decision::Local,
            Route::Command(CyclePreset) if focus == Focus::Text => return Decision::Local,
            Route::Command(cmd) => cmd,
        };
        if repeat
            && !matches!(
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
            )
        {
            return Decision::Blocked;
        }
        let canonical = match cmd {
            ZoomIn | ZoomOut if content == Content::Video => return Decision::Command(cmd),
            HoldSpeedBoost => "d",
            SeekForward if !key.bare("right") => return Decision::Command(cmd),
            // These commands already have specialized GPUI handlers for
            // gestures, queue ownership, frames, transforms and placement.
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
            self.held.insert(key.key().to_owned(), (owner, canonical));
        }
        Decision::Control(canonical)
    }

    pub(super) fn release(&mut self, owner: Option<LoadId>, key: &Chord) -> Option<&'static str> {
        let (origin, canonical) = self.held.remove(key.key())?;
        (origin == owner).then_some(canonical)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::shortcuts::{Edit, Host};

    fn press(keys: &mut WindowKeys, map: &Keymap, content: Content, raw: &str) -> Decision {
        keys.decide(
            map,
            None,
            content,
            Focus::Content,
            &Chord::parse(raw).unwrap(),
            false,
        )
    }

    #[test]
    fn legacy_keys_are_not_a_second_dispatcher_after_a_scheme_change_or_removal() {
        let mut keys = WindowKeys::default();
        let mut map = Keymap::new(Host::Other, Scheme::PotPlayer);
        assert_eq!(
            press(&mut keys, &map, Content::Video, "d"),
            Decision::Command(Command::FrameBack)
        );
        assert_eq!(
            press(&mut keys, &map, Content::Video, "c"),
            Decision::Control("]")
        );
        assert_eq!(
            press(&mut keys, &map, Content::Video, "f6"),
            Decision::Region(false)
        );
        assert_eq!(
            press(&mut keys, &map, Content::Video, "shift-f6"),
            Decision::Region(true)
        );
        assert_eq!(
            press(&mut keys, &map, Content::Video, "tab"),
            Decision::Original
        );
        assert_eq!(press(&mut keys, &map, Content::Video, "["), Decision::Local);
        assert_eq!(
            press(&mut keys, &map, Content::Video, "f5"),
            Decision::Command(Command::OpenSettings)
        );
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
        let mut keys = WindowKeys::default();
        let mut map = Keymap::default();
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
        let released = Chord::parse("/").unwrap();
        assert_eq!(keys.release(None, &released), Some("]"));
        assert_eq!(keys.release(None, &released), None);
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
        let mut map = Keymap::default();
        let mut keys = WindowKeys::default();
        map.confirm(
            map.edit(Command::CyclePreset, Content::Idle, Edit::Replace("f9"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            press(&mut keys, &map, Content::Idle, "f9"),
            Decision::Command(Command::CyclePreset)
        );
        assert_eq!(
            keys.decide(
                &map,
                None,
                Content::Idle,
                Focus::Text,
                &Chord::parse("f9").unwrap(),
                false
            ),
            Decision::Local
        );
        assert_eq!(
            press(&mut keys, &map, Content::Idle, "alt-w"),
            Decision::Local
        );
    }

    #[test]
    fn preset_binding_respects_text_composition_modal_focus_and_key_repeat() {
        let key = Chord::parse("alt-w").unwrap();
        let mut keys = WindowKeys::default();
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
        let map = Keymap::default();
        let mut keys = WindowKeys::default();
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
            assert_eq!(
                keys.decide(
                    &map,
                    None,
                    Content::Video,
                    focus,
                    &Chord::parse(key).unwrap(),
                    false
                ),
                expected
            );
        }
        assert!(keys.held.is_empty());
    }

    #[test]
    fn an_explicit_unbind_disables_the_extra_m2_hold_even_on_the_iris_scheme() {
        let mut map = Keymap::default();
        let mut keys = WindowKeys::default();
        assert_eq!(
            press(&mut keys, &map, Content::Video, "d"),
            Decision::Control("d")
        );
        map.confirm(
            map.edit(Command::HoldSpeedBoost, Content::Video, Edit::Disable)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(press(&mut keys, &map, Content::Video, "d"), Decision::Local);
        assert_eq!(keys.release(None, &Chord::parse("d").unwrap()), None);
    }
    #[test]
    fn appearance_recovery_never_repeats_or_escapes_composition() {
        for host in [Host::Mac, Host::Other] {
            let mut keys = WindowKeys::default();
            let map = Keymap::new(host, Scheme::Mpv);
            let key = Chord::parse(if host == Host::Mac {
                "cmd-alt-shift-r"
            } else {
                "ctrl-alt-shift-r"
            })
            .unwrap();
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
        let map = Keymap::default();
        let mut keys = WindowKeys::default();
        assert_eq!(
            press(&mut keys, &map, Content::Video, "="),
            Decision::Command(Command::ZoomIn)
        );
        assert_eq!(
            press(&mut keys, &map, Content::Video, "-"),
            Decision::Command(Command::ZoomOut)
        );
        assert_eq!(
            press(&mut keys, &map, Content::Image, "="),
            Decision::Control("=")
        );
        assert_eq!(
            press(&mut keys, &map, Content::Image, "-"),
            Decision::Control("-")
        );
    }
}
