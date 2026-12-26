use super::{
    Id, WireU64,
    enhance::{Chapter, HeatRange, SkipRange},
    stream::{RemoteResource, StreamSpec},
};
use crate::{MediaKind, SelectOption, SourceEntryKind, StreamVariant};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceDescriptor {
    pub id: String,
    pub name: String,
    pub subtitle: Option<String>,
    /// A host icon name, never a URL or filesystem path.
    pub icon: Option<String>,
    /// Optional short host-rendered badge tag (e.g. `"WebDAV"`, `"云源"`), at most 24 bytes.
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default)]
    pub supports_search: bool,
    #[serde(default)]
    pub requires_auth: bool,
    pub auth_command_id: Option<String>,
    #[serde(default)]
    pub configurable: bool,
    #[serde(default)]
    pub removable: bool,
}
impl SourceDescriptor {
    pub fn validate_all(sources: &[Self]) -> Result<(), &'static str> {
        if sources.len() > 256 {
            return Err("too many sources");
        }
        let mut ids = std::collections::BTreeSet::new();
        for source in sources {
            if !crate::is_valid_id(&source.id)
                || source.name.trim().is_empty()
                || source.name.len() > 256
                || crate::manifest::has_disallowed_single_line_char(&source.name)
                || !ids.insert(&source.id)
                || source.subtitle.as_ref().is_some_and(|s| {
                    s.len() > 256 || crate::manifest::has_disallowed_single_line_char(s)
                })
                || source.icon.as_ref().is_some_and(|i| !crate::is_valid_id(i))
                || source.badge.as_ref().is_some_and(|b| {
                    b.trim().is_empty()
                        || b.len() > 24
                        || crate::manifest::has_disallowed_single_line_char(b)
                })
                || source
                    .auth_command_id
                    .as_ref()
                    .is_some_and(|id| !crate::is_valid_id(id))
            {
                return Err("invalid source descriptor");
            }
        }
        Ok(())
    }
}

/// Custom right-click context action declared on a [`SourceEntry`] (dispatches `HostEvent::SourceEntryAction`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryActionSpec {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub icon: Option<String>,
}

/// Lightweight dynamic source entry summary published via
/// [`super::HostCommand::PublishSourceSummaries`] for declarative workbench views.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceEntrySummary {
    pub entry_id: String,
    pub display_name: String,
    #[serde(default)]
    pub icon: Option<String>,
}

impl SourceEntrySummary {
    pub fn validate_all(entries: &[Self]) -> Result<(), &'static str> {
        if entries.len() > 256 {
            return Err("too many source entry summaries");
        }
        let mut ids = std::collections::BTreeSet::new();
        for entry in entries {
            if entry.entry_id.is_empty()
                || entry.entry_id.len() > 256
                || crate::manifest::has_disallowed_single_line_char(&entry.entry_id)
                || !ids.insert(entry.entry_id.as_str())
                || entry.display_name.trim().is_empty()
                || entry.display_name.len() > 256
                || crate::manifest::has_disallowed_single_line_char(&entry.display_name)
                || entry
                    .icon
                    .as_ref()
                    .is_some_and(|ic| !crate::is_valid_id(ic))
            {
                return Err("invalid source entry summary");
            }
        }
        Ok(())
    }
}

/// Optional folder breadcrumb entry returned on [`SourcePage`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BreadcrumbItem {
    pub folder_id: Option<String>,
    pub label: String,
}

/// Host-rendered metadata scoped to the owning provider and media identity.
/// Cover grants never become part of queue persistence or PlaybackSnapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MediaDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<RemoteResource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

/// Explicit user choice or a default for a newly selected source group.
/// Changing a variant keeps the session's position and is host-only.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlaybackStart {
    Beginning,
    Resume,
    At { seconds: f64 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<MediaDetails>,
    pub id: String,
    pub name: String,
    pub kind: SourceEntryKind,
    pub size: Option<WireU64>,
    pub modified_secs: Option<WireU64>,
    pub duration: Option<f64>,
    pub subtitle: Option<String>,
    #[serde(default)]
    pub variants: Vec<StreamVariant>,
    pub thumbnail: Option<RemoteResource>,
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub watched_ratio: Option<f32>,
    #[serde(default)]
    pub actions: Vec<EntryActionSpec>,
    #[serde(default)]
    pub playable_folder: bool,
}

impl SourceEntry {
    /// A directory row and its playable media may have different identities.
    pub fn playback_id(&self) -> &str {
        self.playback_id.as_deref().unwrap_or(&self.id)
    }

    pub fn is_playable(&self) -> bool {
        (self.kind != SourceEntryKind::Folder || self.playable_folder)
            && self
                .details
                .as_ref()
                .is_none_or(|d| d.unavailable_reason.is_none())
    }

    pub fn as_playlist_entry(&self, source_id: &str) -> PlaylistEntry {
        let mut details = self.details.clone();
        if let Some(thumb) = &self.thumbnail {
            details
                .get_or_insert_with(MediaDetails::default)
                .cover
                .get_or_insert_with(|| thumb.clone());
        }
        PlaylistEntry {
            source_id: source_id.to_owned(),
            entry_id: self.playback_id().to_owned(),
            title: self.name.clone(),
            kind: Some(self.kind),
            duration: self.duration,
            subtitle: self.subtitle.clone(),
            variants: self.variants.clone(),
            details,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceFilter {
    pub id: String,
    pub label: String,
    pub options: Vec<SelectOption>,
    pub selected: Option<String>,
    #[serde(default)]
    pub required: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcePage {
    /// Ordered seasons, including the current folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub siblings: Vec<SourceEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub source_id: String,
    pub folder_id: Option<String>,
    pub parent_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub entries: Vec<SourceEntry>,
    pub next_page: Option<String>,
    #[serde(default = "default_true")]
    pub authenticated: bool,
    pub auth_hint: Option<String>,
    #[serde(default)]
    pub filters: Vec<SourceFilter>,
    #[serde(default)]
    pub breadcrumbs: Vec<BreadcrumbItem>,
}
fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackSummary {
    pub id: i64,
    /// `"audio"` or `"sub"`.
    pub kind: String,
    pub title: String,
    pub lang: String,
    pub codec: String,
    pub selected: bool,
    pub external: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlaybackSnapshot {
    pub media: Option<Id>,
    pub uri: Option<String>,
    pub title: Option<String>,
    pub kind: Option<MediaKind>,
    pub position: f64,
    pub duration: f64,
    pub paused: bool,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub favorite: bool,
    pub chapter: Option<u32>,
    pub is_live: bool,
    pub buffering: bool,
    #[serde(default)]
    pub tracks: Vec<TrackSummary>,
    #[serde(default)]
    pub video_width: Option<u32>,
    #[serde(default)]
    pub video_height: Option<u32>,
    #[serde(default)]
    pub hwdec: Option<String>,
    #[serde(default)]
    pub subs_visible: bool,
    #[serde(default)]
    pub sub_delay: f64,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default)]
    pub ab_start: Option<f64>,
    #[serde(default)]
    pub ab_end: Option<f64>,
    #[serde(default)]
    pub chapters: Vec<Chapter>,
    #[serde(default)]
    pub loop_file: bool,
    #[serde(default)]
    pub on_eof: Option<String>,
    #[serde(default)]
    pub aspect: Option<String>,
    #[serde(default)]
    pub rotation: i32,
    #[serde(default)]
    pub hflip: bool,
    #[serde(default)]
    pub vflip: bool,
    #[serde(default)]
    pub audio_delay: f64,
    #[serde(default)]
    pub sub_pos: i64,
    #[serde(default)]
    pub secondary_subs_visible: bool,
    #[serde(default)]
    pub secondary_sub_track: Option<i64>,
    #[serde(default)]
    pub ended: bool,
    #[serde(default)]
    pub cache_duration: f64,
    #[serde(default)]
    pub max_volume: f64,
    #[serde(default)]
    pub video_fps: Option<f64>,
    #[serde(default)]
    pub video_codec: Option<String>,
    #[serde(default)]
    pub audio_codec: Option<String>,
    #[serde(default)]
    pub always_on_top: bool,
    #[serde(default)]
    pub sidebar_open: bool,
    #[serde(default)]
    pub sidebar_mode: Option<String>,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub theme_mode: Option<String>,
    #[serde(default)]
    pub queue_len: u32,
    #[serde(default)]
    pub queue_index: Option<u32>,
    #[serde(default)]
    pub queue_order: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedMedia {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<MediaDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_start: Option<PlaybackStart>,
    pub stream: StreamSpec,
    #[serde(default)]
    pub playlist: Vec<PlaylistEntry>,
    #[serde(default)]
    pub start_position_secs: Option<f64>,
    #[serde(default)]
    pub chapters: Vec<Chapter>,
    #[serde(default)]
    pub heat: Vec<HeatRange>,
    #[serde(default)]
    pub skip: Vec<SkipRange>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaylistEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<MediaDetails>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<StreamVariant>,
    pub source_id: String,
    pub entry_id: String,
    pub title: String,
    #[serde(default)]
    pub kind: Option<SourceEntryKind>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub subtitle: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::SourceDescriptor;

    fn valid_source() -> SourceDescriptor {
        SourceDescriptor {
            id: "nas.main".into(),
            name: "Home NAS".into(),
            subtitle: Some("https://nas.local".into()),
            icon: Some("folder".into()),
            badge: Some("WebDAV".into()),
            supports_search: true,
            requires_auth: true,
            auth_command_id: Some("login".into()),
            configurable: true,
            removable: true,
        }
    }

    #[test]
    fn source_descriptor_validate_all_checks_subtitle_and_auth_command_id() {
        assert!(SourceDescriptor::validate_all(&[valid_source()]).is_ok());

        let mut bad_sub_len = valid_source();
        bad_sub_len.subtitle = Some("a".repeat(257));
        assert!(SourceDescriptor::validate_all(&[bad_sub_len]).is_err());

        let mut bad_sub_ctrl = valid_source();
        bad_sub_ctrl.subtitle = Some("line1\nline2".into());
        assert!(SourceDescriptor::validate_all(&[bad_sub_ctrl]).is_err());

        let mut bad_auth = valid_source();
        bad_auth.auth_command_id = Some("../escape".into());
        assert!(SourceDescriptor::validate_all(&[bad_auth]).is_err());

        let mut bad_name_ctrl = valid_source();
        bad_name_ctrl.name = "NAS\0".into();
        assert!(SourceDescriptor::validate_all(&[bad_name_ctrl]).is_err());

        let mut none_badge = valid_source();
        none_badge.badge = None;
        let encoded = serde_json::to_value(&none_badge).unwrap();
        assert_eq!(encoded.get("badge"), Some(&serde_json::Value::Null));
        let explicit_null: SourceDescriptor = serde_json::from_str(
            r#"{"id":"nas.main","name":"Home NAS","subtitle":null,"icon":null,"badge":null,"auth_command_id":null}"#,
        )
        .unwrap();
        assert_eq!(explicit_null.badge, None);
    }

    #[test]
    fn source_v2_and_playback_snapshot_additive_fields_roundtrip_and_stay_backwards_compatible() {
        use super::{
            BreadcrumbItem, EntryActionSpec, PlaybackSnapshot, PlaylistEntry, ResolvedMedia,
            SourceEntry, SourceFilter, SourcePage,
        };
        use crate::{
            SourceEntryKind,
            v2::{
                WireU64,
                enhance::{Chapter, HeatRange, SkipRange},
                stream::{RemoteResource, StreamSource, StreamSpec},
            },
        };

        // Legacy minimal SourceEntry / SourceFilter / SourcePage JSON still decodes.
        let legacy_page: SourcePage = serde_json::from_str(
            r#"{"source_id":"s","folder_id":null,"parent_id":null,"title":"Root","entries":[{"id":"f1","name":"Season 1","kind":"folder","size":null,"modified_secs":null,"duration":null,"subtitle":null,"thumbnail":null}],"next_page":null,"auth_hint":null,"filters":[{"id":"sort","label":"Sort","options":[],"selected":null}]}"#,
        )
        .unwrap();
        assert!(!legacy_page.entries[0].playable_folder);
        assert!(legacy_page.entries[0].actions.is_empty());
        assert!(!legacy_page.filters[0].required);
        assert!(legacy_page.breadcrumbs.is_empty());

        // Rich v2 SourcePage round-trips cleanly.
        let rich_page = SourcePage {
            siblings: Vec::new(),
            revision: None,
            source_id: "bili".into(),
            folder_id: Some("bangumi".into()),
            parent_id: None,
            title: "Bangumi".into(),
            entries: vec![SourceEntry {
                playback_id: None,
                details: None,
                id: "s1".into(),
                name: "Season 1".into(),
                kind: SourceEntryKind::Folder,
                size: None,
                modified_secs: None,
                duration: None,
                subtitle: Some("12 eps".into()),
                variants: Vec::new(),
                thumbnail: None,
                badge: Some("4K".into()),
                description: Some("Full season".into()),
                watched_ratio: Some(0.5),
                actions: vec![EntryActionSpec {
                    id: "copy_link".into(),
                    label: "Copy Link".into(),
                    icon: Some("link".into()),
                }],
                playable_folder: true,
            }],
            next_page: None,
            authenticated: true,
            auth_hint: None,
            filters: vec![SourceFilter {
                id: "sort".into(),
                label: "Sort".into(),
                options: Vec::new(),
                selected: Some("hot".into()),
                required: true,
            }],
            breadcrumbs: vec![BreadcrumbItem {
                folder_id: None,
                label: "Home".into(),
            }],
        };
        assert_eq!(
            serde_json::from_str::<SourcePage>(&serde_json::to_string(&rich_page).unwrap())
                .unwrap(),
            rich_page
        );

        // ResolvedMedia + PlaylistEntry additive fields round-trip cleanly.
        let resolved = ResolvedMedia {
            details: None,
            playlist_index: None,
            default_start: None,
            stream: StreamSpec {
                source_id: Some("bili".into()),
                entry_id: Some("ep1".into()),
                title: Some("EP 1".into()),
                kind: Some(SourceEntryKind::Video),
                is_live: false,
                source: StreamSource::DirectHttp {
                    primary: RemoteResource {
                        url: "https://cdn.example/video.mp4".into(),
                        headers: Vec::new(),
                        origin_grant: None,
                    },
                    fallback_urls: Vec::new(),
                    identity: None,
                },
                variants: Vec::new(),
                active_variant: None,
                audio_tracks: Vec::new(),
                subtitles: Vec::new(),
            },
            playlist: vec![PlaylistEntry {
                details: None,
                variants: Vec::new(),
                source_id: "bili".into(),
                entry_id: "ep2".into(),
                title: "EP 2".into(),
                kind: Some(SourceEntryKind::Video),
                duration: Some(1440.0),
                subtitle: Some("1080p".into()),
            }],
            start_position_secs: Some(42.5),
            chapters: vec![Chapter {
                start_ms: WireU64(0),
                title: "OP".into(),
            }],
            heat: vec![HeatRange {
                start_ms: WireU64(1000),
                end_ms: WireU64(5000),
                intensity: 80,
            }],
            skip: vec![SkipRange {
                start_ms: WireU64(0),
                end_ms: WireU64(90_000),
                label: "OP".into(),
            }],
        };
        assert_eq!(
            serde_json::from_str::<ResolvedMedia>(&serde_json::to_string(&resolved).unwrap())
                .unwrap(),
            resolved
        );

        // Rich PlaybackSnapshot round-trips with all new additive fields.
        let snap = PlaybackSnapshot {
            chapters: vec![Chapter {
                start_ms: WireU64(0),
                title: "Intro".into(),
            }],
            loop_file: true,
            on_eof: Some("repeat_all".into()),
            aspect: Some("ratio16x9".into()),
            rotation: 90,
            hflip: true,
            vflip: false,
            audio_delay: 0.25,
            sub_pos: 95,
            secondary_subs_visible: true,
            secondary_sub_track: Some(2),
            ended: false,
            cache_duration: 12.5,
            max_volume: 150.0,
            video_fps: Some(23.976),
            video_codec: Some("hevc".into()),
            audio_codec: Some("aac".into()),
            always_on_top: true,
            sidebar_open: true,
            sidebar_mode: Some("browse".into()),
            locale: Some("en".into()),
            theme_mode: Some("dark".into()),
            queue_len: 10,
            queue_index: Some(3),
            queue_order: Some("shuffle".into()),
            ..PlaybackSnapshot::default()
        };
        assert_eq!(
            serde_json::from_str::<PlaybackSnapshot>(&serde_json::to_string(&snap).unwrap())
                .unwrap(),
            snap
        );
    }

    #[test]
    fn source_entry_summary_validates_uniqueness_controls_and_strict_roundtrip() {
        use super::SourceEntrySummary;

        let valid = vec![
            SourceEntrySummary {
                entry_id: "ep1".into(),
                display_name: "Episode 1".into(),
                icon: Some("film".into()),
            },
            SourceEntrySummary {
                entry_id: "ep2".into(),
                display_name: "Episode 2".into(),
                icon: None,
            },
        ];
        assert!(SourceEntrySummary::validate_all(&valid).is_ok());

        // Roundtrip includes explicit null icon for decode_exact parity.
        let encoded = serde_json::to_value(&valid[1]).unwrap();
        assert_eq!(encoded.get("icon"), Some(&serde_json::Value::Null));
        assert!(
            serde_json::from_str::<SourceEntrySummary>(
                r#"{"entry_id":"ep1","display_name":"Ep 1","extra":1}"#
            )
            .is_err()
        );

        // Duplicate entry_id rejected.
        let dup = vec![valid[0].clone(), valid[0].clone()];
        assert!(SourceEntrySummary::validate_all(&dup).is_err());

        // Empty display_name, bidi control, or invalid icon rejected.
        assert!(
            SourceEntrySummary::validate_all(&[SourceEntrySummary {
                entry_id: "ep3".into(),
                display_name: "   ".into(),
                icon: None,
            }])
            .is_err()
        );
        assert!(
            SourceEntrySummary::validate_all(&[SourceEntrySummary {
                entry_id: "ep3".into(),
                display_name: "bad\u{202E}name".into(),
                icon: None,
            }])
            .is_err()
        );
        assert!(
            SourceEntrySummary::validate_all(&[SourceEntrySummary {
                entry_id: "ep3".into(),
                display_name: "OK".into(),
                icon: Some("../bad".into()),
            }])
            .is_err()
        );
    }
}
