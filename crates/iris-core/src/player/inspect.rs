//! Media stats, pure playback snapshot queries, audio device enumeration, and JSON
//! track/chapter parsers for [`Session`].

use serde::de::{self, Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use crate::library::Kind;
use crate::media_uri::MediaUri;

use super::Session;
use super::model::{
    AudioDevice, BackendDiagnostics, Chapter, MAX_EXTERNAL_TRACK_URL_BYTES, MediaStats, MediaTags,
    Track, TrackKind, has_forbidden_external_track_url_char, is_memory_track_url,
};

const MAX_MPV_JSON_BYTES: usize = 1 << 20;
/// Bound individual strings copied from mpv metadata so one malformed track or
/// device cannot retain the entire JSON budget in UI state.
const MAX_METADATA_FIELD_BYTES: usize = 4 * 1024;

fn bounded_metadata_string<'a>(value: impl Into<Cow<'a, str>>) -> String {
    let raw = value.into();
    if crate::text::has_control_or_bidi(&raw) {
        return String::new();
    }
    if raw.len() <= MAX_METADATA_FIELD_BYTES {
        return raw.into_owned();
    }
    raw[..raw.floor_char_boundary(MAX_METADATA_FIELD_BYTES)].to_owned()
}

// The mpv tables are flat. Keep only the scalar fields we consume and let
// bounded_json validate skipped values without constructing their subtrees.
#[derive(Default)]
enum Field<T = IgnoredAny> {
    #[default]
    Missing,
    // Nested objects in scalar fields deserialize to IgnoredAny.
    Object(T),
    Text(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Field<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Self::Missing)
    }
}

impl<'de, T: Deserialize<'de>> Visitor<'de> for Field<T> {
    type Value = Self;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("mpv field or row")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self, A::Error> {
        T::deserialize(de::value::MapAccessDeserializer::new(map)).map(Self::Object)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self, A::Error> {
        IgnoredAny.visit_seq(seq).map(|_| Self::Missing)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Self, E> {
        Ok(Self::Bool(v))
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(Self::Missing)
    }
    fn visit_str<E>(self, v: &str) -> Result<Self, E> {
        Ok(Self::Text(v.to_owned()))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Self, E> {
        Ok(Self::Int(v))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Self, E> {
        // Larger unsigned values are valid times, never valid track ids.
        Ok(i64::try_from(v).map_or(Self::Float(v as f64), Self::Int))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Self, E> {
        Ok(Self::Float(v))
    }
}

impl Field {
    fn number(self) -> Option<f64> {
        match self {
            Self::Int(value) => Some(value as f64),
            Self::Float(value) => Some(value),
            _ => None,
        }
    }

    fn into_string(self) -> String {
        if let Self::Text(s) = self {
            s
        } else {
            String::new()
        }
    }
}

#[derive(Default)]
struct MpvData<T>(T);

impl<'de, T: Default + Visitor<'de, Value = T>> Deserialize<'de> for MpvData<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(T::default()).map(Self)
    }
}

fn read_mpv<T: Default + for<'de> Visitor<'de, Value = T>>(raw: &str) -> T {
    crate::bounded_json::decode::<MpvData<T>>(raw.as_bytes(), MAX_MPV_JSON_BYTES)
        .unwrap_or_default()
        .0
}

const MENU_ROWS: usize = 64;
const NATIVE_TRACK_ROWS: usize = 1024;

// The cap applies to raw slots, including invalid or non-object rows.
fn read_rows<'de, A: SeqAccess<'de>, T: Deserialize<'de>>(
    mut seq: A,
    limit: usize,
    mut push: impl FnMut(usize, T),
) -> Result<usize, A::Error> {
    for slot in 0..limit {
        match seq.next_element::<Field<T>>()? {
            Some(Field::Object(row)) => push(slot, row),
            Some(_) => {}
            None => return Ok(slot),
        }
    }
    IgnoredAny.visit_seq(seq)?;
    Ok(limit)
}

#[derive(Default)]
struct FirstRows<T, const LIMIT: usize>(Vec<T>);

impl<'de, T: Deserialize<'de>, const LIMIT: usize> Visitor<'de> for FirstRows<T, LIMIT> {
    type Value = Self;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("mpv array")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, seq: A) -> Result<Self, A::Error> {
        read_rows(seq, LIMIT, |_, row| self.0.push(row))?;
        Ok(self)
    }
}

#[derive(Default)]
struct ChapterList {
    chapters: Vec<Chapter>,
    native_slots: Option<Vec<usize>>,
}

impl<'de> Visitor<'de> for ChapterList {
    type Value = Self;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("mpv chapter list")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Self, A::Error> {
        #[derive(Default, serde::Deserialize)]
        #[serde(default)]
        struct Row {
            time: Field,
            title: Field,
        }
        for slot in 0.. {
            let Some(item) = seq.next_element::<Field<Row>>()? else {
                break;
            };
            if let Field::Object(row) = item
                && let Some(time) = row.time.number()
                && time.is_finite()
                && time >= 0.
                && self.chapters.last().is_none_or(|prev| time >= prev.time)
            {
                if let Some(slots) = &mut self.native_slots {
                    slots.push(slot);
                }
                let title = row.title.into_string();
                let title = if title.trim().len() == title.len() {
                    bounded_metadata_string(title)
                } else {
                    bounded_metadata_string(title.trim())
                };
                self.chapters.push(Chapter { time, title });
            } else {
                // Before the first invalid row, visible and native slots coincide.
                self.native_slots.get_or_insert_with(|| (0..slot).collect());
            }
        }
        Ok(self)
    }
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

/// Normalized display classification for a photo's container format or image encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhotoFormat {
    Container(&'static str),
    Codec(&'static str),
}

fn normalized_file_extension(name: &str) -> Option<String> {
    let clean = if name.contains("://") {
        let no_frag = name.split('#').next().unwrap_or(name);
        no_frag.split('?').next().unwrap_or(no_frag)
    } else {
        name
    };
    let base = clean.rsplit(['/', '\\']).next()?;
    let (_, ext) = base.rsplit_once('.')?;
    let ext = ext.trim();
    if ext.is_empty() || ext.len() > 16 || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

fn known_photo_demuxer_label(demuxer: &str) -> Option<&'static str> {
    match demuxer.strip_suffix("_pipe").unwrap_or(demuxer) {
        "jpeg" | "jpg" => Some("JPEG"),
        "png" => Some("PNG"),
        "apng" => Some("APNG"),
        "jxl" => Some("JPEG XL"),
        "dng" => Some("DNG"),
        "cr2" => Some("Canon CR2"),
        "arw" => Some("Sony ARW"),
        "nef" => Some("Nikon NEF"),
        "gif" => Some("GIF"),
        "webp" => Some("WebP"),
        "tiff" | "tif" => Some("TIFF"),
        "bmp" => Some("BMP"),
        "heic" => Some("HEIC"),
        "heif" => Some("HEIF"),
        "avif" => Some("AVIF"),
        _ => None,
    }
}

/// Normalizes a photo's demuxer or fallback codec into a concise display classification.
///
/// Specific image demuxers (such as `jpeg_pipe` or `avif`) identify the file format
/// directly. Generic containers (`image2`, `mov,mp4,...`) do not, so only the image
/// encoding is reported when recognized.
pub fn format_photo_label(file_format: &str, video_codec: &str) -> Option<PhotoFormat> {
    let demuxer = file_format.trim().to_ascii_lowercase();
    if let Some(name) = known_photo_demuxer_label(&demuxer) {
        return Some(PhotoFormat::Container(name));
    }
    let encoding = match video_codec.trim().to_ascii_lowercase().as_str() {
        "av1" | "av01" | "alliance for open media av1" => "AV1",
        "hevc" | "h265" | "hvc1" | "hev1" | "hevc (high efficiency video coding)" => "HEVC",
        "mjpeg" | "motion jpeg" => "Motion JPEG",
        "png" | "png (portable network graphics) image" => "PNG",
        "webp" | "webp image" => "WebP",
        _ => return None,
    };
    Some(PhotoFormat::Codec(encoding))
}

fn format_container_token(token: &str) -> String {
    let base = token.strip_suffix("_pipe").unwrap_or(token);
    if let Some(photo) = known_photo_demuxer_label(token) {
        return photo.into();
    }
    match base {
        "mp4" => "MP4".into(),
        "mov" | "qt" => "MOV".into(),
        "m4a" => "M4A".into(),
        "m4v" => "M4V".into(),
        "m4b" => "M4B".into(),
        "3gp" => "3GP".into(),
        "3g2" => "3G2".into(),
        "mj2" => "MJ2".into(),
        "f4v" => "F4V".into(),
        "matroska" | "mkv" | "mk3d" => "MKV".into(),
        "mka" => "MKA".into(),
        "webm" => "WebM".into(),
        "mpegts" | "m2ts" | "mts" => "MPEG-TS".into(),
        "mpeg" | "mpegvideo" => "MPEG".into(),
        "vob" => "VOB".into(),
        "flv" | "live_flv" => "FLV".into(),
        "avi" => "AVI".into(),
        "asf" | "asf_o" => "ASF".into(),
        "wmv" => "WMV".into(),
        "wma" => "WMA".into(),
        "rm" => "RM".into(),
        "rmvb" => "RMVB".into(),
        "ogg" => "OGG".into(),
        "flac" => "FLAC".into(),
        "mp3" => "MP3".into(),
        "wav" => "WAV".into(),
        "aiff" | "aif" | "aifc" => "AIFF".into(),
        "aac" => "AAC".into(),
        "ac3" => "AC-3".into(),
        "eac3" => "E-AC-3".into(),
        "dts" => "DTS".into(),
        "ape" => "APE".into(),
        "wv" | "wavpack" => "WavPack".into(),
        "tta" => "TTA".into(),
        "tak" => "TAK".into(),
        "dsf" => "DSF".into(),
        "dff" | "dsdiff" => "DSDIFF".into(),
        "mxf" => "MXF".into(),
        "nut" => "NUT".into(),
        "ivf" => "IVF".into(),
        "yuv4mpegpipe" | "y4m" => "Y4M".into(),
        "hls" | "applehttp" => "HLS".into(),
        "dash" => "DASH".into(),
        "mjpeg" | "mpjpeg" => "MJPEG".into(),
        _ if !base.is_empty() && base.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') => {
            base.to_ascii_uppercase()
        }
        _ => token.to_owned(),
    }
}

/// Normalizes mpv's raw `file-format` (which FFmpeg often emits as comma-separated
/// demuxer alias lists like `mov,mp4,m4a,3gp,3g2,mj2` or `matroska,webm`) into a
/// single concise container name, using `file_name`'s extension when it belongs to
/// the demuxer family.
pub fn format_container_label(raw_format: &str, file_name: &str) -> Option<String> {
    let trimmed = raw_format.trim();
    if trimmed.is_empty() {
        return None;
    }
    let tokens: Vec<String> = trimmed
        .split(',')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }

    let ext = normalized_file_extension(file_name);
    let has = |needle: &str| tokens.iter().any(|t| t == needle);

    // ISO BMFF / QuickTime family (`mov,mp4,m4a,3gp,3g2,mj2`)
    if has("mov") && has("mp4") {
        if let Some(ext) = ext.as_deref()
            && matches!(
                ext,
                "mp4" | "mov" | "qt" | "m4a" | "m4v" | "m4b" | "3gp" | "3g2" | "mj2" | "f4v"
            )
        {
            return Some(format_container_token(ext));
        }
        return Some("MP4".into());
    }

    // Matroska / WebM family (`matroska,webm`)
    if has("matroska") {
        return Some(match ext.as_deref() {
            Some("webm") if has("webm") => "WebM".into(),
            Some("mka") => "MKA".into(),
            _ => "MKV".into(),
        });
    }

    // HLS playlist demuxer (`hls,applehttp` / `hls`)
    if has("hls") || has("applehttp") {
        return Some("HLS".into());
    }

    // Single-token demuxers with well-known extension specializations
    if tokens.len() == 1 {
        let only = tokens[0].as_str();
        if matches!(only, "asf" | "asf_o") {
            return Some(match ext.as_deref() {
                Some("wmv") => "WMV".into(),
                Some("wma") => "WMA".into(),
                _ => "ASF".into(),
            });
        }
        if only == "rm" && ext.as_deref() == Some("rmvb") {
            return Some("RMVB".into());
        }
        if only == "mpeg" && ext.as_deref() == Some("vob") {
            return Some("VOB".into());
        }
        return Some(format_container_token(only));
    }

    // Generic multi-alias demuxer: prefer the extension when it is in the alias list.
    if let Some(ext) = ext.as_deref()
        && tokens.iter().any(|t| t == ext)
    {
        return Some(format_container_token(ext));
    }

    Some(format_container_token(&tokens[0]))
}

/// Normalizes a raw mpv video codec identifier (`video-format`, with fallback to
/// verbose `video-codec` descriptions) into a concise display label.
pub fn format_video_codec_label(raw_codec: &str) -> Option<String> {
    let trimmed = raw_codec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let known = match lower.as_str() {
        "h264" | "avc" | "avc1" | "h.264 / avc / mpeg-4 avc / mpeg-4 part 10" => Some("H.264"),
        "hevc" | "h265" | "hvc1" | "hev1" | "hevc (high efficiency video coding)" => {
            Some("H.265 (HEVC)")
        }
        "vvc" | "h266" | "vvc (versatile video coding)" => Some("H.266 (VVC)"),
        "av1" | "av01" | "alliance for open media av1" => Some("AV1"),
        "vp9" | "google vp9" => Some("VP9"),
        "vp8" | "on2 vp8" => Some("VP8"),
        "mpeg4" | "mpeg-4 part 2" => Some("MPEG-4"),
        "mpeg2video" | "mpeg-2 video" => Some("MPEG-2"),
        "mpeg1video" | "mpeg-1 video" => Some("MPEG-1"),
        "prores" | "apple prores" | "apple prores (icpf)" => Some("ProRes"),
        "dnxhd" => Some("DNxHD"),
        "mjpeg" | "motion jpeg" => Some("MJPEG"),
        "vc1" | "smpte vc-1" => Some("VC-1"),
        "wmv3" => Some("WMV3"),
        "wmv2" => Some("WMV2"),
        "wmv1" => Some("WMV1"),
        "theora" => Some("Theora"),
        "flv1" => Some("FLV1"),
        "h263" | "h263p" | "h263i" => Some("H.263"),
        "msmpeg4v3" | "msmpeg4v2" | "msmpeg4v1" => Some("MS-MPEG4"),
        "rv40" | "rv30" => Some("RealVideo"),
        "ffv1" => Some("FFV1"),
        "huffyuv" => Some("HuffYUV"),
        "utvideo" => Some("UtVideo"),
        "cfhd" | "cineform" => Some("CineForm"),
        "png" | "png (portable network graphics) image" => Some("PNG"),
        "webp" | "webp image" => Some("WebP"),
        "gif" => Some("GIF"),
        "apng" => Some("APNG"),
        "rawvideo" => Some("Raw Video"),
        _ if lower.starts_with("h.264") => Some("H.264"),
        _ if lower.starts_with("hevc") => Some("H.265 (HEVC)"),
        _ => None,
    };
    if let Some(label) = known {
        return Some(label.into());
    }
    if let Some((first, _)) = trimmed.split_once(" / ") {
        let concise = first.trim();
        if !concise.is_empty() {
            return Some(concise.to_owned());
        }
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        Some(trimmed.to_ascii_uppercase())
    } else {
        Some(trimmed.to_owned())
    }
}

/// Compact video codec badge for narrow titlebars (`H.264`, `HEVC`, `AV1`, `VP9`, etc.) (#311).
pub fn format_video_codec_badge(raw_codec: &str) -> Option<String> {
    let label = format_video_codec_label(raw_codec)?;
    Some(match label.as_str() {
        "H.265 (HEVC)" => "HEVC".into(),
        "H.266 (VVC)" => "VVC".into(),
        _ => label,
    })
}

/// Normalizes a raw mpv audio codec identifier (`audio-codec-name`) into a concise display label.
pub fn format_audio_codec_label(raw_codec: &str) -> Option<String> {
    let trimmed = raw_codec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let known = match lower.as_str() {
        "aac" | "aac_latm" => Some("AAC"),
        "opus" => Some("Opus"),
        "flac" => Some("FLAC"),
        "mp3" => Some("MP3"),
        "mp2" => Some("MP2"),
        "vorbis" => Some("Vorbis"),
        "ac3" => Some("AC-3"),
        "eac3" => Some("E-AC-3"),
        "truehd" => Some("TrueHD"),
        "dts" => Some("DTS"),
        "alac" => Some("ALAC"),
        "ape" => Some("APE"),
        "wavpack" => Some("WavPack"),
        "wmav1" | "wmav2" => Some("WMA"),
        "wmapro" => Some("WMA Pro"),
        "wmalossless" => Some("WMA Lossless"),
        _ if lower.starts_with("pcm_") => Some("PCM"),
        _ => None,
    };
    Some(match known {
        Some(label) => label.into(),
        None => trimmed.to_ascii_uppercase(),
    })
}

impl MediaStats {
    /// Returns a normalized container display label for video/audio media.
    pub fn container_label(&self) -> Option<String> {
        format_container_label(&self.file_format, &self.file_name)
    }

    /// Returns a normalized concise video codec label (e.g. `"H.264"`, `"H.265 (HEVC)"`, `"AV1"`).
    pub fn video_codec_label(&self) -> Option<String> {
        format_video_codec_label(&self.video_codec)
    }

    /// Returns a normalized concise audio codec label (e.g. `"AAC"`, `"Opus"`, `"FLAC"`).
    pub fn audio_codec_label(&self) -> Option<String> {
        format_audio_codec_label(&self.audio_codec)
    }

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

    /// Native choices for playback actions, including tracks beyond the menu cap.
    pub fn available_tracks(&self, kind: TrackKind) -> impl Iterator<Item = &Track> {
        self.machine.available_tracks(kind)
    }

    pub fn selected_track(&self, kind: TrackKind) -> Option<&Track> {
        self.available_tracks(kind).find(|track| track.selected)
    }

    pub fn chapter_index_at(&self, time: f64) -> Option<(usize, &Chapter)> {
        self.machine.state.chapter_index_at(time)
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
            let file_format = path
                .and_then(Path::extension)
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase)
                .or_else(|| {
                    self.current_media_uri().and_then(|uri| {
                        uri.as_archive().and_then(|(_, entry)| {
                            Path::new(entry)
                                .extension()
                                .and_then(|ext| ext.to_str())
                                .map(str::to_ascii_lowercase)
                        })
                    })
                })
                .unwrap_or_default();
            return MediaStats {
                file_name,
                file_size,
                resolution: (w > 0 && h > 0).then_some((w, h)),
                photo_colour: self.machine.state.photo_colour,
                photo_exif: self.machine.state.photo_exif.clone(),
                file_format,
                ..Default::default()
            };
        }
        let mut stats = MediaStats {
            file_name,
            file_size,
            photo_colour: self.machine.state.photo_colour,
            photo_exif: self.machine.state.photo_exif.clone(),
            ..Default::default()
        };
        self.read_metrics(&mut stats, true);
        stats
    }

    /// Refreshes only the live-changing playback metrics on an existing `MediaStats` snapshot.
    pub fn refresh_dynamic_stats(&self, stats: &mut MediaStats) {
        if !self.is_native_photo() {
            self.read_metrics(stats, false);
        }
    }

    fn read_metrics(&self, stats: &mut MediaStats, full: bool) {
        let prop_str = |name: &str| self.mpv.get_property_string(name).unwrap_or_default();
        let prop_f64 = |name: &str| {
            self.mpv
                .get_property_f64(name)
                .ok()
                .filter(|v| v.is_finite())
        };
        let prop_pos_f64 = |name: &str| prop_f64(name).filter(|v| *v > 0.0);
        let prop_i64 = |name: &str| {
            self.mpv
                .get_property_string(name)
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
        };
        let (w, h) = self.source_pixel_size();
        stats.resolution = (w > 0 && h > 0).then_some((w, h));
        stats.hwdec.clone_from(&self.machine.state.hwdec);
        if full {
            stats.file_format = prop_str("file-format");
            stats.pixel_format = prop_str("video-params/pixelformat");
            stats.audio_codec = prop_str("audio-codec-name");
            stats.audio_channels = prop_str("audio-params/channels");
            stats.audio_sample_rate = prop_i64("audio-params/samplerate");
        }
        if full || self.kind() == Some(Kind::Audio) {
            stats.audio_bitrate = prop_pos_f64("audio-bitrate");
        }
        if full || self.kind() == Some(Kind::Video) {
            stats.video_fps = prop_f64("estimated-vf-fps").or_else(|| prop_f64("container-fps"));
            if stats.video_codec.is_empty() {
                stats.video_codec = self.query_video_codec().unwrap_or_default();
            }
            if stats.video_stream_bitrate.is_none() {
                stats.video_stream_bitrate = prop_pos_f64("current-tracks/video/demux-bitrate");
            }
            stats.video_bitrate = prop_pos_f64("video-bitrate");
            stats.dropped_frames = prop_i64("frame-drop-count");
            stats.decoder_dropped_frames = prop_i64("decoder-frame-drop-count");
            if stats.video_primaries.is_empty() && stats.video_gamma.is_empty() {
                stats.video_primaries = prop_str("video-params/primaries");
                stats.video_gamma = prop_str("video-params/gamma");
                stats.video_sig_peak = prop_f64("video-params/sig-peak");
                stats.video_colormatrix = prop_str("video-params/colormatrix");
            }
        }
    }

    pub(super) fn query_video_codec(&self) -> Option<String> {
        ["video-format", "video-codec"]
            .into_iter()
            .filter_map(|name| self.mpv.get_property_string(name).ok())
            .find(|s| !s.trim().is_empty())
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
        (
            self.machine.state.chapters,
            self.machine.native_chapter_slots,
        ) = self
            .mpv
            .get_property_string("chapter-list")
            .map(|raw| parse_chapter_list_json(&raw))
            .unwrap_or_default();
        // Revoking a plugin timeline or losing a chapter event leaves no
        // further notification while paused. Restore the native index too.
        let slot = if self.machine.state.chapters.is_empty() {
            -1
        } else {
            self.mpv
                .get_property_string("chapter")
                .ok()
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(-1)
        };
        self.machine.observe_native_chapter(slot);
    }

    pub(super) fn refresh_tags(&mut self) {
        self.machine.state.tags = self
            .mpv
            .get_property_string("metadata")
            .map(|raw| parse_tags_json(&raw))
            .unwrap_or_default();
    }

    pub(super) fn refresh_tracks(&mut self) {
        let list = self
            .mpv
            .get_property_string("track-list")
            .map(|raw| read_mpv::<TrackList>(&raw))
            .unwrap_or_default();
        self.machine.state.tracks = list.tracks;
        self.machine.extra_tracks = list.extra;
        self.machine.tracks_complete = list.complete;
        let ops = self.machine.resolve_pending_external_subtitles();
        if !ops.is_empty()
            && let Err(err) = self.run_ops(ops)
        {
            log::warn!("could not assign pending external subtitle: {err:#}");
        }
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
            is_memory_track_url(path)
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
    if path.is_empty() || has_forbidden_external_track_url_char(path) {
        return false;
    }
    let max_bytes = if is_memory_track_url(path) {
        MAX_MPV_JSON_BYTES
    } else if path
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || path
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        MAX_EXTERNAL_TRACK_URL_BYTES
    } else {
        MAX_METADATA_FIELD_BYTES
    };
    path.len() <= max_bytes
}

// Attachment lookup needs only the id, kind and filename. Suppress
// allocation of display metadata there without a second track schema.
#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct TrackRow<Details = Field> {
    id: Field,
    #[serde(rename = "type")]
    kind: Field,
    title: Details,
    lang: Details,
    codec: Details,
    external: Details,
    external_filename: Field,
    selected: Details,
    main_selection: Details,
}

impl<Details> TrackRow<Details> {
    fn identity(&self) -> Option<(i64, TrackKind)> {
        let (Field::Int(id @ 1..), Field::Text(kind)) = (&self.id, &self.kind) else {
            return None;
        };
        let kind = match kind.as_str() {
            "audio" => TrackKind::Audio,
            "sub" => TrackKind::Sub,
            _ => return None,
        };
        Some((*id, kind))
    }
}

pub(super) fn native_track_ids(raw: &str) -> impl Iterator<Item = (String, bool, i64)> {
    read_mpv::<FirstRows<TrackRow<IgnoredAny>, NATIVE_TRACK_ROWS>>(raw)
        .0
        .into_iter()
        .filter_map(|row| {
            let (id, kind) = row.identity()?;
            let Field::Text(path) = row.external_filename else {
                return None;
            };
            (!path.is_empty()
                && path.len() <= MAX_EXTERNAL_TRACK_URL_BYTES
                && !has_forbidden_external_track_url_char(&path))
            .then_some((path, kind == TrackKind::Audio, id))
        })
}

#[derive(Default)]
struct TrackList {
    tracks: Vec<Track>,
    extra: Vec<Track>,
    complete: bool,
}

impl<'de> Visitor<'de> for TrackList {
    type Value = Self;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("mpv track list")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, seq: A) -> Result<Self, A::Error> {
        let slots = read_rows(seq, NATIVE_TRACK_ROWS, |slot, row: TrackRow| {
            let Some((id, kind)) = row.identity() else {
                return;
            };
            let destination = if slot < MENU_ROWS {
                &mut self.tracks
            } else {
                &mut self.extra
            };
            let codec = bounded_metadata_string(row.codec.into_string());
            let external = matches!(row.external, Field::Bool(true));
            let external_path = match row.external_filename {
                Field::Text(path) if valid_external_filename(&path) => Some(path),
                _ => None,
            };
            let is_text_codec = kind == TrackKind::Sub
                && is_text_subtitle_codec(&codec, external, external_path.as_deref());
            // mpv sets selected for both sid and secondary-sid; only primary
            // selection belongs here. Secondary lives in state.secondary_sub.
            let secondary =
                kind == TrackKind::Sub && matches!(row.main_selection, Field::Int(n) if n != 0);
            destination.push(Track {
                id,
                kind,
                title: bounded_metadata_string(row.title.into_string()),
                lang: bounded_metadata_string(row.lang.into_string()),
                codec,
                selected: matches!(row.selected, Field::Bool(true)) && !secondary,
                external,
                external_path,
                is_text_codec,
            });
        })?;
        self.complete = slots <= MENU_ROWS;
        Ok(self)
    }
}

pub(super) fn parse_tags_json(raw: &str) -> MediaTags {
    // Retain the same ordering as a JSON object when aliases differ only in case.
    #[derive(Default)]
    struct Tags(serde_json::Map<String, serde_json::Value>);

    impl<'de> Visitor<'de> for Tags {
        type Value = Self;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("mpv metadata")
        }
        fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<Self, A::Error> {
            while let Some((key, field)) = map.next_entry::<String, Field>()? {
                if let Field::Text(value) = field {
                    self.0.insert(key, value.into());
                }
            }
            Ok(self)
        }
    }
    let Tags(raw) = read_mpv(raw);
    // Demuxers keep the case used by the file, and ID3 lyrics carry a language suffix.
    let find = |wanted: &str| {
        raw.iter().find_map(|(key, value)| {
            let matches = key.eq_ignore_ascii_case(wanted)
                || (wanted == "lyrics"
                    && key
                        .as_bytes()
                        .get(..7)
                        .is_some_and(|p| p.eq_ignore_ascii_case(b"lyrics-")));
            let text = value.as_str()?.trim();
            (matches && !text.is_empty()).then_some(text)
        })
    };
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| find(key))
            .map(bounded_metadata_string)
            .filter(|value| !value.is_empty())
    };
    MediaTags {
        title: text(&["title"]),
        artist: text(&["artist", "album_artist"]),
        album: text(&["album"]),
        lyrics: ["lyrics", "unsyncedlyrics", "syncedlyrics"]
            .into_iter()
            .find_map(find)
            .map(Into::into),
    }
}

pub(super) fn parse_chapter_list_json(raw: &str) -> (Arc<[Chapter]>, Vec<usize>) {
    let list = read_mpv::<ChapterList>(raw);
    (list.chapters.into(), list.native_slots.unwrap_or_default())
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
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Row {
        name: Field,
        description: Field,
    }
    read_mpv::<FirstRows<Row, MENU_ROWS>>(raw)
        .0
        .into_iter()
        .filter_map(|row| {
            let name = row.name.into_string();
            if name.trim().is_empty()
                || name.len() > MAX_METADATA_FIELD_BYTES
                || crate::text::has_control_or_bidi(&name)
            {
                return None;
            }
            let description = row.description.into_string();
            let description = if description.trim().is_empty()
                || crate::text::has_control_or_bidi(&description)
            {
                name.clone()
            } else {
                bounded_metadata_string(description)
            };
            Some(AudioDevice { name, description })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::library::Kind;
    use crate::player::machine::{MediaIdentity, OpeningTransport};

    use super::{
        MAX_MPV_JSON_BYTES, MediaStats, Session, TrackKind, TrackList, VideoColorSummary,
        audio_devices_or_auto, parse_audio_device_list_json, parse_chapter_list_json,
        parse_tags_json, read_mpv,
    };

    #[test]
    fn tags_accept_container_key_styles_and_reject_unsafe_values() {
        let tags = parse_tags_json(
            r#"{"TITLE":" 歌名 ","album_artist":"歌手","ALBUM":"a\u202eb","lyrics-eng":"[00:01.00]一\r\n二"}"#,
        );
        assert_eq!(tags.title.as_deref(), Some("歌名"));
        assert_eq!(tags.artist.as_deref(), Some("歌手"));
        assert_eq!(tags.album, None);
        assert_eq!(tags.lyrics.as_deref(), Some("[00:01.00]一\r\n二"));
        assert_eq!(parse_tags_json("[]"), Default::default());
    }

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
        std::fs::write(&y4m_path, crate::player::fixtures::tiny_y4m(20)).unwrap();
        let mut events = session.events().unwrap();
        session
            .load(&y4m_path, Some(Kind::Video), None, 0.0, false)
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !session.is_loaded() && std::time::Instant::now() < deadline {
            if let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            } else {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert!(session.is_loaded());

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
        let TrackList { tracks, .. } = read_mpv(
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

        let (chapters, native_slots) =
            parse_chapter_list_json(r#"[{"title":"Intro","time":0.0},{"title":"","time":42.5}]"#);
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[1].title, "");
        assert!(native_slots.is_empty());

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
        assert!(read_mpv::<TrackList>(&oversized).tracks.is_empty());
        assert!(parse_chapter_list_json(&oversized).0.is_empty());
        assert!(parse_audio_device_list_json(&oversized).is_empty());

        // Keep raw slots 0..64 for tracks and devices, and validate even discarded rows.
        let row = r#"{"type":"audio","id":1,"name":"dac","time":0}"#;
        let first = format!("{row},{}", "null,".repeat(63));
        let valid = format!("[{first}{row}]");
        assert_eq!(read_mpv::<TrackList>(&valid).tracks.len(), 1);
        assert_eq!(parse_audio_device_list_json(&valid).len(), 1);
        let (chapters, slots) = parse_chapter_list_json(&valid);
        assert_eq!(chapters.len(), 2);
        assert_eq!(slots, [0, 64]);
        for bad in [
            r#"{"a":[{"x":1,"\u0078":2}]}"#,
            r#"{"title":{"n":0,"n":2}}"#,
            "1e400",
        ] {
            let raw = format!("[{first}{bad}]");
            assert!(read_mpv::<TrackList>(&raw).tracks.is_empty());
            assert!(parse_audio_device_list_json(&raw).is_empty());
            assert!(parse_chapter_list_json(&raw).0.is_empty());
        }

        let deep = format!(
            "{}0{}",
            "[".repeat(crate::bounded_json::JSON_DEPTH_LIMIT + 1),
            "]".repeat(crate::bounded_json::JSON_DEPTH_LIMIT + 1)
        );
        assert!(parse_chapter_list_json(&deep).0.is_empty());
    }

    #[test]
    fn duplicate_chapters_keep_exact_transport_and_hover_tolerance() {
        let raw = r#"[{"time":1},{"time":2},{"time":2},{"time":3}]"#;
        let mut state = crate::player::PlaybackState {
            chapters: parse_chapter_list_json(raw).0,
            ..Default::default()
        };
        for (time, actual, hover) in [
            (0.5, -1, None),
            (1.96, 0, Some(2)),
            (2., 2, Some(2)),
            (3., 3, Some(3)),
            (f64::NAN, -1, None),
        ] {
            state.time_pos = time;
            state.update_timeline_chapter();
            assert_eq!(state.current_chapter, actual);
            assert_eq!(state.chapter_index_at(time).map(|v| v.0), hover);
        }
    }

    #[test]
    fn mpv_table_fields_do_not_coerce_mixed_json_types() {
        let raw = r#"[
            [1],true,42,"s",{"id":1.5,"type":"sub","time":[1]},
            {"id":18446744073709551615,"type":"audio","time":"0"},
            {"id":3,"type":"sub","selected":true,"main-selection":1,"external":"true","time":1.25,"title":{}},
            {"time":2,"title":"  保留  "}
        ]"#;
        let TrackList { tracks, .. } = read_mpv(raw);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, 3);
        assert!(!tracks[0].selected && !tracks[0].external);
        let (chapters, slots) = parse_chapter_list_json(raw);
        assert_eq!(slots, [6, 7]);
        assert_eq!(chapters[0].time, 1.25);
        assert!(chapters[0].title.is_empty());
        assert_eq!(chapters[1].title, "保留");
        assert_eq!(
            parse_tags_json(r#"{"title":["ignored"],"ARTIST":"ok"}"#)
                .artist
                .as_deref(),
            Some("ok")
        );
    }

    #[test]
    fn absent_track_ids_require_a_complete_table() {
        for count in [0, 63, 64, 65] {
            let raw = format!("[{}]", vec![r#"{"type":"video","id":1}"#; count].join(","));
            let TrackList {
                tracks, complete, ..
            } = read_mpv(&raw);
            assert!(tracks.is_empty());
            assert_eq!(complete, count <= 64);
        }
        assert!(!read_mpv::<TrackList>("invalid").complete);
    }

    #[test]
    fn native_tracks_beyond_the_menu_still_have_labels_and_attachment_ids() {
        let mut rows = vec!["null"; 1025];
        rows[63] = r#"{"id":1,"type":"audio"}"#;
        rows[64] = r#"{"id":2,"type":"audio","title":"日本語","lang":"ja","selected":true,"external-filename":"2.wav"}"#;
        rows[1023] = r#"{"id":7,"type":"sub","selected":true,"main-selection":1,"external":true,"external-filename":"7.srt"}"#;
        rows[1024] = r#"{"id":8,"type":"sub","external-filename":"8.srt"}"#;
        let raw = format!("[{}]", rows.join(","));
        let list = read_mpv::<TrackList>(&raw);
        assert!(!list.complete);
        assert_eq!(list.tracks.len(), 1);
        assert_eq!(list.tracks[0].id, 1);
        assert_eq!(list.extra.len(), 2);
        assert!(list.extra[0].selected);
        assert_eq!(list.extra[0].title, "日本語");
        assert_eq!(list.extra[0].lang, "ja");
        assert!(!list.extra[1].selected);
        assert_eq!(list.extra[1].external_path.as_deref(), Some("7.srt"));
        assert_eq!(
            super::native_track_ids(&raw).collect::<Vec<_>>(),
            [("2.wav".into(), true, 2), ("7.srt".into(), false, 7)]
        );
    }

    #[test]
    fn mpv_metadata_parsers_drop_invalid_timeline_ids_and_bound_fields() {
        let TrackList { tracks, .. } = read_mpv(&format!(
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

        let (chapters, native_slots) = parse_chapter_list_json(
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
        assert_eq!(native_slots, [1, 4]);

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
        let TrackList { tracks, .. } = read_mpv(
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

        // Large (>4 KiB, up to 256 KiB+) `memory://` inline subtitles and 4–16 KiB HTTP(S)
        // track URLs preserve their full `external_path` and `is_text_codec = true`, while
        // terminal escape controls inside `memory://` are rejected.
        let large_vtt = format!(
            "memory://WEBVTT\n\n{}",
            "00:00:01.000 --> 00:00:02.000\nLine\ttext\n\n".repeat(4_000)
        );
        assert!(large_vtt.len() > 128 * 1024 && large_vtt.len() <= 256 * 1024);
        let signed_http = format!(
            "https://cdn.example.test/subs/movie.vtt?sig={}",
            "x".repeat(8 * 1024)
        );
        let payload = serde_json::json!([
            {
                "id": 21,
                "type": "sub",
                "codec": "",
                "selected": true,
                "external": true,
                "external-filename": large_vtt,
            },
            {
                "id": 22,
                "type": "sub",
                "codec": "",
                "selected": false,
                "external": true,
                "external-filename": signed_http,
            },
            {
                "id": 23,
                "type": "sub",
                "codec": "",
                "selected": false,
                "external": true,
                "external-filename": "memory://WEBVTT\n\u{001b}[31m",
            }
        ])
        .to_string();
        let TrackList { tracks: parsed, .. } = read_mpv(&payload);
        assert_eq!(parsed.len(), 3);
        assert!(parsed[0].is_text_codec && parsed[0].is_readable_text_subtitle());
        assert_eq!(parsed[0].external_path.as_deref(), Some(large_vtt.as_str()));
        assert!(parsed[1].is_text_codec && parsed[1].is_readable_text_subtitle());
        assert_eq!(
            parsed[1].external_path.as_deref(),
            Some(signed_http.as_str())
        );
        assert!(!parsed[2].is_text_codec);
        assert!(parsed[2].external_path.is_none());
    }

    #[test]
    fn container_label_normalizes_ffmpeg_demuxer_lists_and_single_names() {
        use super::format_container_label;

        let iso = "mov,mp4,m4a,3gp,3g2,mj2";
        assert_eq!(
            format_container_label(iso, "NARAKA  BLADEPOINT 2024.10.24 - 14.27.26.01.mp4")
                .as_deref(),
            Some("MP4")
        );
        assert_eq!(
            format_container_label(iso, "clip #1.MOV").as_deref(),
            Some("MOV")
        );
        assert_eq!(
            format_container_label(iso, "track.m4a").as_deref(),
            Some("M4A")
        );
        assert_eq!(
            format_container_label(iso, "movie.m4v").as_deref(),
            Some("M4V")
        );
        assert_eq!(
            format_container_label(iso, "quicktime.qt").as_deref(),
            Some("MOV")
        );
        assert_eq!(
            format_container_label(iso, "phone.3gp").as_deref(),
            Some("3GP")
        );
        assert_eq!(
            format_container_label(iso, "https://cdn.example.test/v/demo.mp4?token=1#t=2")
                .as_deref(),
            Some("MP4")
        );
        // Unrelated or missing extension never leaks raw demuxer alias list or wrong extension.
        assert_eq!(format_container_label(iso, "").as_deref(), Some("MP4"));
        assert_eq!(
            format_container_label(iso, "disguised.mkv").as_deref(),
            Some("MP4")
        );

        assert_eq!(
            format_container_label("matroska,webm", "movie.mkv").as_deref(),
            Some("MKV")
        );
        assert_eq!(
            format_container_label("matroska,webm", "audio.mka").as_deref(),
            Some("MKA")
        );
        assert_eq!(
            format_container_label("matroska,webm", "clip.WEBM").as_deref(),
            Some("WebM")
        );
        assert_eq!(
            format_container_label("matroska,webm", "stream").as_deref(),
            Some("MKV")
        );

        for (raw, name, expected) in [
            ("mpegts", "live.ts", "MPEG-TS"),
            ("mpegts", "disc.m2ts", "MPEG-TS"),
            ("flv", "clip.flv", "FLV"),
            ("live_flv", "stream", "FLV"),
            ("avi", "old.avi", "AVI"),
            ("asf", "clip.wmv", "WMV"),
            ("asf", "song.wma", "WMA"),
            ("asf", "stream", "ASF"),
            ("rm", "movie.rmvb", "RMVB"),
            ("ogg", "song.ogg", "OGG"),
            ("flac", "lossless.flac", "FLAC"),
            ("mp3", "song.mp3", "MP3"),
            ("wav", "audio.wav", "WAV"),
            ("hls,applehttp", "index.m3u8", "HLS"),
            ("yuv4mpegpipe", "tiny.y4m", "Y4M"),
            ("foo,bar,baz", "sample.bar", "BAR"),
            ("foo,bar,baz", "sample.other", "FOO"),
        ] {
            assert_eq!(
                format_container_label(raw, name).as_deref(),
                Some(expected),
                "raw={raw} name={name}"
            );
        }
        assert_eq!(format_container_label("", "clip.mp4"), None);
        assert_eq!(format_container_label("  ,  ", "clip.mp4"), None);
    }

    #[test]
    fn video_and_audio_codec_formatters_produce_concise_labels_and_preserve_photo_format() {
        use super::{
            PhotoFormat, format_audio_codec_label, format_photo_label, format_video_codec_label,
        };

        for (raw, expected) in [
            ("h264", "H.264"),
            ("H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10", "H.264"),
            ("hevc", "H.265 (HEVC)"),
            ("HEVC (High Efficiency Video Coding)", "H.265 (HEVC)"),
            ("av1", "AV1"),
            ("Alliance for Open Media AV1", "AV1"),
            ("vp9", "VP9"),
            ("vp8", "VP8"),
            ("mpeg4", "MPEG-4"),
            ("mpeg2video", "MPEG-2"),
            ("prores", "ProRes"),
            ("mjpeg", "MJPEG"),
            ("vc1", "VC-1"),
            ("vvc", "H.266 (VVC)"),
            ("CustomCodec / Verbose Alias / Extra", "CustomCodec"),
            ("dirac", "DIRAC"),
        ] {
            assert_eq!(
                format_video_codec_label(raw).as_deref(),
                Some(expected),
                "video raw={raw}"
            );
        }
        assert_eq!(format_video_codec_label("  "), None);

        for (raw, expected) in [
            ("aac", "AAC"),
            ("opus", "Opus"),
            ("flac", "FLAC"),
            ("mp3", "MP3"),
            ("vorbis", "Vorbis"),
            ("ac3", "AC-3"),
            ("eac3", "E-AC-3"),
            ("truehd", "TrueHD"),
            ("pcm_s16le", "PCM"),
            ("unknown_codec", "UNKNOWN_CODEC"),
        ] {
            assert_eq!(
                format_audio_codec_label(raw).as_deref(),
                Some(expected),
                "audio raw={raw}"
            );
        }
        assert_eq!(format_audio_codec_label(""), None);

        // Unified photo format keeps specific demuxers vs fallback image encoding intact.
        assert_eq!(
            format_photo_label("jpeg_pipe", "mjpeg"),
            Some(PhotoFormat::Container("JPEG"))
        );
        assert_eq!(
            format_photo_label("mov,mp4,m4a,3gp,3g2,mj2", "hevc"),
            Some(PhotoFormat::Codec("HEVC"))
        );
        assert_eq!(
            format_photo_label("image2", "av1"),
            Some(PhotoFormat::Codec("AV1"))
        );
        assert_eq!(format_photo_label("image2", ""), None);

        let stats = MediaStats {
            file_name: "demo.mp4".into(),
            file_format: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            video_codec: "h264".into(),
            audio_codec: "opus".into(),
            ..Default::default()
        };
        assert_eq!(stats.container_label().as_deref(), Some("MP4"));
        assert_eq!(stats.video_codec_label().as_deref(), Some("H.264"));
        assert_eq!(stats.audio_codec_label().as_deref(), Some("Opus"));
    }

    #[test]
    fn headless_video_media_stats_queries_short_codec_and_drop_counters() {
        let mut session = Session::new_headless(true).unwrap();
        let dir = crate::test_util::TestDir::new("video-stats-inspect");
        let y4m_path = dir.join("tiny.y4m");
        std::fs::write(
            &y4m_path,
            format!(
                "YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\n{}",
                format!("FRAME\n{}", "x".repeat(16 * 16 * 3 / 2)).repeat(20)
            ),
        )
        .unwrap();
        let mut events = session.events().unwrap();
        session
            .load(&y4m_path, Some(Kind::Video), None, 0.0, false)
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !session.is_loaded() && std::time::Instant::now() < deadline {
            if let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            } else {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert!(session.is_loaded());

        let mut stats = session.media_stats();
        assert_eq!(stats.container_label().as_deref(), Some("Y4M"));
        assert_eq!(stats.video_codec, "rawvideo");
        assert_eq!(stats.video_codec_label().as_deref(), Some("Raw Video"));
        assert!(stats.dropped_frames.is_some());
        assert!(stats.decoder_dropped_frames.is_some());

        session.refresh_dynamic_stats(&mut stats);
        assert!(stats.dropped_frames.is_some());
        assert!(stats.decoder_dropped_frames.is_some());
        session.shutdown();
    }

    #[test]
    fn parse_track_list_json_distinguishes_primary_and_secondary_subtitle_selections() {
        let TrackList { tracks, .. } = read_mpv(
            r#"[
                {"id": 1, "type": "sub", "title": "Primary", "codec": "subrip", "selected": true, "main-selection": 0},
                {"id": 2, "type": "sub", "title": "Secondary", "codec": "ass", "selected": true, "main-selection": 1},
                {"id": 3, "type": "sub", "title": "Unselected", "codec": "subrip", "selected": false}
            ]"#,
        );
        assert_eq!(tracks.len(), 3);
        assert!(tracks[0].selected);
        assert!(!tracks[1].selected);
        assert!(!tracks[2].selected);
    }
}
