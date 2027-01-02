//! Native panel declarations and the document editing protocol.
use crate::v2::{Id, WireU64};
use serde::{Deserialize, Serialize};

pub const TEXT_DOCUMENT_BYTES: usize = 256 * 1024;
pub const TEXT_EDIT_BYTES: usize = 32 * 1024;
pub const TEXT_FORM_BYTES: usize = 4096;
pub const TEXT_WINDOW_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockEdge {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DockPanelSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub default_edge: DockEdge,
    /// Fixed at install time. Dynamic widget data cannot change an upload destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech: Option<SpeechService>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechService {
    pub endpoint: String,
    pub model: String,
}

impl SpeechService {
    /// Require a literal loopback HTTP origin or a public HTTPS name. No userinfo,
    /// queries, percent escapes or fragments in the consent label.
    pub fn validate(&self) -> Result<(), &'static str> {
        let safe = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b);
        if self.model.is_empty()
            || self.model.len() > 80
            || !self.model.bytes().all(safe)
            || self.endpoint.len() > 240
        {
            return Err("invalid transcription model or endpoint");
        }
        let (scheme, rest) = self.endpoint.split_once("://").ok_or("missing scheme")?;
        let (authority, path) = rest.split_once('/').ok_or("missing endpoint path")?;
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(h, p)| (h, Some(p)));
        if port.is_some_and(|p| {
            p.is_empty()
                || p.starts_with('0')
                || !p.bytes().all(|b| b.is_ascii_digit())
                || p.parse::<u16>().unwrap_or(0) == 0
        }) || path
            .split('/')
            .any(|s| s.is_empty() || matches!(s, "." | "..") || !s.bytes().all(safe))
            || !(scheme == "http"
                && host == "127.0.0.1"
                && port.is_some_and(|s| s.parse::<u16>().is_ok_and(|n| n >= 1024))
                || scheme == "https"
                    && crate::v2::manifest::is_valid_dns_domain(host)
                    && crate::v2::enhance::is_public_domain(&host.to_ascii_lowercase()))
        {
            return Err("invalid speech endpoint");
        }
        Ok(())
    }
}

/// Presentation and optional, user-operated tools. The document is still UTF-8 source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MarkdownOptions {
    pub time_links: bool,
    pub video_frame: bool,
    pub subtitle_cue: bool,
    pub transcription: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TextAreaHeight {
    Rows { count: u8 },
    Fill,
}
impl Default for TextAreaHeight {
    fn default() -> Self {
        Self::Rows { count: 6 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextDelivery {
    #[default]
    Submit,
    Changes,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TextAreaContent {
    Editor {
        document_id: String,
        #[serde(default)]
        media: Option<Id>,
        #[serde(default)]
        delivery: TextDelivery,
    },
    ReadOnly {
        document_id: String,
        #[serde(default)]
        media: Option<Id>,
        #[serde(default)]
        follow_tail: bool,
    },
    Form {
        #[serde(default)]
        value: String,
    },
}
impl TextAreaContent {
    pub fn document(&self) -> Option<(&str, Option<Id>)> {
        match self {
            Self::Editor {
                document_id, media, ..
            }
            | Self::ReadOnly {
                document_id, media, ..
            } => Some((document_id, *media)),
            Self::Form { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TextSurface {
    Sidebar,
    DockPanel { mount_id: Id },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditorTarget {
    pub session_id: Id,
    pub revision: WireU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TextEdit {
    Replace { text_blob: Id },
    Append { text_blob: Id },
    Splice { start: u32, end: u32, text_blob: Id },
    InsertAtSelection { text_blob: Id },
}
impl TextEdit {
    pub fn blob(self) -> Id {
        match self {
            Self::Replace { text_blob }
            | Self::Append { text_blob }
            | Self::Splice { text_blob, .. }
            | Self::InsertAtSelection { text_blob } => text_blob,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextWriteResult {
    Applied,
    InvalidArgument,
    RangeInvalid,
    StaleHandle,
    Backpressure,
    QuotaExceeded,
    Denied,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSubmitCause {
    Submit,
    Change,
    Save,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSubmitOutcome {
    Accepted,
    Rejected,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Widget,
        v2::{HostCommand, Manifest},
    };
    use serde_json::{from_value, json};
    #[test]
    fn manifest_requires_matching_version_capability_and_wasm() {
        let base = json!({"id":"demo.test","name":"Test","version":"1","entry":"plugin.wasm","api_version":"0.1.4","protocol":2,"abi":2,
 "permissions":["ui_dock_panel"],"subscribe_events":["dock_panel","text_area"],"dock_panels":[{"id":"note","title":"Notes"}]});
        let m = from_value::<Manifest>(base.clone()).unwrap();
        assert!(m.validate_extended().is_ok());
        assert_eq!(m.dock_panels[0].default_edge, DockEdge::Right);
        for (key, value) in [
            ("entry", json!(null)),
            ("api_version", json!("0.1.2")),
            ("permissions", json!([])),
            ("subscribe_events", json!(["text_area"])),
            (
                "dock_panels",
                json!([{"id":"a","title":"A"},{"id":"a","title":"B"}]),
            ),
        ] {
            let mut bad = base.clone();
            bad[key] = value;
            assert!(
                from_value::<Manifest>(bad).unwrap().validate().is_err(),
                "{key}"
            );
        }
    }
    #[test]
    fn media_audio_requires_its_api_version_entry_and_state() {
        let base = json!({"id":"demo.test","name":"Test","version":"1","entry":"plugin.wasm","api_version":"0.1.5","protocol":2,"abi":2,
 "permissions":["read_state","read_media_audio","net_http"]});
        assert!(
            from_value::<Manifest>(base.clone())
                .unwrap()
                .validate()
                .is_ok()
        );
        for (key, value) in [
            ("api_version", json!("0.1.4")),
            ("entry", json!(null)),
            ("permissions", json!(["read_media_audio"])),
        ] {
            let mut bad = base.clone();
            bad[key] = value;
            assert!(
                from_value::<Manifest>(bad).unwrap().validate().is_err(),
                "{key}"
            );
        }
    }
    #[test]
    fn local_files_are_exact_home_paths_bound_to_their_permission() {
        let base = json!({"id":"demo.test","name":"Test","version":"1","entry":"plugin.wasm","api_version":"0.1.5","protocol":2,"abi":2,
 "permissions":["read_local_files"],"local_files":["~/.demo/auth.json"]});
        let valid = |value| from_value::<Manifest>(value).unwrap().validate().is_ok();
        assert!(valid(base.clone()));
        for (key, value) in [
            ("api_version", json!("0.1.4")),
            ("entry", json!(null)),
            ("permissions", json!([])),
            ("local_files", json!([])),
            ("local_files", json!(["~/a", "~/a"])),
        ] {
            let mut bad = base.clone();
            bad[key] = value;
            assert!(!valid(bad), "{key}");
        }
        for path in [
            "/etc/passwd",
            "~",
            "~/",
            "auth.json",
            "~/../x",
            "~/./x",
            "~/a//b",
            "~/a/",
            "~/a/*",
            "~/a\\b",
            "~/C:x",
            "~/a\nb",
            "~/a. ",
            "~/~root",
        ] {
            let mut bad = base.clone();
            bad["local_files"] = json!([path]);
            assert!(!valid(bad), "{path}");
        }
    }
    #[test]
    fn strict_edits_and_document_modes() {
        let area = json!({"kind":"document","id":"body","label":"Body","content":{"kind":"editor","document_id":"a"}});
        let mut wrong = area.clone();
        wrong["content"]["value"] = json!("initial");
        assert!(from_value::<Widget>(wrong).is_err());
        assert!(matches!(
            from_value::<Widget>(area).unwrap(),
            Widget::Document {
                height: TextAreaHeight::Rows { count: 6 },
                ..
            }
        ));
        let cmd = HostCommand::WriteTextArea {
            session_id: Id(2),
            request_id: Id(3),
            base_revision: WireU64(0),
            edit: TextEdit::Replace { text_blob: Id(4) },
        };
        let mut wire = serde_json::to_value(&cmd).unwrap();
        assert_eq!(wire["session_id"], "2");
        assert_eq!(cmd.blobs(), [Id(4)]);
        wire["edit"]["extra"] = json!(true);
        assert!(from_value::<HostCommand>(wire).is_err());
    }
}

#[cfg(test)]
#[test]
fn speech_endpoint_binds_an_explicit_service() {
    let valid = |endpoint: &str| {
        SpeechService {
            endpoint: endpoint.into(),
            model: "whisper-1".into(),
        }
        .validate()
        .is_ok()
    };
    assert!(valid("http://127.0.0.1:8178/v1/audio/transcriptions"));
    assert!(valid("https://asr.example.org/v1/audio/transcriptions"));
    for url in [
        "http://example.org/asr",
        "http://127.0.0.1:80/asr",
        "https://example.org:99999/asr",
        "https://example.org/../asr",
        "https://user@example.org/asr",
        "https://example.org/asr?key=x",
    ] {
        assert!(!valid(url));
    }
}

#[cfg(test)]
#[test]
fn speech_endpoint_rejects_ip_literals_reserved_domains_invalid_hyphens_and_leading_zero_ports() {
    let valid = |endpoint: &str| {
        SpeechService {
            endpoint: endpoint.into(),
            model: "whisper-1".into(),
        }
        .validate()
        .is_ok()
    };
    // Normal controls: explicit loopback HTTP (>= 1024) and valid public HTTPS domains.
    for ok in [
        "http://127.0.0.1:8178/v1/audio/transcriptions",
        "https://asr.example.org/v1/audio/transcriptions",
        "https://asr.example.org:8443/v1/asr",
        "https://a-b.sub-1.example.org/asr",
    ] {
        assert!(valid(ok), "expected valid speech endpoint: {ok}");
    }
    // Counterexamples: IPv4 literals (metadata/loopback/private/CGNAT/hex/public),
    // reserved internal suffixes (case-insensitive & trailing dot), invalid DNS hyphens,
    // and leading-zero / empty ports.
    for bad in [
        "https://169.254.169.254/latest/asr",
        "https://127.0.0.1:22/asr",
        "https://127.0.0.1/asr",
        "https://10.0.0.1/asr",
        "https://192.168.1.1/asr",
        "https://100.64.0.1/asr",
        "https://8.8.8.8/asr",
        "https://0x7f.0.0.1/asr",
        "https://a.local/asr",
        "https://a.localhost/asr",
        "https://a.internal/asr",
        "https://A.LOCAL/asr",
        "https://a.local./asr",
        "https://-.-/asr",
        "https://-a.example.org/asr",
        "https://a-.example.org/asr",
        "https://asr.example.org:0443/asr",
        "https://asr.example.org:/asr",
        "http://127.0.0.1:08178/asr",
    ] {
        assert!(!valid(bad), "expected rejected speech endpoint: {bad}");
    }
}
