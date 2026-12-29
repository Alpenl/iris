//! Byte conversion only. The profile owner or an authorized picker supplies
//! the input and decides whether an approved change may be saved.
use iris_app::shortcuts::{Bindings, Content, Error, Keymap, Preview, Scheme};
use iris_base::bounded_json::{self, BoundedJsonError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MAX_BYTES: usize = 256 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    scheme: String,
    overrides: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    extra_bindings: BTreeMap<String, Vec<String>>,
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

fn parse(bytes: &[u8]) -> Result<Bindings, FileError> {
    let data: Document = bounded_json::decode_exact(bytes, MAX_BYTES)?;
    let profile = Bindings {
        scheme: Scheme::from_id(&data.scheme).ok_or(FileError::Invalid)?,
        overrides: data.overrides,
        extra_bindings: data.extra_bindings,
    };
    Ok(profile)
}

pub fn preview_for_json(
    current: &Keymap,
    content: Content,
    bytes: &[u8],
) -> Result<Preview, FileError> {
    let preview = current
        .import_for(content, parse(bytes)?)
        .map_err(FileError::Binding)?;
    export_for_json(preview.candidate(), content)?;
    Ok(preview)
}

pub fn preview_json(current: &Keymap, bytes: &[u8]) -> Result<Preview, FileError> {
    let preview = current.import(parse(bytes)?).map_err(FileError::Binding)?;
    // Bound the encoded bytes as well as the source before asking for consent.
    export_json(preview.candidate())?;
    Ok(preview)
}

pub fn export_json(current: &Keymap) -> Result<Vec<u8>, FileError> {
    encode(current.export().map_err(FileError::Binding)?)
}

pub fn export_for_json(current: &Keymap, content: Content) -> Result<Vec<u8>, FileError> {
    encode(current.export_for(content).map_err(FileError::Binding)?)
}

fn encode(profile: Bindings) -> Result<Vec<u8>, FileError> {
    let document = Document {
        scheme: profile.scheme.id().into(),
        overrides: profile.overrides,
        extra_bindings: profile.extra_bindings,
    };
    Ok(bounded_json::encode(&document, MAX_BYTES)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::shortcuts::Command;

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
