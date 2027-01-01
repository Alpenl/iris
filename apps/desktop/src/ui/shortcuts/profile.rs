//! Byte conversion only. The profile owner or an authorized picker supplies
//! the input and decides whether an approved change may be saved.
use iris_app::shortcuts::{
    Bindings, Command, Content, Error, Gesture, GestureAction, Keyboard, Keymap, Preview, Scheme,
    ScopedKeys,
};
use iris_base::bounded_json::{self, BoundedJsonError};
use iris_data::config::{KEYMAP_MAX_BYTES, SavedKeymap};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MAX_BYTES: usize = 256 * 1024;
fn scope_id(content: Content) -> &'static str {
    match content {
        Content::Video => "video",
        Content::Audio => "audio",
        Content::Image => "image",
        Content::Document => "document",
        Content::Idle => "idle",
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    scheme: String,
    // Legacy flat documents have no scope. New projections keep their
    // destination even if moved, renamed or emptied before reimport.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    scope: String,
    overrides: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    extra_bindings: BTreeMap<String, Vec<String>>,
    #[serde(default, deserialize_with = "explicit_gestures")]
    gestures: Option<GestureRows>,
}

pub(in crate::ui) type GestureRows = BTreeMap<String, BTreeMap<String, String>>;

// Absence leaves the chosen scope on its factory defaults. An explicitly
// empty map disables all its gestures. Null is not a valid assignment.
fn explicit_gestures<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<GestureRows>, D::Error> {
    GestureRows::deserialize(de).map(Some)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileError {
    Invalid,
    TooLarge,
    Binding(Error),
}

impl From<BoundedJsonError> for FileError {
    fn from(error: BoundedJsonError) -> Self {
        match error {
            BoundedJsonError::Invalid => Self::Invalid,
            BoundedJsonError::QuotaExceeded => Self::TooLarge,
        }
    }
}

fn decode_gestures(
    rows: GestureRows,
    target: Option<Content>,
) -> Result<BTreeMap<(Content, Gesture), GestureAction>, FileError> {
    let mut gestures = BTreeMap::new();
    for (scope, rows) in rows {
        let content = Content::ALL
            .into_iter()
            .find(|&item| scope_id(item) == scope)
            .ok_or(FileError::Invalid)?;
        if target.is_some_and(|expected| expected != content) {
            return Err(FileError::Binding(Error::Scoped));
        }
        if rows.is_empty() {
            return Err(FileError::Invalid);
        }
        for (name, choice) in rows {
            let gesture = Gesture::from_id(&name).ok_or(FileError::Invalid)?;
            let action = GestureAction::from_id(&choice).ok_or(FileError::Invalid)?;
            gestures.insert((content, gesture), action);
        }
    }
    Ok(gestures)
}

pub(in crate::ui) fn recorded_gestures(rows: GestureRows) -> Result<Bindings, FileError> {
    let bindings = Bindings {
        gestures: decode_gestures(rows, None)?,
        ..Bindings::default()
    };
    Keymap::default()
        .import(bindings.clone())
        .map_err(FileError::Binding)?;
    Ok(bindings)
}

pub(in crate::ui) fn gesture_rows(bindings: &Bindings) -> GestureRows {
    let mut rows = GestureRows::new();
    for (&(content, gesture), action) in &bindings.gestures {
        rows.entry(scope_id(content).into())
            .or_default()
            .insert(gesture.id().into(), action.id().into());
    }
    rows
}

fn parse(bytes: &[u8], target: Option<Content>) -> Result<Bindings, FileError> {
    let data: Document = bounded_json::decode_exact(bytes, MAX_BYTES)?;
    if !data.scope.is_empty() && target.map(scope_id) != Some(data.scope.as_str()) {
        return Err(FileError::Binding(Error::Scoped));
    }
    let gestures = match data.gestures {
        Some(rows) => decode_gestures(rows, target)?,
        None => {
            let mut defaults = Bindings::default().gestures;
            defaults.retain(|(scope, _), _| target.is_none_or(|t| t == *scope));
            defaults
        }
    };
    let profile = Bindings {
        scheme: Scheme::from_id(&data.scheme).ok_or(FileError::Invalid)?,
        overrides: data.overrides,
        extra_bindings: data.extra_bindings,
        gestures,
    };
    Ok(profile)
}

pub fn preview_for_json(
    current: &Keymap,
    content: Content,
    bytes: &[u8],
) -> Result<Preview, FileError> {
    let preview = current
        .import_for(content, parse(bytes, Some(content))?)
        .map_err(FileError::Binding)?;
    export_for_json(preview.candidate(), content)?;
    Ok(preview)
}

pub fn preview_json(current: &Keymap, bytes: &[u8]) -> Result<Preview, FileError> {
    let preview = current
        .import(parse(bytes, None)?)
        .map_err(FileError::Binding)?;
    // Bound the encoded bytes as well as the source before asking for consent.
    export_json(preview.candidate())?;
    Ok(preview)
}

pub fn export_json(current: &Keymap) -> Result<Vec<u8>, FileError> {
    encode(current.export().map_err(FileError::Binding)?, None)
}

// SavedKeymap carries the scheme outside the payload. Gestures are stored
// separately in playback-controls.json, including explicit disabled slots.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    overrides: BTreeMap<String, String>,
    extra_bindings: BTreeMap<String, Vec<String>>,
    edits: Vec<StoredEdit>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredEdit {
    scope: String,
    command: String,
    #[serde(deserialize_with = "Option::deserialize")]
    primary: Option<String>,
    extras: Vec<String>,
    selected: Vec<String>,
}

pub(in crate::ui) fn validate_keyboard(saved: &SavedKeymap) -> bool {
    restore_keyboard(&Keymap::default(), saved)
        .and_then(|preview| save_keyboard(preview.candidate()))
        .is_ok()
}

pub(in crate::ui) fn save_keyboard(current: &Keymap) -> Result<SavedKeymap, FileError> {
    let keys = current.keyboard();
    let stored = Stored {
        overrides: keys.overrides,
        extra_bindings: keys.extra_bindings,
        edits: keys
            .edits
            .into_iter()
            .map(|((content, command), row)| StoredEdit {
                scope: scope_id(content).into(),
                command: command.id().into(),
                primary: row.primary,
                extras: row.extras,
                selected: row.selected,
            })
            .collect(),
    };
    let encoded = bounded_json::encode(&stored, KEYMAP_MAX_BYTES)?;
    Ok(SavedKeymap {
        scheme: keys.scheme.id().into(),
        payload: String::from_utf8(encoded).map_err(|_| FileError::Invalid)?,
    })
}

pub(in crate::ui) fn restore_keyboard(
    current: &Keymap,
    saved: &SavedKeymap,
) -> Result<Preview, FileError> {
    let scheme = Scheme::from_id(&saved.scheme).ok_or(FileError::Invalid)?;
    let stored: Stored = bounded_json::decode_exact(saved.payload.as_bytes(), KEYMAP_MAX_BYTES)?;
    let mut edits = BTreeMap::new();
    for row in stored.edits {
        let content = Content::ALL
            .into_iter()
            .find(|&c| scope_id(c) == row.scope)
            .ok_or(FileError::Invalid)?;
        let command = Command::from_id(&row.command).ok_or(FileError::Invalid)?;
        let keys = ScopedKeys {
            primary: row.primary,
            extras: row.extras,
            selected: row.selected,
        };
        if edits.insert((content, command), keys).is_some() {
            return Err(FileError::Invalid);
        }
    }
    current
        .restore_keyboard(Keyboard {
            scheme,
            overrides: stored.overrides,
            extra_bindings: stored.extra_bindings,
            edits,
        })
        .map_err(FileError::Binding)
}

pub fn export_for_json(current: &Keymap, content: Content) -> Result<Vec<u8>, FileError> {
    encode(
        current.export_for(content).map_err(FileError::Binding)?,
        Some(content),
    )
}

fn encode(profile: Bindings, scope: Option<Content>) -> Result<Vec<u8>, FileError> {
    let document = Document {
        gestures: Some(gesture_rows(&profile)),
        scheme: profile.scheme.id().into(),
        scope: scope.map_or("", scope_id).into(),
        overrides: profile.overrides,
        extra_bindings: profile.extra_bindings,
    };
    Ok(bounded_json::encode(&document, MAX_BYTES)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::shortcuts::Edit;

    #[test]
    fn invalid_scopes_owners_and_lossy_checkpoint_fields_block_a_profile_write() {
        let original = Keymap::default();
        let row = r#"{"scope":"video","command":"toggle_pause","primary":"f8","extras":[],"selected":["f8"]}"#;
        let slot = |rows: &str| SavedKeymap {
            scheme: Scheme::Iris.id().into(),
            payload: format!(r#"{{"overrides":{{}},"extra_bindings":{{}},"edits":[{rows}]}}"#),
        };
        assert!(validate_keyboard(&slot(row)));
        for bad in [
            format!("{row},{row}"),
            row.replace("video", "image"),
            row.replace("video", "unknown"),
            row.replace("toggle_pause", "not_a_command"),
            row.replace("f8", "tab"),
            row.replace("[\"f8\"]", "[\"f9\"]"),
            row.replace("[\"f8\"]", "[\"f8\",\"f8\"]"),
            row.replace("\"primary\":\"f8\",", ""),
            row.replace("\"extras\":[]", "\"extras\":[\"x\",\"y\",\"z\",\"q\"]"),
            row.replace("\"extras\":[]", "\"extras\":[\"alt-\"]"),
            row.replace("\"extras\":[]", "\"extras\":[],\"future\":true"),
        ] {
            assert!(!validate_keyboard(&slot(&bad)), "{bad}");
        }
        let mut oversized = slot("");
        oversized.payload.push_str(&" ".repeat(KEYMAP_MAX_BYTES));
        assert_eq!(
            restore_keyboard(&original, &oversized).err(),
            Some(FileError::TooLarge)
        );
        let mut wrong_family = slot("");
        wrong_family.scheme = "unknown".into();
        assert!(!validate_keyboard(&wrong_family));
        assert_eq!(original.export(), Ok(Bindings::default()));
    }

    #[test]
    fn keyboard_checkpoint_keeps_different_scopes_and_winners_without_replacing_device_gestures() {
        use Command::*;
        use Content::*;
        for scheme in Scheme::ALL {
            let mut map = Keymap::default();
            let mut base = Bindings {
                scheme,
                ..Default::default()
            };
            base.overrides.insert("volume_up".into(), "f8".into());
            base.overrides.insert("volume_down".into(), "F8".into());
            base.overrides
                .insert("plugin:absent:open".into(), "f9".into());
            map.confirm(map.import(base).unwrap()).unwrap();
            for (scope, command, action) in [
                (Video, TogglePause, Edit::Replace("f12")),
                (Video, VolumeDown, Edit::Replace("f8")),
                (Video, VolumeDown, Edit::Add("alt-g")),
                (Audio, ToggleMute, Edit::Disable),
                (Audio, VolumeUp, Edit::Reset),
            ] {
                map.confirm(map.edit(command, scope, action).unwrap())
                    .unwrap();
            }
            assert_eq!(map.export(), Err(Error::Scoped));
            let saved = save_keyboard(&map).unwrap();
            let mut other = Keymap::default();
            other
                .confirm(other.edit_gesture(Video, Gesture::Click, None).unwrap())
                .unwrap();
            let proposal = restore_keyboard(&other, &saved).unwrap();
            assert!(proposal.gesture_changes().is_empty());
            other.confirm(proposal).unwrap();
            assert_eq!(other.gesture(Video, Gesture::Click), None);
            assert_eq!(other.keys(VolumeDown, Video), map.keys(VolumeDown, Video));
            assert!(other.keys(VolumeUp, Video).is_empty());
            assert!(other.keys(ToggleMute, Audio).is_empty());
            assert_eq!(other.recorded(TogglePause, Video), ["f12"]);
            assert_eq!(other.recorded(TogglePause, Audio), ["space"]);
            assert_eq!(other.conflicts(), map.conflicts());
            assert!(!other.customized(VolumeUp, Audio));
            assert_eq!(save_keyboard(&other).unwrap(), saved);
        }
    }

    #[test]
    fn a_scoped_file_cannot_be_renamed_into_a_full_import_or_another_category() {
        let mut map = Keymap::default();
        map.confirm(
            map.edit(Command::TogglePause, Content::Video, Edit::Replace("f8"))
                .unwrap(),
        )
        .unwrap();
        let other = Keymap::default();
        for content in Content::ALL {
            let bytes = export_for_json(&map, content).unwrap();
            assert!(matches!(
                preview_json(&other, &bytes),
                Err(FileError::Binding(Error::Scoped))
            ));
            for destination in Content::ALL {
                let review = preview_for_json(&other, destination, &bytes);
                if content == destination {
                    let candidate = review.unwrap();
                    assert_eq!(
                        candidate.candidate().export_for(content),
                        map.export_for(content)
                    );
                    assert_eq!(
                        candidate
                            .candidate()
                            .recorded(Command::TogglePause, Content::Audio),
                        ["space"]
                    );
                } else {
                    assert!(matches!(review, Err(FileError::Binding(Error::Scoped))));
                }
            }
        }
        let legacy = br#"{"scheme":"iris_default","overrides":{"toggle_pause":"f8"}}"#;
        let scoped = preview_for_json(&other, Content::Video, legacy).unwrap();
        assert_eq!(
            scoped
                .candidate()
                .recorded(Command::TogglePause, Content::Video),
            ["f8"]
        );
        assert_eq!(
            scoped
                .candidate()
                .recorded(Command::TogglePause, Content::Audio),
            ["space"]
        );
        assert!(preview_json(&other, legacy).is_ok());
    }

    #[test]
    fn gesture_documents_roundtrip_scope_defaults_and_explicit_disabling() {
        let mut map = Keymap::default();
        let legacy = br#"{"scheme":"iris_default","overrides":{}}"#;
        let disabled = br#"{"scheme":"iris_default","overrides":{},"gestures":{}}"#;
        let unbound = preview_json(&map, disabled).unwrap();
        assert_eq!(
            unbound.candidate().gesture(Content::Video, Gesture::Click),
            None
        );
        let encoded = export_json(unbound.candidate()).unwrap();
        assert_eq!(
            preview_json(&map, &encoded).unwrap().candidate().export(),
            unbound.candidate().export()
        );
        assert!(
            preview_json(
                &map,
                br#"{"scheme":"iris_default","overrides":{},"gestures":null}"#
            )
            .is_err()
        );
        let sample = br#"{"scheme":"iris_default","overrides":{},"gestures":{"video":{"middle_click":"toggle_mute","side_buttons":"media_prev_next"},"audio":{"ctrl_wheel":"volume"}}}"#;
        let preview = preview_json(&map, sample).unwrap();
        assert_eq!(preview.gesture_changes().len(), 14);
        assert_eq!(map.export(), Ok(Bindings::default()));
        map.confirm(preview).unwrap();
        let saved = export_json(&map).unwrap();
        let next = Keymap::default();
        let review = preview_json(&next, &saved).unwrap();
        assert_eq!(review.candidate().export(), map.export());
        let video = export_for_json(&map, Content::Video).unwrap();
        assert!(!std::str::from_utf8(&video).unwrap().contains("ctrl_wheel"));
        assert!(matches!(
            preview_for_json(&next, Content::Audio, &video),
            Err(FileError::Binding(Error::Scoped))
        ));
        let reset = preview_for_json(&map, Content::Video, legacy).unwrap();
        assert_eq!(reset.gesture_changes().len(), 6);
        map.confirm(reset).unwrap();
        assert_eq!(
            map.gesture(Content::Video, Gesture::Middle),
            Some(GestureAction::Fullscreen)
        );
        assert_eq!(
            map.gesture(Content::Audio, Gesture::ControlWheel),
            Some(GestureAction::Volume)
        );
    }

    #[test]
    fn a_file_cannot_bind_quit_privacy_or_a_duplicate_mouse_action() {
        let current = Keymap::default();
        let both = br#"{"scheme":"iris_default","overrides":{},"gestures":{"video":{"single_click_pause":"toggle_playback","video_double_click":"toggle_fullscreen"}}}"#;
        let proposal = preview_json(&current, both).unwrap();
        assert_eq!(
            proposal.candidate().gesture(Content::Video, Gesture::Click),
            Some(GestureAction::Pause)
        );
        assert_eq!(
            proposal
                .candidate()
                .gesture(Content::Video, Gesture::DoubleClick),
            Some(GestureAction::Fullscreen)
        );
        for rows in [
            r#"{"video":{"middle_click":"quit"}}"#,
            r#"{"video":{"middle_click":"toggle_privacy_mode"}}"#,
            r#"{"image":{"middle_click":"photo_trash"}}"#,
            r#"{"video":{"middle_click":"open_file"}}"#,
            r#"{"video":{"side_buttons":"open_palette"}}"#,
            r#"{"video":{"video_wheel":"volume","video_\u0077heel":"speed"}}"#,
            r#"{"document":{"side_buttons":"media_prev_next"}}"#,
        ] {
            let bytes =
                format!(r#"{{"scheme":"iris_default","overrides":{{}},"gestures":{rows}}}"#);
            assert!(preview_json(&current, bytes.as_bytes()).is_err());
        }
        assert_eq!(current.export(), Ok(Bindings::default()));
    }

    #[test]
    fn existing_files_round_trip_including_navigation_and_dormant_actions() {
        let mut current = Keymap::default();
        for id in ["iris_default", "mpv_classic", "pot_player", "iina"] {
            let bytes = format!(
                r#"{{"scheme":"{id}","overrides":{{"toggle_info":"tab","plugin:missing:open":"f9"}},"extra_bindings":{{"toggle_info":["f6"]}}}}"#
            );
            let proposed = preview_json(&current, bytes.as_bytes()).unwrap();
            assert!(
                proposed
                    .conflicts()
                    .iter()
                    .any(|c| c.command == Command::ToggleInfo && c.content == Content::Video)
            );
            current.confirm(proposed).unwrap();
            assert_eq!(current.scheme().id(), id);
            let saved = export_json(&current).unwrap();
            let roundtrip = preview_json(&Keymap::default(), &saved).unwrap();
            assert_eq!(roundtrip.candidate().export(), current.export());
        }
    }

    #[test]
    fn malformed_duplicate_and_oversized_documents_never_touch_the_live_map() {
        let current = Keymap::default();
        for bytes in [
            r#"{"scheme":"iris_default","scheme":"iina","overrides":{}}"#,
            r#"{"scheme":"iris_default","overrides":{"x":"q","\u0078":"f2"}}"#,
            r#"{"scheme":"iina","overrides":{},"unknown":0}"#,
            r#"["iina",{}]"#,
            r#"{"scheme":"other","overrides":{}}"#,
            r#"{"scheme":"pot_player","overrides":{"toggle_info":"alt-"}}"#,
        ] {
            assert!(preview_json(&current, bytes.as_bytes()).is_err());
        }
        assert!(matches!(
            preview_json(&current, &vec![b' '; MAX_BYTES + 1]),
            Err(FileError::TooLarge)
        ));
        assert_eq!(current.export(), Ok(Bindings::default()));
    }
}
