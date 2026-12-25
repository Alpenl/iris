//! Bounded, read-only facts for the currently playing local audio source.
//!
//! This module describes the source file only. Playback output format, gain and
//! resampling belong to the player and never enter this model.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::picture::PictureType;
use lofty::tag::ItemKey;

use crate::lyrics::{
    self, AudioLyrics, LyricsContent, LyricsError, LyricsSource, MAX_LYRICS_BYTES,
};

const MAX_TEXT_CHARS: usize = 512;
const MAX_ARTISTS: usize = 32;
const MAX_TEXT_ITEMS: usize = 64;
const MAX_COVER_BYTES: usize = 16 * 1024 * 1024;
const MAX_EMBEDDED_COVER_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_COVER_DIMENSION: u32 = 8_192;
const MAX_COVER_PIXELS: u64 = 40_000_000;
const COVER_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "tif", "tiff"];
const FOLDER_COVER_NAMES: &[&str] = &["cover", "folder", "front"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioPresentation {
    pub title: Option<String>,
    pub artists: Vec<String>,
    pub album: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioBitrateKind {
    Constant,
    Average,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioSourceSpec {
    pub format: Option<String>,
    pub duration_ms: Option<u64>,
    pub file_size: Option<u64>,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u8>,
    pub bit_depth: Option<u8>,
    pub audio_bitrate_kbps: Option<u32>,
    pub audio_bitrate_kind: Option<AudioBitrateKind>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioSourceFacts {
    pub presentation: AudioPresentation,
    pub source: AudioSourceSpec,
    pub cover: Option<AudioCover>,
    pub lyrics: AudioLyricsState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AudioLyricsState {
    #[default]
    Missing,
    Loading,
    Ready(AudioLyrics),
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioCover {
    pub bytes: Arc<[u8]>,
    pub origin: AudioCoverOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioCoverOrigin {
    Sidecar(PathBuf),
    Embedded,
    Folder(PathBuf),
}

/// Reads current display data, source-file parameters, cover art and automatic
/// lyrics without modifying the file. Cover art is bounded and header-validated
/// before it leaves the core; full decoding stays in the UI layer. User-selected
/// lyrics are read separately through [`read_selected_lyrics`].
pub fn read_audio_source(path: &Path) -> Result<AudioSourceFacts, String> {
    let file_size = std::fs::metadata(path)
        .map_err(|error| format!("could not inspect audio source: {error}"))?
        .len();
    let options = ParseOptions::new()
        .parsing_mode(ParsingMode::BestAttempt)
        .read_cover_art(false);
    let probe = lofty::probe::Probe::open(path)
        .map_err(|error| format!("could not open audio source: {error}"))?
        .options(options)
        .guess_file_type()
        .map_err(|error| format!("could not identify audio source: {error}"))?;
    let tagged = probe
        .read()
        .map_err(|error| format!("could not parse audio source: {error}"))?;
    let file_type = tagged.file_type();
    let properties = tagged.properties();

    let mut presentation = AudioPresentation::default();
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
    if let Some(tag) = tag {
        presentation.title = tag.get_string(ItemKey::TrackTitle).and_then(clean_text);
        presentation.album = tag.get_string(ItemKey::AlbumTitle).and_then(clean_text);
        presentation.artists = collect_artists(tag);
    }
    if presentation.title.is_none() {
        presentation.title = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(clean_text);
    }

    let bit_depth = lossless_bit_depth(file_type, properties.bit_depth());
    let mut duration_ms = (!properties.duration().is_zero())
        .then(|| u64::try_from(properties.duration().as_millis()).unwrap_or(u64::MAX));
    let mut audio_bitrate_kbps = None;
    let mut audio_bitrate_kind = None;
    match file_type {
        FileType::Flac => {
            audio_bitrate_kbps = reliable_bitrate(properties.audio_bitrate());
            audio_bitrate_kind = audio_bitrate_kbps.map(|_| AudioBitrateKind::Average);
        }
        FileType::Mpeg => {
            if mpeg_has_vbr_header(path) {
                audio_bitrate_kbps = reliable_bitrate(properties.audio_bitrate());
                audio_bitrate_kind = audio_bitrate_kbps.map(|_| AudioBitrateKind::Average);
            }
        }
        FileType::Mp4 => {
            audio_bitrate_kbps = reliable_bitrate(properties.audio_bitrate());
            audio_bitrate_kind = audio_bitrate_kbps.map(|_| AudioBitrateKind::Average);
        }
        FileType::Opus | FileType::Aac => {
            audio_bitrate_kbps = reliable_bitrate(properties.audio_bitrate());
            audio_bitrate_kind = audio_bitrate_kbps.map(|_| AudioBitrateKind::Average);
        }
        FileType::Wav | FileType::Aiff => {
            audio_bitrate_kbps = reliable_bitrate(properties.audio_bitrate());
            audio_bitrate_kind = audio_bitrate_kbps.map(|_| AudioBitrateKind::Constant);
        }
        FileType::Vorbis | FileType::Speex => {
            // These headers expose a nominal encoder target, not measured stream average.
        }
        _ => {
            audio_bitrate_kbps = reliable_bitrate(properties.audio_bitrate());
            audio_bitrate_kind = audio_bitrate_kbps.map(|_| AudioBitrateKind::Average);
        }
    }
    if audio_bitrate_kbps.is_none() {
        audio_bitrate_kind = None;
    }
    if duration_ms == Some(0) {
        duration_ms = None;
    }

    let lyrics = read_auto_lyrics(path, tag);
    Ok(AudioSourceFacts {
        presentation,
        source: AudioSourceSpec {
            format: format_label(file_type, path),
            duration_ms,
            file_size: Some(file_size),
            sample_rate_hz: positive_u32(properties.sample_rate()),
            channels: properties.channels().filter(|channels| *channels > 0),
            bit_depth,
            audio_bitrate_kbps,
            audio_bitrate_kind,
        },
        cover: read_cover(path),
        lyrics,
    })
}

pub fn read_selected_lyrics(path: &Path) -> Result<AudioLyrics, String> {
    let bytes = read_lyrics_file(path)?;
    let content = lyrics::parse_lrc_bytes(&bytes).map_err(|error| format!("{error:?}"))?;
    Ok(AudioLyrics {
        source: LyricsSource::UserSelected(path.to_owned()),
        content,
    })
}

fn read_auto_lyrics(path: &Path, tag: Option<&lofty::tag::Tag>) -> AudioLyricsState {
    let Some(directory) = path.parent() else {
        return AudioLyricsState::Missing;
    };
    let Some(stem) = path.file_stem() else {
        return AudioLyricsState::Missing;
    };
    let mut sidecar = directory.join(stem);
    sidecar.set_extension("lrc");
    if std::fs::metadata(&sidecar).is_ok() {
        return match read_lyrics_file(&sidecar)
            .and_then(|bytes| lyrics::parse_lrc_bytes(&bytes).map_err(|error| format!("{error:?}")))
        {
            Ok(content) => AudioLyricsState::Ready(AudioLyrics {
                source: LyricsSource::Sidecar(sidecar),
                content,
            }),
            Err(_) => AudioLyricsState::Failed,
        };
    }
    let Some(tag) = tag else {
        return AudioLyricsState::Missing;
    };
    let mut unsynced = None;
    let mut failed = false;
    for text in tag.get_strings(ItemKey::Lyrics) {
        if text.trim().is_empty() {
            continue;
        }
        match lyrics::parse_lrc_text(text) {
            Ok(content @ LyricsContent::Synced(_)) => {
                return AudioLyricsState::Ready(AudioLyrics {
                    source: LyricsSource::EmbeddedSynced,
                    content,
                });
            }
            Ok(content @ LyricsContent::Plain(_)) => {
                unsynced.get_or_insert(content);
            }
            Err(_) => failed = true,
        }
    }
    for text in tag.get_strings(ItemKey::UnsyncLyrics) {
        if text.trim().is_empty() {
            continue;
        }
        match lyrics::parse_plain_text(text) {
            Ok(content) => {
                return AudioLyricsState::Ready(AudioLyrics {
                    source: LyricsSource::EmbeddedUnsync,
                    content,
                });
            }
            Err(_) => failed = true,
        }
    }
    if let Some(content) = unsynced {
        AudioLyricsState::Ready(AudioLyrics {
            source: LyricsSource::EmbeddedUnsync,
            content,
        })
    } else if failed {
        AudioLyricsState::Failed
    } else {
        AudioLyricsState::Missing
    }
}

fn read_lyrics_file(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("lyrics path is not a file".into());
    }
    if metadata.len() > MAX_LYRICS_BYTES as u64 {
        return Err(format!("{:?}", LyricsError::TooLarge));
    }
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take((MAX_LYRICS_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > MAX_LYRICS_BYTES {
        return Err(format!("{:?}", LyricsError::TooLarge));
    }
    Ok(bytes)
}

fn read_cover(path: &Path) -> Option<AudioCover> {
    let directory = path.parent()?;
    let stem = path.file_stem()?;
    for extension in COVER_EXTENSIONS {
        let mut candidate = directory.join(stem);
        candidate.set_extension(extension);
        if let Some(bytes) = read_cover_file(&candidate) {
            return Some(AudioCover {
                bytes: bytes.into(),
                origin: AudioCoverOrigin::Sidecar(candidate),
            });
        }
    }
    if let Some(bytes) = read_embedded_cover(path) {
        return Some(AudioCover {
            bytes: bytes.into(),
            origin: AudioCoverOrigin::Embedded,
        });
    }
    for name in FOLDER_COVER_NAMES {
        for extension in COVER_EXTENSIONS {
            let mut candidate = directory.join(name);
            candidate.set_extension(extension);
            if let Some(bytes) = read_cover_file(&candidate) {
                return Some(AudioCover {
                    bytes: bytes.into(),
                    origin: AudioCoverOrigin::Folder(candidate),
                });
            }
        }
    }
    None
}

fn read_cover_file(path: &Path) -> Option<Vec<u8>> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_COVER_BYTES as u64 {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take((MAX_COVER_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    valid_cover_bytes(&bytes).then_some(bytes)
}

fn read_embedded_cover(path: &Path) -> Option<Vec<u8>> {
    let metadata = std::fs::metadata(path).ok()?;
    if metadata.len() > MAX_EMBEDDED_COVER_FILE_BYTES {
        return None;
    }
    let options = ParseOptions::new()
        .parsing_mode(ParsingMode::BestAttempt)
        .read_properties(false)
        .read_cover_art(true);
    let probe = lofty::probe::Probe::open(path).ok()?.options(options);
    let tagged = probe.guess_file_type().ok()?.read().ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let mut pictures = tag.pictures().iter().enumerate().collect::<Vec<_>>();
    pictures.sort_by_key(|(index, picture)| {
        let rank = match picture.pic_type() {
            PictureType::CoverFront => 0,
            PictureType::Other => 1,
            _ => 2,
        };
        (rank, *index)
    });
    for (_, picture) in pictures {
        let bytes = picture.data();
        if bytes.len() <= MAX_COVER_BYTES && valid_cover_bytes(bytes) {
            return Some(bytes.to_vec());
        }
    }
    None
}

/// Accepts cover bytes with a supported image header and bounded pixel
/// dimensions. Only the header is parsed here (the core has no image decoder);
/// the UI layer's `decode_cover_art` performs the bounded full decode and
/// falls back to the placeholder cover when it fails.
fn valid_cover_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > MAX_COVER_BYTES {
        return false;
    }
    // `probe_bytes` recognizes PNG, JPEG, WebP, GIF, TIFF, HEIF and BMP from
    // magic bytes alone; HEIF is not a supported cover format.
    let photo = crate::photo::probe_bytes(bytes, None);
    if photo.is_heif() {
        return false;
    }
    let Some((width, height)) = photo.size else {
        return false;
    };
    width > 0
        && height > 0
        && width <= MAX_COVER_DIMENSION
        && height <= MAX_COVER_DIMENSION
        && u64::from(width) * u64::from(height) <= MAX_COVER_PIXELS
}

fn collect_artists(tag: &lofty::tag::Tag) -> Vec<String> {
    let mut artists = Vec::new();
    let multi = tag.get_strings(ItemKey::TrackArtists).collect::<Vec<_>>();
    if !multi.is_empty() {
        push_artists(&mut artists, multi.into_iter());
    } else {
        let single = tag.get_strings(ItemKey::TrackArtist).collect::<Vec<_>>();
        push_artists(&mut artists, single.into_iter());
    }
    artists
}

fn push_artists<'a>(artists: &mut Vec<String>, values: impl Iterator<Item = &'a str>) {
    for value in values.take(MAX_TEXT_ITEMS) {
        let Some(value) = clean_text(value) else {
            continue;
        };
        if !artists.iter().any(|artist| artist == &value) {
            artists.push(value);
            if artists.len() == MAX_ARTISTS {
                break;
            }
        }
    }
}

fn clean_text(value: &str) -> Option<String> {
    let mut cleaned = String::new();
    for ch in value.chars() {
        if ch == '\0' || ch == '\u{FFFD}' || (ch.is_control() && !ch.is_whitespace()) {
            return None;
        }
        if ch.is_whitespace() {
            if !cleaned.is_empty() && !cleaned.ends_with(' ') {
                cleaned.push(' ');
            }
        } else {
            cleaned.push(ch);
        }
        if cleaned.chars().count() > MAX_TEXT_CHARS {
            return None;
        }
    }
    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

fn positive_u32(value: Option<u32>) -> Option<u32> {
    value.filter(|value| *value > 0)
}

fn reliable_bitrate(value: Option<u32>) -> Option<u32> {
    value.filter(|value| *value > 0 && *value <= 100_000)
}

fn lossless_bit_depth(file_type: FileType, value: Option<u8>) -> Option<u8> {
    let source_depth = matches!(
        file_type,
        FileType::Flac
            | FileType::Wav
            | FileType::Aiff
            | FileType::Ape
            | FileType::WavPack
            | FileType::Dsf
            | FileType::Dff
            | FileType::Mp4
    );
    source_depth
        .then_some(value)
        .flatten()
        .filter(|depth| (1..=64).contains(depth))
}

fn format_label(file_type: FileType, path: &Path) -> Option<String> {
    let label = match file_type {
        FileType::Aac => "AAC",
        FileType::Aiff => "AIFF",
        FileType::Ape => "APE",
        FileType::Dff => "DFF",
        FileType::Dsf => "DSF",
        FileType::Flac => "FLAC",
        FileType::Mpeg => "MP3",
        FileType::Mp4 => {
            let extension = path.extension().and_then(|ext| ext.to_str());
            if extension.is_some_and(|extension| extension.eq_ignore_ascii_case("m4a")) {
                "M4A"
            } else {
                "MP4"
            }
        }
        FileType::Mpc => "MPC",
        FileType::Opus => "Opus",
        FileType::Vorbis => "OGG Vorbis",
        FileType::Speex => "Ogg Speex",
        FileType::Wav => "WAV",
        FileType::WavPack => "WavPack",
        FileType::Custom(_) => {
            const MAX_EXTENSION_CHARS: usize = 12;
            let extension = path.extension().and_then(|ext| ext.to_str())?;
            if extension.is_empty()
                || extension.chars().count() > MAX_EXTENSION_CHARS
                || !extension.chars().all(|ch| ch.is_ascii_alphanumeric())
            {
                return None;
            }
            return Some(extension.to_ascii_uppercase());
        }
        _ => return None,
    };
    Some(label.to_owned())
}

fn mpeg_has_vbr_header(path: &Path) -> bool {
    const SCAN_BYTES: usize = 2 * 1024 * 1024;
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    if file.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    let mut data = Vec::with_capacity(64 * 1024);
    if file.take(SCAN_BYTES as u64).read_to_end(&mut data).is_err() {
        return false;
    }
    for start in 0..data.len().saturating_sub(4) {
        let header = &data[start..start + 4];
        if header[0] != 0xFF || header[1] & 0xE0 != 0xE0 {
            continue;
        }
        let version = (header[1] >> 3) & 0x03;
        let layer = (header[1] >> 1) & 0x03;
        let bitrate_index = header[2] >> 4;
        let sample_rate_index = (header[2] >> 2) & 0x03;
        if version == 1
            || layer == 0
            || bitrate_index == 0
            || bitrate_index == 15
            || sample_rate_index == 3
        {
            continue;
        }
        let has_crc = header[1] & 0x01 == 0;
        let mono = header[3] >> 6 == 0x03;
        let side_info = match (version, layer, mono) {
            (_, 3, true) | (_, 3, false) => {
                // Layer I has a fixed 32-bit allocation field, not MPEG Layer III side info.
                0
            }
            (3, 1, true) => 17,
            (3, 1, false) => 32,
            (_, 1, true) => 9,
            (_, 1, false) => 17,
            _ => continue,
        };
        if layer != 1 {
            continue;
        }
        let marker = start + 4 + usize::from(has_crc) * 2 + side_info;
        if data
            .get(marker..marker + 4)
            .is_some_and(|marker| marker == b"Xing" || marker == b"Info")
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/audio")
            .join(name)
    }

    #[test]
    fn reads_lossless_source_depth_and_stream_average() {
        let sixteen = read_audio_source(&fixture("tone16.flac")).unwrap();
        assert_eq!(sixteen.presentation.title.as_deref(), Some("tone16"));
        assert_eq!(sixteen.source.format.as_deref(), Some("FLAC"));
        assert_eq!(sixteen.source.bit_depth, Some(16));
        assert_eq!(sixteen.source.sample_rate_hz, Some(44_100));
        assert_eq!(sixteen.source.channels, Some(2));
        assert_eq!(
            sixteen.source.audio_bitrate_kind,
            Some(AudioBitrateKind::Average)
        );
        assert!(sixteen.source.audio_bitrate_kbps.is_some());

        let twenty_four = read_audio_source(&fixture("tone24.flac")).unwrap();
        assert_eq!(twenty_four.source.bit_depth, Some(24));
    }

    #[test]
    fn reads_id3v23_utf16_and_id3v24_unicode_without_lossy_depth() {
        let v23 = read_audio_source(&fixture("id3v23-utf16.mp3")).unwrap();
        assert_eq!(v23.presentation.title.as_deref(), Some("夜曲"));
        assert_eq!(v23.presentation.artists, vec!["周杰伦"]);
        assert_eq!(v23.presentation.album.as_deref(), Some("十一月的萧邦"));
        assert_eq!(v23.source.format.as_deref(), Some("MP3"));
        assert_eq!(v23.source.bit_depth, None);

        let v24 = read_audio_source(&fixture("id3v24.mp3")).unwrap();
        assert_eq!(v24.presentation.title.as_deref(), Some("晴天"));
        assert_eq!(v24.presentation.artists, vec!["周杰伦"]);
    }

    #[test]
    fn reads_other_common_formats_and_omits_nominal_vorbis_bitrate() {
        let wav = read_audio_source(&fixture("tone.wav")).unwrap();
        assert_eq!(wav.source.format.as_deref(), Some("WAV"));
        assert_eq!(wav.source.bit_depth, Some(16));
        assert_eq!(
            wav.source.audio_bitrate_kind,
            Some(AudioBitrateKind::Constant)
        );

        let m4a = read_audio_source(&fixture("tone.m4a")).unwrap();
        assert_eq!(m4a.source.format.as_deref(), Some("M4A"));
        assert_eq!(m4a.presentation.title.as_deref(), Some("M4A Song"));
        assert_eq!(
            m4a.source.bit_depth, None,
            "AAC must not expose a decoded sample depth"
        );

        let ogg = read_audio_source(&fixture("tone.ogg")).unwrap();
        assert_eq!(ogg.source.format.as_deref(), Some("OGG Vorbis"));
        assert_eq!(ogg.source.audio_bitrate_kbps, None);

        let opus = read_audio_source(&fixture("tone.opus")).unwrap();
        assert_eq!(opus.source.format.as_deref(), Some("Opus"));
        assert_eq!(opus.source.sample_rate_hz, Some(48_000));
        assert_eq!(
            opus.source.audio_bitrate_kind,
            Some(AudioBitrateKind::Average)
        );
    }

    #[test]
    fn invalid_tag_text_is_missing_and_title_falls_back_to_filename() {
        assert_eq!(clean_text(" \0\u{1} "), None);
        assert_eq!(clean_text("\u{FFFD}"), None);
        assert_eq!(clean_text("  A \n  B  ").as_deref(), Some("A B"));
        assert_eq!(clean_text(&"x".repeat(MAX_TEXT_CHARS + 1)), None);
    }

    #[test]
    fn cover_priority_is_sidecar_then_embedded_then_folder() {
        let embedded = read_audio_source(&fixture("embedded-cover.flac")).unwrap();
        assert_eq!(
            embedded.cover.as_ref().map(|cover| &cover.origin),
            Some(&AudioCoverOrigin::Embedded)
        );

        let directory = tempfile::tempdir().unwrap();
        let audio = directory.path().join("song.flac");
        std::fs::copy(fixture("tone16.flac"), &audio).unwrap();
        std::fs::copy(fixture("cover.png"), directory.path().join("folder.png")).unwrap();
        assert_eq!(
            read_audio_source(&audio)
                .unwrap()
                .cover
                .as_ref()
                .map(|cover| &cover.origin),
            Some(&AudioCoverOrigin::Folder(
                directory.path().join("folder.png")
            ))
        );

        std::fs::copy(fixture("cover.png"), directory.path().join("song.png")).unwrap();
        std::fs::copy(fixture("cover.jpg"), directory.path().join("song.jpg")).unwrap();
        assert_eq!(
            read_audio_source(&audio)
                .unwrap()
                .cover
                .as_ref()
                .map(|cover| &cover.origin),
            Some(&AudioCoverOrigin::Sidecar(
                directory.path().join("song.jpg")
            ))
        );

        std::fs::write(directory.path().join("song.jpg"), b"not an image").unwrap();
        assert_eq!(
            read_audio_source(&audio)
                .unwrap()
                .cover
                .as_ref()
                .map(|cover| &cover.origin),
            Some(&AudioCoverOrigin::Sidecar(
                directory.path().join("song.png")
            ))
        );
    }

    #[test]
    fn missing_and_invalid_resources_leave_cover_empty_without_affecting_source_facts() {
        let directory = tempfile::tempdir().unwrap();
        let audio = directory.path().join("bare.wav");
        std::fs::copy(fixture("tone.wav"), &audio).unwrap();
        let facts = read_audio_source(&audio).unwrap();
        assert!(facts.cover.is_none());
        assert_eq!(facts.source.format.as_deref(), Some("WAV"));
        assert_eq!(facts.source.bit_depth, Some(16));

        std::fs::write(directory.path().join("bare.png"), b"not an image").unwrap();
        assert!(read_audio_source(&audio).unwrap().cover.is_none());

        let broken = directory.path().join("broken.mp3");
        std::fs::write(&broken, b"not audio").unwrap();
        assert!(read_audio_source(&broken).is_err());
    }

    #[test]
    fn sidecar_lyrics_win_and_selected_lyrics_are_explicitly_marked() {
        let directory = tempfile::tempdir().unwrap();
        let audio = directory.path().join("song.flac");
        std::fs::copy(fixture("tone16.flac"), &audio).unwrap();
        assert_eq!(
            read_audio_source(&audio).unwrap().lyrics,
            AudioLyricsState::Missing
        );

        let sidecar = directory.path().join("song.lrc");
        std::fs::write(&sidecar, "[00:01.00]第一句\n[00:02.00]第二句\n").unwrap();
        let AudioLyricsState::Ready(automatic) = read_audio_source(&audio).unwrap().lyrics else {
            panic!("expected sidecar lyrics");
        };
        assert_eq!(automatic.source, LyricsSource::Sidecar(sidecar.clone()));
        assert!(matches!(automatic.content, LyricsContent::Synced(_)));

        let selected_path = directory.path().join("manual.lrc");
        std::fs::write(&selected_path, "[00:03.00]手选").unwrap();
        let selected = read_selected_lyrics(&selected_path).unwrap();
        assert_eq!(selected.source, LyricsSource::UserSelected(selected_path));

        std::fs::write(&sidecar, "not valid\0lrc").unwrap();
        assert_eq!(
            read_audio_source(&audio).unwrap().lyrics,
            AudioLyricsState::Failed
        );
    }

    #[test]
    fn embedded_lyrics_prefer_synced_then_keep_plain_text_unsynced() {
        let synced = read_audio_source(&fixture("embedded-synced-lyrics.flac")).unwrap();
        let AudioLyricsState::Ready(lyrics) = synced.lyrics else {
            panic!("expected embedded synced lyrics");
        };
        assert_eq!(lyrics.source, LyricsSource::EmbeddedSynced);
        let LyricsContent::Synced(groups) = lyrics.content else {
            panic!("expected a timeline");
        };
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].time_ms, 500);
        assert_eq!(groups[0].text, vec!["Hello synced"]);
        assert_eq!(groups[1].time_ms, 1_000);

        let unsynced = read_audio_source(&fixture("embedded-unsync-lyrics.m4a")).unwrap();
        let AudioLyricsState::Ready(lyrics) = unsynced.lyrics else {
            panic!("expected embedded unsynced lyrics");
        };
        assert_eq!(lyrics.source, LyricsSource::EmbeddedUnsync);
        assert_eq!(
            lyrics.content,
            LyricsContent::Plain(vec![
                "Plain unsync line one".into(),
                "Plain unsync line two".into()
            ])
        );

        let id3 = read_audio_source(&fixture("embedded-unsync-lyrics.mp3")).unwrap();
        let AudioLyricsState::Ready(lyrics) = id3.lyrics else {
            panic!("expected ID3 unsynced lyrics");
        };
        assert_eq!(lyrics.source, LyricsSource::EmbeddedUnsync);
        assert_eq!(
            lyrics.content,
            LyricsContent::Plain(vec![
                "Unsynced id3 line one".into(),
                "Unsynced id3 line two".into()
            ])
        );
    }

    #[test]
    fn broken_sidecar_reports_failure_instead_of_falling_back_or_claiming_missing() {
        let directory = tempfile::tempdir().unwrap();
        let audio = directory.path().join("song.flac");
        std::fs::copy(fixture("embedded-synced-lyrics.flac"), &audio).unwrap();
        let AudioLyricsState::Ready(embedded) = read_audio_source(&audio).unwrap().lyrics else {
            panic!("expected embedded synced lyrics");
        };
        assert_eq!(embedded.source, LyricsSource::EmbeddedSynced);
        std::fs::write(directory.path().join("song.lrc"), b"not valid\0lrc").unwrap();
        assert_eq!(
            read_audio_source(&audio).unwrap().lyrics,
            AudioLyricsState::Failed
        );
        std::fs::write(directory.path().join("song.lrc"), "[00:09.00]Sidecar").unwrap();
        let AudioLyricsState::Ready(lyrics) = read_audio_source(&audio).unwrap().lyrics else {
            panic!("expected sidecar lyrics");
        };
        assert_eq!(
            lyrics.source,
            LyricsSource::Sidecar(directory.path().join("song.lrc"))
        );
    }

    #[test]
    fn m4a_embedded_cover_is_read() {
        let facts = read_audio_source(&fixture("embedded-cover.m4a")).unwrap();
        assert_eq!(
            facts.cover.as_ref().map(|cover| &cover.origin),
            Some(&AudioCoverOrigin::Embedded)
        );
    }

    #[test]
    fn cover_validation_requires_a_supported_header_and_bounded_dimensions() {
        assert!(!valid_cover_bytes(&[]));
        assert!(!valid_cover_bytes(b"not an image"));
        let png = std::fs::read(fixture("cover.png")).unwrap();
        assert!(valid_cover_bytes(&png));
        assert!(valid_cover_bytes(
            &std::fs::read(fixture("cover.jpg")).unwrap()
        ));

        let mut oversized = png;
        // PNG IHDR width/height are big-endian 32-bit fields at bytes 16..24.
        oversized[16..20].copy_from_slice(&(MAX_COVER_DIMENSION + 1).to_be_bytes());
        assert!(!valid_cover_bytes(&oversized));
        oversized[16..24].copy_from_slice(&[0, 0, 0, 16, 0, 0, 16, 0]);
        assert!(valid_cover_bytes(&oversized));
        oversized[16..20].copy_from_slice(&(MAX_COVER_DIMENSION + 1).to_be_bytes());
        oversized[20..24].copy_from_slice(&(MAX_COVER_DIMENSION + 1).to_be_bytes());
        assert!(!valid_cover_bytes(&oversized));
    }
}
