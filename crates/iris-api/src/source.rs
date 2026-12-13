use crate::integer::Id;
use serde::{Deserialize, Serialize};

/// Authenticated or public HTTP(S) resource fetched by the host under the plugin's
/// own `NetworkGrant` (reused by `StreamSpec`, `SourceEntry`, and `Widget::ListItem`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteResource {
    pub url: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub origin_grant: Option<Id>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceManageAction {
    Configure,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Video,
    Photo,
    Audio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceEntryKind {
    Folder,
    Video,
    Photo,
    Audio,
    Live,
}

/// Structured failure category attached to `HostCommand::SourceError` so the host
/// can offer appropriate recovery actions without sniffing localized error strings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceErrorKind {
    /// Transient network, timeout, backpressure, or unclassified failure -> Retry.
    #[default]
    Network,
    /// Credentials rejected or missing (e.g. HTTP 401/403) -> Update credentials + Retry.
    Auth,
    /// Invalid endpoint, protocol/auth mode, or quota/path configuration -> Retry + Edit settings.
    Config,
    /// Target folder or resource was not found (e.g. HTTP 404) -> Retry + Edit settings.
    NotFound,
}

/// Quality / CDN route variant for a playable stream (e.g. 4K, 1080P, Backup).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamVariant {
    pub id: String,
    pub label: String,
}

#[cfg(test)]
mod tests {
    use super::{MediaKind, SourceEntryKind, SourceErrorKind, SourceManageAction, StreamVariant};

    #[test]
    fn shared_source_value_types_roundtrip() {
        assert_eq!(
            serde_json::to_string(&SourceManageAction::Configure).unwrap(),
            r#""configure""#
        );
        assert_eq!(
            serde_json::to_string(&SourceManageAction::Remove).unwrap(),
            r#""remove""#
        );
        assert_eq!(
            serde_json::to_string(&MediaKind::Video).unwrap(),
            r#""video""#
        );
        assert_eq!(
            serde_json::to_string(&SourceEntryKind::Live).unwrap(),
            r#""live""#
        );
        assert_eq!(
            serde_json::to_string(&[
                SourceErrorKind::Network,
                SourceErrorKind::Auth,
                SourceErrorKind::Config,
                SourceErrorKind::NotFound,
            ])
            .unwrap(),
            r#"["network","auth","config","not_found"]"#
        );
        assert_eq!(SourceErrorKind::default(), SourceErrorKind::Network);
        let variant = StreamVariant {
            id: "1080p".into(),
            label: "1080P".into(),
        };
        let encoded = serde_json::to_string(&variant).unwrap();
        let decoded: StreamVariant = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, variant);
        assert!(
            serde_json::from_str::<StreamVariant>(r#"{"id":"1080p","label":"1080P","extra":1}"#)
                .is_err()
        );
    }
}
