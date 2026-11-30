//! Media stats, pure playback snapshot queries, audio device enumeration, and JSON
//! track/chapter parsers for [`Session`].

use std::path::Path;

use crate::library::Kind;
use crate::media_uri::MediaUri;

use super::Session;
use super::model::{AudioDevice, BackendDiagnostics, Chapter, MediaStats, Track, TrackKind};

/// Pure-data query snapshot of [`Session`] state and raw identity metadata,
/// containing zero plugin or protocol (`iris-api`) dependencies. Identity-sharing
/// and `ReadState` privacy filtering belong to the plugin host facade.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackSnapshotInput {
    pub kind: Option<Kind>,
    pub media_uri: Option<MediaUri>,
    pub local_file_name: Option<String>,
    pub current_title: Option<String>,
    pub private_identity: bool,
    pub position: f64,
    pub duration: f64,
    pub paused: bool,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub current_chapter: i64,
    pub is_live: bool,
    pub buffering: bool,
}

impl PlaybackSnapshotInput {
    pub(super) fn from_machine(machine: &super::machine::PlayerMachine) -> Self {
        let state = &machine.state;
        Self {
            kind: machine.kind(),
            media_uri: machine.current_media_uri(),
            local_file_name: machine
                .current_path()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned()),
            current_title: machine.current_title().map(str::to_owned),
            private_identity: machine.private_identity(),
            position: state.time_pos,
            duration: state.duration,
            paused: state.paused,
            volume: state.volume,
            muted: state.muted,
            speed: state.speed,
            current_chapter: state.current_chapter,
            is_live: state.is_live,
            buffering: state.buffering,
        }
    }
}

impl Session {
    /// Returns a pure-data snapshot query structure for decoupled presentation/plugin facades.
    pub fn playback_snapshot_input(&self) -> PlaybackSnapshotInput {
        PlaybackSnapshotInput::from_machine(&self.machine)
    }

    pub fn tracks_of(&self, kind: TrackKind) -> Vec<&Track> {
        self.machine
            .state
            .tracks
            .iter()
            .filter(|t| t.kind == kind)
            .collect()
    }

    pub fn selected_track(&self, kind: TrackKind) -> Option<&Track> {
        self.machine
            .state
            .tracks
            .iter()
            .find(|t| t.kind == kind && t.selected)
    }

    pub fn chapter_index_at(&self, time: f64) -> Option<(usize, &Chapter)> {
        self.machine
            .state
            .chapters
            .iter()
            .enumerate()
            .rfind(|(_, c)| c.time <= time + 0.05)
    }

    /// Queries a fixed read-only set of backend properties for headless verification.
    pub fn backend_diagnostics(&self) -> BackendDiagnostics {
        let prop_str = |name: &str| self.mpv.get_property_string(name).unwrap_or_default();
        BackendDiagnostics {
            mpv_version: prop_str("mpv-version"),
            ffmpeg_version: prop_str("ffmpeg-version"),
            access_references: prop_str("access-references"),
            demuxer: prop_str("demuxer"),
            file_format: prop_str("file-format"),
            vf: prop_str("vf"),
            out_pixel_format: prop_str("video-out-params/pixelformat"),
            avsync: self
                .mpv
                .get_property_f64("avsync")
                .ok()
                .filter(|v| v.is_finite()),
            track_count: prop_str("track-list/count").parse::<u32>().unwrap_or(0),
            paused: prop_str("pause") == "yes",
        }
    }

    /// Queries available audio output devices reported by libmpv. This blocks on the
    /// mpv core; the UI reads the list carried by [`SessionEvent::AudioDevices`] instead.
    pub fn audio_devices(&self) -> Vec<AudioDevice> {
        audio_devices_or_auto(
            self.mpv
                .get_property_string("audio-device-list")
                .ok()
                .map(|raw| parse_audio_device_list_json(&raw))
                .unwrap_or_default(),
        )
    }

    /// Queries detailed media / decoder stats on demand (only when Info panel is open).
    pub fn media_stats(&self) -> MediaStats {
        let path = self.current();
        let file_name = path
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .or_else(|| self.current_title().map(str::to_owned))
            .unwrap_or_default();
        let file_size = path
            .filter(|p| !crate::library::is_slow_network_path(p))
            .and_then(|p| std::fs::metadata(p).ok())
            .map_or(0, |m| m.len());
        let prop_str = |name: &str| self.mpv.get_property_string(name).unwrap_or_default();
        let prop_f64 = |name: &str| {
            self.mpv
                .get_property_f64(name)
                .ok()
                .filter(|v| v.is_finite())
        };
        let prop_i64 = |name: &str| {
            self.mpv
                .get_property_string(name)
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
        };
        let (w, h) = self.source_pixel_size();
        MediaStats {
            file_name,
            file_size,
            file_format: prop_str("file-format"),
            resolution: (w > 0 && h > 0).then_some((w, h)),
            video_codec: prop_str("video-codec"),
            video_fps: prop_f64("estimated-vf-fps").or_else(|| prop_f64("container-fps")),
            video_bitrate: prop_f64("video-bitrate"),
            pixel_format: prop_str("video-params/pixelformat"),
            hwdec: self.machine.state.hwdec.clone(),
            dropped_frames: prop_i64("frame-drop-count"),
            audio_codec: prop_str("audio-codec-name"),
            audio_channels: prop_str("audio-params/channels"),
            audio_sample_rate: prop_i64("audio-params/samplerate"),
            audio_bitrate: prop_f64("audio-bitrate"),
            photo_colour: self.machine.state.photo_colour,
            photo_exif: self.machine.state.photo_exif.clone(),
        }
    }

    /// Refreshes only the live-changing playback metrics on an existing `MediaStats` snapshot.
    pub fn refresh_dynamic_stats(&self, stats: &mut MediaStats) {
        let prop_f64 = |name: &str| {
            self.mpv
                .get_property_f64(name)
                .ok()
                .filter(|v| v.is_finite())
        };
        let prop_i64 = |name: &str| {
            self.mpv
                .get_property_string(name)
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
        };
        let (w, h) = self.source_pixel_size();
        stats.resolution = (w > 0 && h > 0).then_some((w, h));
        stats.hwdec.clone_from(&self.machine.state.hwdec);
        match self.kind() {
            Some(Kind::Video) => {
                stats.video_fps =
                    prop_f64("estimated-vf-fps").or_else(|| prop_f64("container-fps"));
                stats.video_bitrate = prop_f64("video-bitrate");
                stats.dropped_frames = prop_i64("frame-drop-count");
            }
            Some(Kind::Audio) => {
                stats.audio_bitrate = prop_f64("audio-bitrate");
            }
            _ => {}
        }
    }

    fn source_pixel_size(&self) -> (i64, i64) {
        let prop_i64 = |name: &str| {
            self.mpv
                .get_property_string(name)
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|&v| v > 0)
        };
        if let (Some(w), Some(h)) = (prop_i64("video-params/w"), prop_i64("video-params/h")) {
            if self.display_axes_swapped() {
                (h, w)
            } else {
                (w, h)
            }
        } else {
            self.display_size()
        }
    }

    pub(super) fn refresh_chapters(&mut self) {
        if self.enhancements.timeline_owner.is_some() {
            return;
        }
        let Ok(raw) = self.mpv.get_property_string("chapter-list") else {
            self.machine.state.chapters.clear();
            return;
        };
        self.machine.state.chapters = parse_chapter_list_json(&raw);
    }

    pub(super) fn refresh_tracks(&mut self) {
        let Ok(raw) = self.mpv.get_property_string("track-list") else {
            self.machine.state.tracks.clear();
            return;
        };
        self.machine.state.tracks = parse_track_list_json(&raw);
    }
}

pub(super) fn parse_track_list_json(raw: &str) -> Vec<Track> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let mut tracks = Vec::with_capacity(items.len().min(64));
    for (i, item) in items.iter().take(64).enumerate() {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let kind = match obj.get("type").and_then(|v| v.as_str()) {
            Some("audio") => TrackKind::Audio,
            Some("sub") => TrackKind::Sub,
            _ => continue,
        };
        let id = obj
            .get("id")
            .and_then(|v| v.as_i64())
            .unwrap_or(i as i64 + 1);
        let str_field = |k: &str| {
            obj.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        };
        let bool_field = |k: &str| obj.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        tracks.push(Track {
            id,
            kind,
            title: str_field("title"),
            lang: str_field("lang"),
            codec: str_field("codec"),
            selected: bool_field("selected"),
            external: bool_field("external"),
        });
    }
    tracks
}

pub(super) fn parse_chapter_list_json(raw: &str) -> Vec<Chapter> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let mut chapters = Vec::with_capacity(items.len().min(128));
    for item in items.iter().take(128) {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let time = obj
            .get("time")
            .and_then(|v| v.as_f64())
            .filter(|t| t.is_finite())
            .unwrap_or(0.);
        let title = obj
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        chapters.push(Chapter { title, time });
    }
    chapters
}

/// mpv always offers `auto`; an empty or unreadable list falls back to it alone.
pub(super) fn audio_devices_or_auto(parsed: Vec<AudioDevice>) -> Vec<AudioDevice> {
    if parsed.is_empty() {
        vec![AudioDevice {
            name: "auto".into(),
            description: String::new(),
        }]
    } else {
        parsed
    }
}

pub(super) fn parse_audio_device_list_json(raw: &str) -> Vec<AudioDevice> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let mut devices = Vec::with_capacity(items.len().min(64));
    for item in items.iter().take(64) {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        if name.trim().is_empty() {
            continue;
        }
        let description = obj
            .get("description")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(name)
            .to_string();
        devices.push(AudioDevice {
            name: name.to_string(),
            description,
        });
    }
    devices
}

#[cfg(test)]
mod tests {
    use crate::library::Kind;
    use crate::player::machine::{MediaIdentity, OpeningTransport};

    use super::{
        Session, TrackKind, audio_devices_or_auto, parse_audio_device_list_json,
        parse_chapter_list_json, parse_track_list_json,
    };

    #[test]
    fn heif_resolution_and_mirrors_follow_display_axes() {
        let mut session = Session::new().unwrap();
        session.machine.begin_load(
            1,
            MediaIdentity {
                local_path: None,
                uri: "file:///photo.heic".into(),
                title: None,
                private_identity: false,
                kind: Kind::Photo,
                photo: Some(crate::photo::Photo {
                    heif: true,
                    rotate_cw: 90,
                    ..Default::default()
                }),
            },
            false,
            OpeningTransport::Local,
            false,
        );
        session.machine.state.video_size = (1200, 800);
        session.machine.state.vflip = true;

        assert_eq!(session.display_size(), (800, 1200));
        assert_eq!(session.display_flips(), (true, false));
        let mut stats = session.media_stats();
        assert_eq!(stats.resolution, Some((800, 1200)));

        session.visual.extra_rotate = 90;
        assert_eq!(session.display_flips(), (false, true));
        session.refresh_dynamic_stats(&mut stats);
        assert_eq!(stats.resolution, Some((1200, 800)));
        session.shutdown();
    }

    #[test]
    fn parses_mpv_track_chapter_and_audio_device_json() {
        let tracks = parse_track_list_json(
            r#"[
                {"id":1,"type":"video","codec":"h264","selected":true},
                {"id":1,"type":"audio","lang":"jpn","codec":"aac","selected":true,"external":false},
                {"id":2,"type":"sub","title":"简体中文","lang":"zh","codec":"ass","selected":false,"external":true}
            ]"#,
        );
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].kind, TrackKind::Audio);
        assert!(tracks[0].selected);
        assert_eq!(tracks[1].kind, TrackKind::Sub);
        assert!(tracks[1].external);

        let chapters =
            parse_chapter_list_json(r#"[{"title":"Intro","time":0.0},{"title":"","time":42.5}]"#);
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[1].title, "");

        let devs = parse_audio_device_list_json(
            r#"[{"name":"auto","description":"Autoselect"},{"name":"dac","description":"USB DAC"}]"#,
        );
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[1].description, "USB DAC");
        assert_eq!(audio_devices_or_auto(devs.clone()), devs);
        let fallback = audio_devices_or_auto(parse_audio_device_list_json("not json"));
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].name, "auto");
    }

    #[test]
    fn playback_snapshot_input_reports_pure_state_and_private_identity_flag() {
        let mut machine =
            super::super::machine::PlayerMachine::new(super::super::CommandReceipts::new());
        assert_eq!(
            super::PlaybackSnapshotInput::from_machine(&machine).kind,
            None
        );
        #[cfg(windows)]
        let clip_path = std::path::PathBuf::from(r"C:\movies\clip.mp4");
        #[cfg(not(windows))]
        let clip_path = std::path::PathBuf::from("/movies/clip.mp4");
        let clip_uri = url::Url::from_file_path(&clip_path).unwrap().to_string();
        machine.begin_load(
            3,
            MediaIdentity {
                local_path: Some(clip_path.clone()),
                uri: clip_uri,
                title: Some("Clip Title".into()),
                private_identity: false,
                kind: Kind::Video,
                photo: None,
            },
            false,
            OpeningTransport::Local,
            false,
        );
        machine.state.time_pos = 12.5;
        machine.state.duration = 90.0;
        machine.state.current_chapter = 2;
        let snap = super::PlaybackSnapshotInput::from_machine(&machine);
        assert_eq!(snap.kind, Some(Kind::Video));
        assert_eq!(
            snap.media_uri,
            Some(crate::media_uri::MediaUri::Local(clip_path))
        );
        assert_eq!(snap.local_file_name.as_deref(), Some("clip.mp4"));
        assert_eq!(snap.current_title.as_deref(), Some("Clip Title"));
        assert!(!snap.private_identity);
        assert_eq!(snap.position, 12.5);
        assert_eq!(snap.duration, 90.0);
        assert_eq!(snap.current_chapter, 2);

        machine.set_private_identity(true);
        assert!(super::PlaybackSnapshotInput::from_machine(&machine).private_identity);
    }
}
