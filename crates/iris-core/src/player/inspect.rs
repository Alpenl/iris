//! Media stats, pure playback snapshot queries, audio device enumeration, and JSON
//! track/chapter parsers for [`Session`].

use std::path::Path;

use crate::library::Kind;
use crate::media_uri::MediaUri;

use super::Session;
use super::model::{AudioDevice, BackendDiagnostics, Chapter, MediaStats, Track, TrackKind};

const MAX_MPV_JSON_BYTES: usize = 1 << 20;
/// Bound individual strings copied from mpv metadata so one malformed track or
/// device cannot retain the entire JSON budget in UI state.
const MAX_METADATA_FIELD_BYTES: usize = 4 * 1024;

fn bounded_metadata_string(raw: &str) -> String {
    if has_forbidden_metadata_char(raw) {
        return String::new();
    }
    if raw.len() <= MAX_METADATA_FIELD_BYTES {
        return raw.to_owned();
    }
    raw[..raw.floor_char_boundary(MAX_METADATA_FIELD_BYTES)].to_owned()
}

fn has_forbidden_metadata_char(raw: &str) -> bool {
    raw.chars()
        .any(|ch| ch.is_control() || has_forbidden_bidi_char(ch))
}

fn has_forbidden_bidi_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

fn parse_mpv_json_array(raw: &str) -> Option<Vec<serde_json::Value>> {
    if raw.len() > MAX_MPV_JSON_BYTES {
        return None;
    }
    let value: serde_json::Value =
        crate::bounded_json::decode(raw.as_bytes(), MAX_MPV_JSON_BYTES).ok()?;
    value.as_array().cloned()
}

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
    pub tracks: Vec<Track>,
    pub video_size: (i64, i64),
    pub hwdec: String,
    pub subs_visible: bool,
    pub sub_delay: f64,
    pub ab_start: Option<f64>,
    pub ab_end: Option<f64>,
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
            tracks: state.tracks.clone(),
            video_size: state.video_size,
            hwdec: state.hwdec.clone(),
            subs_visible: state.subs_visible,
            sub_delay: state.sub_delay,
            ab_start: state.ab_start,
            ab_end: state.ab_end,
        }
    }
}

/// ITU-R BT.2408 / mpv `MP_REF_WHITE` SDR reference white luminance (cd/m²).
const MPV_REF_WHITE_NITS: f64 = 203.0;

/// Pure read-only HDR / color space classification parsed from mpv `video-params/*`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoColorSummary {
    pub is_hdr: bool,
    pub transfer: &'static str,
    pub primaries: Option<&'static str>,
    pub colormatrix: Option<&'static str>,
    pub peak_nits: Option<u32>,
}

fn normalize_primaries(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bt.709" => Some("BT.709"),
        "bt.2020" => Some("BT.2020"),
        "bt.601-525" | "bt.601-625" | "bt.601" => Some("BT.601"),
        "display-p3" => Some("Display P3"),
        "dci-p3" | "p3" => Some("DCI-P3"),
        "bt.470m" => Some("BT.470M"),
        "adobe" => Some("Adobe RGB"),
        "prophoto" => Some("ProPhoto RGB"),
        "apple" => Some("Apple RGB"),
        "srgb" => Some("sRGB"),
        _ => None,
    }
}

fn normalize_colormatrix(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dolbyvision" => Some("Dolby Vision"),
        "bt.2020-ncl" | "bt.2020-cl" | "bt.2020" => Some("BT.2020"),
        "bt.709" => Some("BT.709"),
        "bt.601" => Some("BT.601"),
        "smpte-240m" => Some("SMPTE 240M"),
        "rgb" | "gbr" => Some("RGB"),
        "ycgco" => Some("YCgCo"),
        _ => None,
    }
}

impl VideoColorSummary {
    /// Parses mpv `video-params/{primaries,gamma,sig-peak,colormatrix}` into a concise
    /// read-only summary, returning `None` when no recognized color metadata is present.
    pub fn from_mpv_params(
        primaries: &str,
        gamma: &str,
        sig_peak: Option<f64>,
        colormatrix: &str,
    ) -> Option<Self> {
        let norm_prim = normalize_primaries(primaries);
        let norm_matrix = normalize_colormatrix(colormatrix);
        let gamma_lc = gamma.trim().to_ascii_lowercase();
        let is_dovi = norm_matrix == Some("Dolby Vision");

        let (is_hdr, transfer) = if is_dovi {
            (true, "Dolby Vision")
        } else {
            match gamma_lc.as_str() {
                "pq" | "smpte-st-2084" => (true, "HDR10 PQ"),
                "hlg" | "arib-std-b67" => (true, "HLG"),
                "v-log" => (false, "V-Log"),
                "s-log1" => (false, "S-Log1"),
                "s-log2" => (false, "S-Log2"),
                "st428" => (false, "SMPTE ST 428"),
                "bt.1886" | "gamma2.2" | "gamma2.4" | "gamma2.8" | "srgb" | "linear" => {
                    (false, "SDR")
                }
                "" | "auto" | "unknown" => {
                    if norm_prim.is_none() && norm_matrix.is_none() {
                        return None;
                    }
                    (false, "SDR")
                }
                _ => {
                    if norm_prim.is_none() && norm_matrix.is_none() {
                        return None;
                    }
                    (false, "SDR")
                }
            }
        };

        let peak_nits = if is_hdr {
            sig_peak
                .filter(|p| p.is_finite() && *p > 1.05 && *p <= 100.0)
                .map(|p| (p * MPV_REF_WHITE_NITS).round() as u32)
        } else {
            None
        };

        Some(Self {
            is_hdr,
            transfer,
            primaries: norm_prim,
            colormatrix: norm_matrix,
            peak_nits,
        })
    }

    /// Formats a human-readable color & dynamic-range badge string
    /// (e.g. `"HDR10 PQ · BT.2020 · 1000 nit"`, `"HLG · BT.2020"`, `"SDR BT.709"`).
    pub fn format_label(&self) -> String {
        let gamut = self
            .primaries
            .or_else(|| self.colormatrix.filter(|&m| m != "Dolby Vision"));
        if !self.is_hdr && self.transfer == "SDR" {
            return match gamut {
                Some(g) => format!("SDR {g}"),
                None => "SDR".into(),
            };
        }
        let mut parts: Vec<String> = vec![self.transfer.into()];
        if let Some(g) = gamut {
            parts.push(g.into());
        }
        if let Some(nits) = self.peak_nits {
            parts.push(format!("{nits} nit"));
        }
        parts.join(" · ")
    }
}

impl MediaStats {
    /// Formats a read-only HDR / color space label from mpv `video-params/*`, or `None` if absent.
    pub fn video_color_summary_text(&self) -> Option<String> {
        VideoColorSummary::from_mpv_params(
            &self.video_primaries,
            &self.video_gamma,
            self.video_sig_peak,
            &self.video_colormatrix,
        )
        .map(|summary| summary.format_label())
    }

    /// Returns whether the video's transfer curve / matrix indicates HDR content (PQ, HLG, Dolby Vision).
    pub fn is_video_hdr(&self) -> bool {
        VideoColorSummary::from_mpv_params(
            &self.video_primaries,
            &self.video_gamma,
            self.video_sig_peak,
            &self.video_colormatrix,
        )
        .is_some_and(|summary| summary.is_hdr)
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
        if self.is_native_photo() {
            let (w, h) = self.display_size();
            return MediaStats {
                file_name,
                file_size,
                resolution: (w > 0 && h > 0).then_some((w, h)),
                photo_colour: self.machine.state.photo_colour,
                photo_exif: self.machine.state.photo_exif.clone(),
                file_format: path
                    .and_then(Path::extension)
                    .and_then(|ext| ext.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase(),
                ..Default::default()
            };
        }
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
            video_primaries: prop_str("video-params/primaries"),
            video_gamma: prop_str("video-params/gamma"),
            video_sig_peak: prop_f64("video-params/sig-peak"),
            video_colormatrix: prop_str("video-params/colormatrix"),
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
        if self.is_native_photo() {
            return;
        }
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
                if stats.video_primaries.is_empty() && stats.video_gamma.is_empty() {
                    let prop_str =
                        |name: &str| self.mpv.get_property_string(name).unwrap_or_default();
                    stats.video_primaries = prop_str("video-params/primaries");
                    stats.video_gamma = prop_str("video-params/gamma");
                    stats.video_sig_peak = prop_f64("video-params/sig-peak");
                    stats.video_colormatrix = prop_str("video-params/colormatrix");
                }
            }
            Some(Kind::Audio) => {
                stats.audio_bitrate = prop_f64("audio-bitrate");
            }
            _ => {}
        }
    }

    fn source_pixel_size(&self) -> (i64, i64) {
        if self.is_native_photo() {
            return self.display_size();
        }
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

fn external_subtitle_extension(path: &str) -> Option<&str> {
    let without_fragment = path.split('#').next().unwrap_or(path);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let file_name = without_query.rsplit(['/', '\\']).next()?;
    let (_, ext) = file_name.rsplit_once('.')?;
    (!ext.is_empty()).then_some(ext)
}

fn is_text_subtitle_codec(codec: &str, external: bool, external_path: Option<&str>) -> bool {
    let norm = codec.trim().to_ascii_lowercase();
    match norm.as_str() {
        // Explicit bitmap / image subtitle codecs are never readable as text,
        // even if attached from an external path.
        "hdmv_pgs_subtitle" | "pgssub" | "pgs" | "dvd_subtitle" | "dvdsub" | "vobsub"
        | "dvb_subtitle" | "dvbsub" | "xsub" | "bitmap" => false,
        "subrip" | "srt" | "webvtt" | "vtt" | "ass" | "ssa" | "mov_text" | "tx3g" | "text"
        | "utf8" | "utf-8" | "ttml" | "sami" | "smi" | "microdvd" | "subviewer" | "subviewer1"
        | "mpl2" | "jacosub" | "pjs" | "realtext" | "stl" | "vplayer" | "eia_608" | "cc_dec"
        | "hdmv_text_subtitle" | "lrc" => true,
        _ if external => external_path.is_some_and(|path| {
            path.get(..9)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("memory://"))
                || external_subtitle_extension(path).is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "srt"
                            | "vtt"
                            | "ass"
                            | "ssa"
                            | "lrc"
                            | "ttml"
                            | "sbv"
                            | "smi"
                            | "sami"
                            | "txt"
                    )
                })
        }),
        _ => false,
    }
}

fn valid_external_filename(path: &str) -> bool {
    if path.is_empty() || path.len() > MAX_METADATA_FIELD_BYTES {
        return false;
    }
    let memory_payload = path
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("memory://"));
    if memory_payload {
        // Inline subtitle payloads intentionally contain line breaks. NUL and
        // bidi controls remain forbidden because they can corrupt parsing or UI.
        !path
            .chars()
            .any(|ch| ch == '\0' || has_forbidden_bidi_char(ch))
    } else {
        !path
            .chars()
            .any(|ch| ch.is_control() || has_forbidden_bidi_char(ch))
    }
}

pub(super) fn parse_track_list_json(raw: &str) -> Vec<Track> {
    let Some(items) = parse_mpv_json_array(raw) else {
        return Vec::new();
    };
    let mut tracks = Vec::with_capacity(items.len().min(64));
    for item in items.iter().take(64) {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let kind = match obj.get("type").and_then(|v| v.as_str()) {
            Some("audio") => TrackKind::Audio,
            Some("sub") => TrackKind::Sub,
            _ => continue,
        };
        let Some(id) = obj.get("id").and_then(|v| v.as_i64()).filter(|id| *id > 0) else {
            // Track commands address mpv tracks by this id. Inventing an id for
            // malformed metadata can target a different track after selection.
            continue;
        };
        let str_field = |k: &str| {
            obj.get(k)
                .and_then(|v| v.as_str())
                .map(bounded_metadata_string)
                .unwrap_or_default()
        };
        let bool_field = |k: &str| obj.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        let codec = str_field("codec");
        let external = bool_field("external");
        let external_path = obj
            .get("external-filename")
            .and_then(|v| v.as_str())
            .filter(|s| valid_external_filename(s))
            .map(str::to_owned);
        let is_text_codec = kind == TrackKind::Sub
            && is_text_subtitle_codec(&codec, external, external_path.as_deref());
        tracks.push(Track {
            id,
            kind,
            title: str_field("title"),
            lang: str_field("lang"),
            codec,
            selected: bool_field("selected"),
            external,
            external_path,
            is_text_codec,
        });
    }
    tracks
}

pub(super) fn parse_chapter_list_json(raw: &str) -> Vec<Chapter> {
    let Some(items) = parse_mpv_json_array(raw) else {
        return Vec::new();
    };
    let mut chapters: Vec<Chapter> = Vec::with_capacity(items.len().min(128));
    for item in items.iter().take(128) {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(time) = obj
            .get("time")
            .and_then(|v| v.as_f64())
            .filter(|t| t.is_finite() && *t >= 0.)
        else {
            // A missing, negative, or non-finite timestamp cannot identify a
            // chapter safely. Drop the malformed entry instead of turning it
            // into chapter zero and corrupting chapter navigation.
            continue;
        };
        let title = obj
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .map(bounded_metadata_string)
            .unwrap_or_default();
        // mpv reports chapter-list in timeline order. Keep the invariant used
        // by chapter_index_at even when a malformed backend response is not.
        if chapters.last().is_some_and(|previous| time < previous.time) {
            continue;
        }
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
    let Some(items) = parse_mpv_json_array(raw) else {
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
        if name.trim().is_empty()
            || has_forbidden_metadata_char(name)
            || name.len() > MAX_METADATA_FIELD_BYTES
        {
            continue;
        }
        let name = name.to_owned();
        let description = obj
            .get("description")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty() && !has_forbidden_metadata_char(s))
            .map(bounded_metadata_string)
            .unwrap_or_else(|| name.clone());
        devices.push(AudioDevice { name, description });
    }
    devices
}

#[cfg(test)]
mod tests {
    use crate::library::Kind;
    use crate::player::machine::{MediaIdentity, OpeningTransport};

    use super::{
        MAX_MPV_JSON_BYTES, MediaStats, Session, TrackKind, VideoColorSummary,
        audio_devices_or_auto, parse_audio_device_list_json, parse_chapter_list_json,
        parse_track_list_json,
    };

    #[test]
    fn downscaled_photo_uses_oriented_source_pixels_only_after_the_surface_is_ready() {
        let mut session = Session::new().unwrap();
        session.machine.begin_load(
            1,
            MediaIdentity {
                local_path: None,
                uri: "file:///panorama.jpg".into(),
                title: None,
                private_identity: false,
                kind: Kind::Photo,
                photo: Some(crate::photo::Photo {
                    size: Some((40000, 4000)),
                    exif_orientation: Some(6),
                    ..Default::default()
                }),
            },
            false,
            OpeningTransport::Local,
            false,
        );
        assert_eq!(session.display_size(), (0, 0));
        session.machine.state.video_size = (8200, 820);
        assert_eq!(session.display_size(), (4000, 40000));
        session.visual.extra_rotate = 90;
        assert_eq!(session.display_size(), (40000, 4000));
        assert_eq!(session.machine.state.video_size, (8200, 820));
    }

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
                    heif: Some(crate::photo::HeifKind::Generic),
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
    fn native_photo_media_stats_uses_display_size_without_querying_mpv_video_params() {
        let mut session = Session::new_headless(true).unwrap();
        let dir = crate::test_util::TestDir::new("native-photo-stats");
        let y4m_path = dir.join("tiny.y4m");
        std::fs::write(
            &y4m_path,
            format!(
                "YUV4MPEG2 W2 H2 F10:1 Ip A1:1 C420jpeg\n{}",
                "FRAME\nxxxxxx".repeat(20)
            ),
        )
        .unwrap();
        let mut events = session.events().unwrap();
        session
            .load(&y4m_path, Some(Kind::Video), None, 0.0, false)
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !session.state().loaded && std::time::Instant::now() < deadline {
            if let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            } else {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert!(session.state().loaded);

        // Immediately switch to NativePhoto while mpv still holds the 2x2 video-params.
        session.machine.show_native_photo(
            MediaIdentity {
                local_path: None,
                uri: "file:///photo.png".into(),
                title: None,
                private_identity: false,
                kind: Kind::Photo,
                photo: None,
            },
            (1200, 800),
        );
        assert_eq!(session.media_stats().resolution, Some((1200, 800)));
        session.visual.extra_rotate = 90;
        assert_eq!(session.media_stats().resolution, Some((800, 1200)));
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
        assert!(!tracks[0].is_text_codec);
        assert!(!tracks[0].is_readable_text_subtitle());
        assert_eq!(tracks[1].kind, TrackKind::Sub);
        assert!(tracks[1].external);
        assert!(tracks[1].is_text_codec);
        assert!(tracks[1].is_readable_text_subtitle());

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
    fn mpv_json_parsers_bound_input_and_reject_duplicate_or_deep_values() {
        let oversized = format!("[{{\"name\":\"{}\"}}]", "x".repeat(MAX_MPV_JSON_BYTES));
        assert!(parse_track_list_json(&oversized).is_empty());
        assert!(parse_chapter_list_json(&oversized).is_empty());
        assert!(parse_audio_device_list_json(&oversized).is_empty());

        let duplicate = r#"[{"type":"audio","type":"sub"}]"#;
        assert!(parse_track_list_json(duplicate).is_empty());

        let deep = format!(
            "{}0{}",
            "[".repeat(crate::bounded_json::JSON_DEPTH_LIMIT + 1),
            "]".repeat(crate::bounded_json::JSON_DEPTH_LIMIT + 1)
        );
        assert!(parse_chapter_list_json(&deep).is_empty());
    }

    #[test]
    fn mpv_metadata_parsers_drop_invalid_timeline_ids_and_bound_fields() {
        let tracks = parse_track_list_json(&format!(
            r#"[
                {{"type":"audio","codec":"aac"}},
                {{"id":0,"type":"audio","codec":"aac"}},
                {{"id":1,"type":"audio","title":"{}","external-filename":"{}"}},
                {{"id":2,"type":"sub","title":"bad\u202e","external":true,"external-filename":"memory://ok\u202e"}},
                {{"id":3,"type":"sub","title":"control path","external":true,"external-filename":"/tmp/sub\n.srt"}},
                {{"id":4,"type":"sub","title":"memory cue","external":true,"external-filename":"memory://WEBVTT\n\n00:00.000 --> 00:01.000\nHi"}}
            ]"#,
            "title".repeat(2_000),
            "subtitle.srt".repeat(1_000),
        ));
        assert_eq!(tracks.len(), 4);
        assert_eq!(tracks[0].id, 1);
        assert!(tracks[0].title.len() <= 4 * 1024);
        assert!(tracks[0].external_path.is_none());
        assert_eq!(tracks[1].title, "");
        assert!(tracks[1].external_path.is_none());
        assert!(tracks[2].external_path.is_none());
        assert_eq!(
            tracks[3].external_path.as_deref(),
            Some("memory://WEBVTT\n\n00:00.000 --> 00:01.000\nHi")
        );

        let chapters = parse_chapter_list_json(
            r#"[
                {"title":"bad","time":-1},
                {"title":"ok","time":5},
                {"title":"bad","time":3},
                {"title":"nan","time":null},
                {"title":"later","time":9}
            ]"#,
        );
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].title, "ok");
        assert_eq!(chapters[1].title, "later");
        assert_eq!(chapters[1].time, 9.);

        let devices = parse_audio_device_list_json(
            r#"[
                {"name":"\n","description":"bad"},
                {"name":"dac","description":"ok"},
                {"name":"bidi\u202e","description":"hidden"},
                {"name":"clean","description":"shown\u202e"}
            ]"#,
        );
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, "dac");
        assert_eq!(devices[1].name, "clean");
        assert_eq!(devices[1].description, "clean");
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

    #[test]
    fn video_color_summary_formats_hdr10_hlg_dovi_sdr_and_handles_missing_metadata() {
        // HDR10 PQ + BT.2020 + 1000 nit (sig-peak = 1000 / 203 ≈ 4.9261)
        let hdr10 = VideoColorSummary::from_mpv_params(
            "bt.2020",
            "pq",
            Some(1000.0 / 203.0),
            "bt.2020-ncl",
        )
        .unwrap();
        assert!(hdr10.is_hdr);
        assert_eq!(hdr10.peak_nits, Some(1000));
        assert_eq!(hdr10.format_label(), "HDR10 PQ · BT.2020 · 1000 nit");

        // HDR10 PQ without peak metadata (or nominal 1.0 ratio)
        let hdr10_no_peak =
            VideoColorSummary::from_mpv_params("bt.2020", "pq", Some(1.0), "bt.2020-ncl").unwrap();
        assert!(hdr10_no_peak.is_hdr);
        assert_eq!(hdr10_no_peak.peak_nits, None);
        assert_eq!(hdr10_no_peak.format_label(), "HDR10 PQ · BT.2020");

        // HLG + BT.2020
        let hlg =
            VideoColorSummary::from_mpv_params("bt.2020", "hlg", None, "bt.2020-ncl").unwrap();
        assert!(hlg.is_hdr);
        assert_eq!(hlg.format_label(), "HLG · BT.2020");

        // Dolby Vision + BT.2020 + 4000 nit
        let dovi = VideoColorSummary::from_mpv_params(
            "bt.2020",
            "pq",
            Some(4000.0 / 203.0),
            "dolbyvision",
        )
        .unwrap();
        assert!(dovi.is_hdr);
        assert_eq!(dovi.format_label(), "Dolby Vision · BT.2020 · 4000 nit");

        // SDR BT.709 (sig-peak = 1.0 ignored for SDR)
        let sdr =
            VideoColorSummary::from_mpv_params("bt.709", "bt.1886", Some(1.0), "bt.709").unwrap();
        assert!(!sdr.is_hdr);
        assert_eq!(sdr.format_label(), "SDR BT.709");

        // Display P3 SDR & matrix fallback when primaries absent
        let p3 = VideoColorSummary::from_mpv_params("display-p3", "srgb", None, "bt.709").unwrap();
        assert_eq!(p3.format_label(), "SDR Display P3");
        let matrix_only = VideoColorSummary::from_mpv_params("", "", None, "bt.601").unwrap();
        assert_eq!(matrix_only.format_label(), "SDR BT.601");

        // Empty / unknown returns None; non-finite or absurd sig-peak ignored
        assert_eq!(VideoColorSummary::from_mpv_params("", "", None, ""), None);
        assert_eq!(
            VideoColorSummary::from_mpv_params("auto", "unknown", Some(f64::NAN), "auto"),
            None
        );
        let bad_peak =
            VideoColorSummary::from_mpv_params("bt.2020", "pq", Some(f64::INFINITY), "bt.2020-ncl")
                .unwrap();
        assert_eq!(bad_peak.peak_nits, None);

        // MediaStats facade methods
        let stats = MediaStats {
            video_primaries: "bt.2020".into(),
            video_gamma: "pq".into(),
            video_sig_peak: Some(1000.0 / 203.0),
            video_colormatrix: "bt.2020-ncl".into(),
            ..Default::default()
        };
        assert!(stats.is_video_hdr());
        assert_eq!(
            stats.video_color_summary_text().as_deref(),
            Some("HDR10 PQ · BT.2020 · 1000 nit")
        );
        assert!(!MediaStats::default().is_video_hdr());
        assert_eq!(MediaStats::default().video_color_summary_text(), None);
    }

    #[test]
    fn subtitle_track_readability_distinguishes_text_external_and_bitmap_codecs() {
        let tracks = parse_track_list_json(
            r#"[
                {"id":1,"type":"audio","codec":"aac","selected":true,"external":false},
                {"id":2,"type":"sub","codec":"hdmv_pgs_subtitle","selected":false,"external":false},
                {"id":3,"type":"sub","codec":"dvd_subtitle","selected":false,"external":false},
                {"id":4,"type":"sub","codec":"dvb_subtitle","selected":false,"external":false},
                {"id":5,"type":"sub","codec":"xsub","selected":false,"external":false},
                {"id":6,"type":"sub","codec":"vobsub","selected":false,"external":true,"external-filename":"/subs/fake.srt"},
                {"id":7,"type":"sub","codec":"subrip","selected":true,"external":false},
                {"id":8,"type":"sub","codec":"webvtt","selected":false,"external":false},
                {"id":9,"type":"sub","codec":"ASS","selected":false,"external":false},
                {"id":10,"type":"sub","codec":"ssa","selected":false,"external":false},
                {"id":11,"type":"sub","codec":"mov_text","selected":false,"external":false},
                {"id":12,"type":"sub","codec":"srt","selected":false,"external":false},
                {"id":13,"type":"sub","codec":"text","selected":false,"external":false},
                {"id":14,"type":"sub","codec":"ttml","selected":false,"external":false},
                {"id":15,"type":"sub","codec":"","selected":false,"external":true,"external-filename":"/movies/ep01.zh.srt"},
                {"id":16,"type":"sub","codec":"","selected":false,"external":true,"external-filename":"http://127.0.0.1:9000/sub/ep01.vtt?token=abc"},
                {"id":17,"type":"sub","codec":"","selected":false,"external":true,"external-filename":"C:\\movies\\ep01.ASS"},
                {"id":18,"type":"sub","codec":"","selected":false,"external":true,"external-filename":"memory://WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nHi"},
                {"id":19,"type":"sub","codec":"","selected":false,"external":true,"external-filename":"/movies/ep01.sup"},
                {"id":20,"type":"sub","codec":"","selected":false,"external":false}
            ]"#,
        );
        assert_eq!(tracks.len(), 20);

        let by_id = |id: i64| tracks.iter().find(|t| t.id == id).expect("track present");

        // Audio and bitmap subtitle tracks are NOT readable text subtitles.
        for id in [1, 2, 3, 4, 5, 6, 19, 20] {
            let t = by_id(id);
            assert!(
                !t.is_text_codec && !t.is_readable_text_subtitle(),
                "track {id} ({}) must not be readable text",
                t.codec
            );
        }

        // Known text codecs and text external tracks ARE readable text subtitles.
        for id in [7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18] {
            let t = by_id(id);
            assert!(
                t.is_text_codec && t.is_readable_text_subtitle(),
                "track {id} ({}, {:?}) must be readable text",
                t.codec,
                t.external_path
            );
        }

        assert_eq!(by_id(7).external_path, None);
        assert_eq!(
            by_id(15).external_path.as_deref(),
            Some("/movies/ep01.zh.srt")
        );
        assert_eq!(
            by_id(16).external_path.as_deref(),
            Some("http://127.0.0.1:9000/sub/ep01.vtt?token=abc")
        );
    }
}
