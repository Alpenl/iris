//! Photo header probing (colour profiles, dimensions, HEIF transforms, EXIF)
//! and structured per-file `mpv` filter generation.

mod containers;
mod exif;
mod heif;
pub mod icc;
mod sparse;
pub mod transfer;
mod version;

use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read, Seek};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::geometry::OrientationTransform;
pub use exif::{CaptureTime, ExifSummary};
pub use icc::Colour;
pub use sparse::{
    probe_capture_time, probe_capture_time_with_buf, probe_remote, sniff_remote_photo,
};
pub use version::FileVersion;

use containers::{ColourTag, Header, PhotoFormat, ProbeGoal, detect_photo_format};

/// These local formats require a verified image preview. Extension matching
/// alone never authorizes a decoder or a native presentation.
pub fn is_preview_format(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            crate::library::LOCAL_PREVIEW_EXT
                .iter()
                .any(|k| ext.eq_ignore_ascii_case(k))
        })
}

/// Longest side handed to mpv's GPU renderer, including at actual size.
pub(crate) const MAX_SIDE: u32 = 8192;

// Small desktops cannot show a four-megapixel fit surface. Use the
// virtual desktop (all monitors), not just the primary monitor, so moving
// a window to a larger display never depends on the starting monitor.
#[cfg(windows)]
fn desktop_size() -> (i32, i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    };
    // SAFETY: These queries have no pointer arguments or thread affinity.
    unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// A full 8K upload on Windows can leave DComp waiting over a second
/// after decode. Only reduce pictures that already exceed the fit limit
/// at MAX_SIDE. This preserves narrow strips and smaller originals.
#[cfg(any(windows, test))]
fn windows_fit_side(w: u32, h: u32, desktop: (i32, i32)) -> u32 {
    const LIMIT: u64 = 4 << 20;
    let (long, short) = (w.max(h), w.min(h));
    if u64::from(long.min(MAX_SIDE)).pow(2) * u64::from(short) <= LIMIT * u64::from(long) {
        return MAX_SIDE;
    }
    let pixels = match desktop {
        (x, y) if x > 0 && y > 0 => (x as u64 * y as u64).clamp(1 << 20, LIMIT),
        _ => LIMIT,
    };
    let edge = (pixels * u64::from(long) / u64::from(short)).isqrt();
    // Match scale's even short axis without rounding an in-budget original.
    (edge.min(u64::from(MAX_SIDE)) as u32) & !1
}

/// Photo canvas background choice. Persisted globally across windows and launches;
/// never baked into a photo or a decoded frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoBackground {
    #[default]
    Dark,
    Light,
    Checker,
}

impl PhotoBackground {
    pub const ALL: [Self; 3] = [Self::Dark, Self::Light, Self::Checker];

    /// Neutral sRGB shades shared by native composition and libmpv.
    pub const fn shades(self) -> [u8; 2] {
        match self {
            Self::Dark => [0, 0],
            Self::Light => [255, 255],
            Self::Checker => [128, 192],
        }
    }

    pub(crate) fn mpv_options(self) -> Vec<(&'static str, String)> {
        let gray = |v: u8| format!("#{v:02X}{v:02X}{v:02X}");
        let [a, b] = self.shades();
        if self == Self::Checker {
            vec![
                ("background-color", gray(0)),
                ("background-tile-color-0", gray(a)),
                ("background-tile-color-1", gray(b)),
                ("background", "tiles".into()),
            ]
        } else {
            vec![
                ("background-color", gray(a)),
                ("background", "color".into()),
            ]
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mirror {
    /// Left-right (`hflip`).
    Horizontal,
    /// Top-bottom (`vflip`).
    Vertical,
}

/// Only classic, uncompressed BITMAPINFOHEADER pixels have a known layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BmpLayout {
    Opaque,
    Bgra { offset: u32, bottom_up: bool },
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeifKind {
    Generic,
    AvifStill,
}

/// What a photo's header says.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Photo {
    pub colour: Option<Colour>,
    pub(crate) version: Option<FileVersion>,
    pub(crate) animation_candidate: bool,
    pub bmp: Option<BmpLayout>,
    /// Classic TIFF with a primary raster in IFD0. The decoder must still
    /// verify the frame count, colour format and dimensions.
    pub primary_tiff: bool,
    /// Stored pixel size, before any rotation.
    pub size: Option<(u32, u32)>,
    /// EXIF or HEIF mirror in source space, before clockwise rotation.
    pub mirror: Option<Mirror>,
    pub rotate_cw: u16,
    /// EXIF value before decoder-owned orientation is applied.
    pub exif_orientation: Option<u16>,
    pub(crate) heif: Option<HeifKind>,
    pub(crate) filter_orientation: bool,
    pub exif: Option<ExifSummary>,
}

impl Photo {
    /// The identity read alongside this local open. Probes of remote data
    /// and metadata-only queries do not carry a filesystem identity.
    pub fn version(&self) -> Option<&FileVersion> {
        self.version.as_ref()
    }

    pub fn is_heif(&self) -> bool {
        self.heif.is_some()
    }

    /// Returns whether `vf` (`hflip`/`vflip` + `format=rotate=...`) owns orientation
    /// instead of relying on `libavcodec`'s `DISPLAYMATRIX`.
    pub(crate) fn uses_filter_orientation(&self) -> bool {
        self.filter_orientation
            || (self.is_heif()
                && (self.size.is_some() || self.rotate_cw != 0 || self.mirror.is_some()))
    }

    /// Clockwise orientation of the displayed photo, before user rotation.
    pub fn display_rotation(&self) -> u16 {
        if self.uses_filter_orientation() || self.is_heif() {
            self.rotate_cw
        } else {
            match self.exif_orientation {
                Some(3 | 4) => 180,
                Some(5 | 6) => 90,
                Some(7 | 8) => 270,
                _ => 0,
            }
        }
    }

    /// Canonical [`OrientationTransform`] combining container (`irot`/`imir`) and EXIF orientation.
    pub fn normalized_orientation(&self) -> OrientationTransform {
        if self.uses_filter_orientation() || self.is_heif() {
            OrientationTransform {
                rotate_cw: self.rotate_cw,
                hflip: self.mirror == Some(Mirror::Horizontal),
                vflip: self.mirror == Some(Mirror::Vertical),
            }
            .normalized()
        } else {
            OrientationTransform::from_exif_orientation(self.exif_orientation.unwrap_or(1))
        }
    }

    /// Effective displayed pixel `(width, height)` after container/EXIF orientation and `extra_rotate_cw`.
    pub fn display_dimensions(&self, extra_rotate_cw: u16) -> Option<(u32, u32)> {
        self.size.map(|(w, h)| {
            self.normalized_orientation()
                .with_user_transforms(extra_rotate_cw, false, false)
                .transformed_dimensions(w, h)
        })
    }

    pub(crate) fn mpv_fit_side(&self) -> u32 {
        #[cfg(windows)]
        if !self.animation_candidate
            && let Some((w, h)) = self.size
        {
            return windows_fit_side(w, h, desktop_size());
        }
        MAX_SIDE
    }

    /// Video filter chain with an optional extra clockwise rotation (`0/90/180/270`).
    pub(crate) fn vf_chain(&self, extra_rotate_cw: u16) -> Option<String> {
        self.vf_chain_with_transforms(
            extra_rotate_cw,
            false,
            false,
            self.uses_filter_orientation(),
            self.mpv_fit_side(),
        )
    }

    /// Combines user flips expressed in source space with a file's source mirror.
    /// Keep the format filter last so the mirror filters cannot strip colour metadata.
    pub(crate) fn vf_chain_with_transforms(
        &self,
        extra_rotate_cw: u16,
        extra_hflip: bool,
        extra_vflip: bool,
        set_filter_rotation: bool,
        max_side: u32,
    ) -> Option<String> {
        let mut vf = Vec::new();
        if let Some((w, h)) = self.size
            && w.max(h) > max_side
        {
            vf.push(if w >= h {
                format!("scale=w={max_side}:h=-2")
            } else {
                format!("scale=w=-2:h={max_side}")
            });
        }
        let net_hflip = (self.mirror == Some(Mirror::Horizontal)) ^ extra_hflip;
        let net_vflip = (self.mirror == Some(Mirror::Vertical)) ^ extra_vflip;
        if net_hflip {
            vf.push("hflip".into());
        }
        if net_vflip {
            vf.push("vflip".into());
        }
        // When the user cancels the file mirror, no flip filter remains.
        // mpv's format=rotate overwrites rotation but keeps the decoder's
        // vertical flip. Drop just the display matrix before restoring rotation.
        if self.mirror.is_some() && !net_hflip && !net_vflip {
            vf.push("lavfi=[sidedata=mode=delete:type=DISPLAYMATRIX]".into());
        }
        let colour = self.colour.and_then(|c| c.mpv_format());
        let mut format: Vec<String> = colour.into_iter().collect();
        let rot = (self.rotate_cw + extra_rotate_cw % 360) % 360;
        if set_filter_rotation && (rot != 0 || self.rotate_cw != 0 || self.mirror.is_some()) {
            format.push(format!("rotate={rot}"));
        }
        if !format.is_empty() {
            vf.push(format!("format={}", format.join(":")));
        }
        (!vf.is_empty()).then(|| vf.join(","))
    }

    /// Structured per-file `loadfile_with_options` key-value pairs.
    pub(crate) fn mpv_options(&self, background: PhotoBackground) -> Vec<(&'static str, String)> {
        let mut opts = background.mpv_options();
        // Stream discovery can decode the AV1 packet a second time. A
        // local still with verified primary AV1 properties needs no scan.
        if self.heif == Some(HeifKind::AvifStill) {
            opts.push(("demuxer-lavf-probe-info", "no".into()));
        }
        if let Some(chain) = self.vf_chain(0) {
            opts.push(("vf", chain));
        }
        if self.colour.and_then(|c| c.mpv_format()).is_some() {
            opts.push(("gamut-mapping-mode", "clip".into()));
        }
        opts
    }
}

fn exif_to_source_transform(exif_orientation: u16) -> (Option<Mirror>, u16) {
    match exif_orientation {
        2 => (Some(Mirror::Horizontal), 0),
        3 => (None, 180),
        4 => (Some(Mirror::Vertical), 0),
        5 => (Some(Mirror::Vertical), 90),
        6 => (None, 90),
        7 => (Some(Mirror::Vertical), 270),
        8 => (None, 270),
        _ => (None, 0),
    }
}

fn source_transform_to_exif(mirror: Option<Mirror>, rotate_cw: u16) -> u16 {
    match (mirror, rotate_cw % 360) {
        (None, 90) => 6,
        (None, 180) => 3,
        (None, 270) => 8,
        (Some(Mirror::Horizontal), 0) | (Some(Mirror::Vertical), 180) => 2,
        (Some(Mirror::Vertical), 0) | (Some(Mirror::Horizontal), 180) => 4,
        (Some(Mirror::Vertical), 90) | (Some(Mirror::Horizontal), 270) => 5,
        (Some(Mirror::Vertical), 270) | (Some(Mirror::Horizontal), 90) => 7,
        _ => 1,
    }
}

fn finish_header(mut h: Header, fmt: PhotoFormat) -> Photo {
    let colour = match h.colour {
        Some(ColourTag::Icc(raw)) => icc::classify_icc(&raw),
        Some(ColourTag::Nclx {
            primaries,
            transfer,
        }) => icc::classify_nclx(primaries, transfer),
        None => None,
    };
    let heif = fmt == PhotoFormat::Heif;
    let mut filter_orientation =
        heif && (h.size.is_some() || h.rotate_cw != 0 || h.mirror.is_some());
    match (fmt, h.exif_orientation) {
        (PhotoFormat::Webp | PhotoFormat::Tiff | PhotoFormat::Png, Some(orient @ 2..=8))
        | (PhotoFormat::Jpeg, Some(orient @ (2 | 4 | 5 | 7))) => {
            let (mirror, rotate_cw) = exif_to_source_transform(orient);
            h.mirror = mirror;
            h.rotate_cw = rotate_cw;
            filter_orientation = true;
        }
        _ => {}
    }
    Photo {
        colour,
        size: h.size,
        version: None,
        animation_candidate: h.animation_candidate,
        bmp: h.bmp,
        primary_tiff: h.primary_tiff,
        mirror: h.mirror,
        rotate_cw: h.rotate_cw,
        exif_orientation: h.exif_orientation,
        heif: heif.then_some(HeifKind::Generic),
        filter_orientation,
        exif: h.exif.filter(|e| !e.is_empty()),
    }
}

fn run_probe<R: Read + Seek>(r: &mut R, fmt: PhotoFormat) -> Header {
    run_probe_with_goal(r, fmt, ProbeGoal::Full)
}

fn run_probe_with_goal<R: Read + Seek>(r: &mut R, fmt: PhotoFormat, goal: ProbeGoal) -> Header {
    let mut h = Header::default();
    match fmt {
        PhotoFormat::Jpeg => {
            let _ = containers::jpeg(r, &mut h, goal);
        }
        PhotoFormat::Png => {
            let _ = containers::png(r, &mut h, goal);
        }
        PhotoFormat::Gif if goal == ProbeGoal::Full => {
            let _ = containers::gif(r, &mut h);
        }
        PhotoFormat::Bmp if goal == ProbeGoal::Full => {
            let _ = containers::bmp(r, &mut h);
        }
        PhotoFormat::Gif | PhotoFormat::Bmp => {}
        PhotoFormat::Webp => {
            let _ = containers::webp(r, &mut h, goal);
        }
        PhotoFormat::Heif => {
            let _ = heif::probe(r, &mut h, goal);
        }
        PhotoFormat::Tiff => {
            let mode = match goal {
                ProbeGoal::Full => exif::Mode::Image,
                ProbeGoal::OrientationOnly => exif::Mode::Orientation,
                ProbeGoal::CaptureTimeOnly => exif::Mode::CaptureTime,
            };
            let _ = exif::tiff(r, &mut h, mode);
        }
    }
    h
}

/// Reads orientation (`1..=8`, matching EXIF orientation semantics) from a JPEG, TIFF,
/// WebP, PNG, or HEIF (`irot`/`imir`) file header using magic-byte sniffing first and
/// extension fallback. Returns `1` on unknown/absent.
pub fn exif_orientation(path: &Path) -> u16 {
    let Ok(file) = File::open(path) else {
        return 1;
    };
    let file_len = file.metadata().ok().map(|m| m.len());
    let mut r = BufReader::new(file);
    let prefix = r.fill_buf().unwrap_or(&[]);
    let hint = path.file_name().and_then(|n| n.to_str());
    let Some(fmt) = detect_photo_format(prefix, hint) else {
        return 1;
    };
    let mut h = Header::default();
    match fmt {
        PhotoFormat::Jpeg => {
            let _ = containers::jpeg(&mut r, &mut h, ProbeGoal::OrientationOnly);
        }
        PhotoFormat::Gif | PhotoFormat::Bmp => return 1,
        PhotoFormat::Png => {
            let _ = containers::png(&mut r, &mut h, ProbeGoal::OrientationOnly);
        }
        PhotoFormat::Webp => {
            let _ = containers::webp(&mut r, &mut h, ProbeGoal::OrientationOnly);
        }
        PhotoFormat::Tiff => {
            let _ = exif::tiff(&mut r, &mut h, exif::Mode::Orientation);
        }
        PhotoFormat::Heif => {
            let _ = match file_len {
                Some(len) => heif::probe_with_len(&mut r, len, &mut h, ProbeGoal::OrientationOnly),
                None => heif::probe(&mut r, &mut h, ProbeGoal::OrientationOnly),
            };
            return source_transform_to_exif(h.mirror, h.rotate_cw);
        }
    }
    h.exif_orientation.unwrap_or(1)
}

/// Probes a local photo's header using magic-byte sniffing first and extension fallback.
pub fn probe(path: &Path) -> Photo {
    probe_local(path, false).unwrap_or_default()
}

/// Reject conclusive damage before committing a local media open. Metadata
/// queries and partial remote responses must still return all available fields.
pub(crate) fn probe_for_open(path: &Path) -> anyhow::Result<Photo> {
    probe_local(path, true)
}

fn probe_local(path: &Path, opening: bool) -> anyhow::Result<Photo> {
    let file = File::open(path)?;
    let meta = file.metadata().ok();
    let file_len = meta.as_ref().map(std::fs::Metadata::len);
    let version = meta
        .as_ref()
        .filter(|_| opening && !crate::library::is_slow_network_path(path))
        .and_then(|meta| FileVersion::from_file(&file, meta));
    let mut r = BufReader::new(file);
    let prefix = r.fill_buf()?;
    let signature = detect_photo_format(prefix, None);
    // Only reject an empty file or plain words when we have the whole
    // input. Leave unknown binaries and textual formats (PNM, SVG, XPM)
    // to the backend, regardless of the filename.
    if opening
        && signature.is_none()
        && file_len == Some(prefix.len() as u64)
        && prefix
            .iter()
            .all(|b| b.is_ascii_alphabetic() || b.is_ascii_whitespace())
    {
        anyhow::bail!("empty or invalid image data");
    }
    let hint = path.file_name().and_then(|n| n.to_str());
    let Some(fmt) = signature.or_else(|| detect_photo_format(&[], hint)) else {
        return Ok(Photo {
            version,
            ..Photo::default()
        });
    };
    let still_avif = opening && heif::still_avif_brand(prefix);
    let h = if fmt == PhotoFormat::Heif
        && let Some(len) = file_len
    {
        let mut h = Header::default();
        let _ = heif::probe_with_len(&mut r, len, &mut h, ProbeGoal::Full);
        h
    } else {
        run_probe(&mut r, fmt)
    };
    if opening
        && h.jpeg_scan
        && let Some(len) = file_len
        && missing_jpeg_end(&mut r, len)
    {
        anyhow::bail!("incomplete JPEG scan");
    }
    let primary_av1 = still_avif && h.primary_av1 && matches!(h.size, Some((1.., 1..)));
    let mut photo = finish_header(h, fmt);
    photo.version = version;
    if primary_av1 {
        photo.heif = Some(HeifKind::AvifStill);
    }
    Ok(photo)
}

/// Look only after the main SOS, never in an embedded thumbnail. Check
/// small scans in full: an EOI may precede trailing data or a motion video.
/// Absence from a sample of a larger scan would prove nothing.
fn missing_jpeg_end(r: &mut BufReader<File>, file_len: u64) -> bool {
    const LIMIT: usize = 4096;
    if r.buffer().len() > LIMIT {
        return false;
    }
    let Some(remaining) = r
        .stream_position()
        .ok()
        .and_then(|pos| file_len.checked_sub(pos))
    else {
        return false;
    };
    if remaining > LIMIT as u64 {
        return false;
    }
    let mut buf = [0; LIMIT];
    let scan = &mut buf[..remaining as usize];
    r.read_exact(scan).is_ok() && !scan.windows(2).any(|m| m == [0xff, 0xd9])
}

/// Reads orientation (`1..=8`, matching EXIF orientation semantics) from in-memory bytes
/// using magic-byte sniffing first and an optional filename/extension hint as fallback.
pub fn exif_orientation_bytes(bytes: &[u8], name_or_ext_hint: Option<&str>) -> u16 {
    let Some(fmt) = detect_photo_format(bytes, name_or_ext_hint) else {
        return 1;
    };
    let mut r = Cursor::new(bytes);
    let mut h = Header::default();
    match fmt {
        PhotoFormat::Jpeg => {
            let _ = containers::jpeg(&mut r, &mut h, ProbeGoal::OrientationOnly);
        }
        PhotoFormat::Gif | PhotoFormat::Bmp => return 1,
        PhotoFormat::Png => {
            let _ = containers::png(&mut r, &mut h, ProbeGoal::OrientationOnly);
        }
        PhotoFormat::Webp => {
            let _ = containers::webp(&mut r, &mut h, ProbeGoal::OrientationOnly);
        }
        PhotoFormat::Tiff => {
            let _ = exif::tiff(&mut r, &mut h, exif::Mode::Orientation);
        }
        PhotoFormat::Heif => {
            let _ = heif::probe_with_len(
                &mut r,
                bytes.len() as u64,
                &mut h,
                ProbeGoal::OrientationOnly,
            );
            return source_transform_to_exif(h.mirror, h.rotate_cw);
        }
    }
    h.exif_orientation.unwrap_or(1)
}

/// Probes a photo header from in-memory bytes (e.g. a Range fetch of a remote photo),
/// using magic-byte sniffing first and an optional filename/extension hint as fallback.
pub fn probe_bytes(bytes: &[u8], name_or_ext_hint: Option<&str>) -> Photo {
    let Some(fmt) = detect_photo_format(bytes, name_or_ext_hint) else {
        return Photo::default();
    };
    finish_header(run_probe(&mut Cursor::new(bytes), fmt), fmt)
}

/// Rejects conclusive image damage on bounded in-memory bytes (e.g. archive photo entries)
/// before committing a native photo open.
pub fn probe_bytes_for_open(bytes: &[u8], name_or_ext_hint: Option<&str>) -> anyhow::Result<Photo> {
    let signature = detect_photo_format(bytes, None);
    if signature.is_none()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphabetic() || b.is_ascii_whitespace())
    {
        anyhow::bail!("empty or invalid image data");
    }
    let Some(fmt) = signature.or_else(|| detect_photo_format(&[], name_or_ext_hint)) else {
        return Ok(Photo::default());
    };
    let still_avif = heif::still_avif_brand(bytes);
    let mut cursor = Cursor::new(bytes);
    let h = if fmt == PhotoFormat::Heif {
        let mut h = Header::default();
        let _ = heif::probe_with_len(&mut cursor, bytes.len() as u64, &mut h, ProbeGoal::Full);
        h
    } else {
        run_probe(&mut cursor, fmt)
    };
    if h.jpeg_scan {
        let pos = cursor.position() as usize;
        let remaining = bytes.get(pos..).unwrap_or(&[]);
        if remaining.len() <= 4096 && !remaining.windows(2).any(|m| m == [0xff, 0xd9]) {
            anyhow::bail!("incomplete JPEG scan");
        }
    }
    let primary_av1 = still_avif && h.primary_av1 && matches!(h.size, Some((1.., 1..)));
    let mut photo = finish_header(h, fmt);
    if primary_av1 {
        photo.heif = Some(HeifKind::AvifStill);
    }
    Ok(photo)
}

#[cfg(test)]
mod tests {
    use super::{
        BmpLayout, Colour, Header, MAX_SIDE, Mirror, Photo, containers, exif_orientation, probe,
        probe_bytes, source_transform_to_exif, windows_fit_side,
    };
    use crate::test_util::TestDir;
    use std::path::{Path, PathBuf};

    fn media_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-media/photo")
    }

    fn media(rel: &str) -> Option<PathBuf> {
        let p = media_root().join(rel);
        p.exists().then_some(p)
    }

    #[test]
    fn windows_fit_limits_upload_area_without_changing_detail_or_orientation() {
        for (w, h) in [
            (2048, 2048),
            (2049, 2047),
            (17000, 1024),
            (0, 0),
            (u32::MAX, 1),
        ] {
            assert_eq!(windows_fit_side(w, h, (1024, 768)), MAX_SIDE);
        }
        for (w, h, edge) in [
            (7680, 4320, 2730),
            (4320, 7680, 2730),
            (8000, 6000, 2364),
            (u32::MAX, u32::MAX, 2048),
        ] {
            assert_eq!(windows_fit_side(w, h, (3840, 2160)), edge);
        }
        assert_eq!(windows_fit_side(7680, 4320, (0, 0)), 2730);
        assert_eq!(windows_fit_side(7680, 4320, (1920, 1080)), 1920);
        assert_eq!(windows_fit_side(4320, 7680, (1024, 768)), 1364);
        assert_eq!(windows_fit_side(4000, 40000, (3840, 2160)), 6476);
        assert_eq!(windows_fit_side(1600, 900, (1024, 768)), MAX_SIDE);
        let mut photo = Photo {
            size: Some((7680, 4320)),
            rotate_cw: 90,
            filter_orientation: true,
            ..Default::default()
        };
        let detail = photo.vf_chain_with_transforms(0, false, false, true, MAX_SIDE);
        assert_eq!(detail.as_deref(), Some("format=rotate=90"));
        assert_eq!(photo.display_dimensions(0), Some((4320, 7680)));
        if cfg!(windows) {
            let edge = photo.mpv_fit_side();
            assert!((1364..=2730).contains(&edge));
            assert_eq!(
                photo.vf_chain(0),
                Some(format!("scale=w={edge}:h=-2,format=rotate=90"))
            );
        } else {
            assert_eq!(photo.vf_chain(0), detail);
        }
        photo.animation_candidate = true;
        assert_eq!(photo.vf_chain(0), detail);
    }

    #[test]
    fn only_primary_tiff_rasters_can_use_a_still_decoder() {
        let mut data = b"II*\0\x08\0\0\0\x03\0".to_vec();
        for (tag, value) in [(256_u16, 17000_u32), (257, 1024), (274, 6)] {
            data.extend(tag.to_le_bytes());
            data.extend([4, 0, 1, 0, 0, 0]);
            data.extend(value.to_le_bytes());
        }
        data.extend([0; 4]);
        let image = probe_bytes(&data, None);
        assert!(image.primary_tiff);
        assert_eq!(image.display_dimensions(0), Some((1024, 17000)));
        for tag in [254_u16, 255, 330, 50706, 34675] {
            data[34..36].copy_from_slice(&tag.to_le_bytes());
            let other = probe_bytes(&data, None);
            assert!(!other.primary_tiff);
            assert_eq!(other.size, Some((17000, 1024)));
        }
    }

    #[test]
    fn bmp_probe_bounds_mpv_uploads_and_preserves_top_down_dimensions() {
        let header = |w: i32, h: i32| {
            let mut b = [0_u8; 54];
            b[..2].copy_from_slice(b"BM");
            b[10..14].copy_from_slice(&54_u32.to_le_bytes());
            b[14..18].copy_from_slice(&40_u32.to_le_bytes());
            b[18..22].copy_from_slice(&w.to_le_bytes());
            b[22..26].copy_from_slice(&h.to_le_bytes());
            b[26..30].copy_from_slice(&[1, 0, 24, 0]);
            b
        };
        for (w, h, filter) in [
            (17000, 1024, Some("scale=w=8192:h=-2")),
            (2400, -17000, Some("scale=w=-2:h=8192")),
            (8192, -4096, None),
        ] {
            let photo = probe_bytes(&header(w, h), Some("renamed.png"));
            assert_eq!(photo.size, Some((w as u32, h.unsigned_abs())));
            assert_eq!(photo.bmp, Some(BmpLayout::Opaque));
            assert_eq!(
                photo
                    .vf_chain_with_transforms(0, false, false, false, MAX_SIDE)
                    .as_deref(),
                filter
            );
            assert_eq!(photo.normalized_orientation(), Default::default());
        }
        for (w, h) in [(0, 1), (-1, 1), (1, 0), (1, i32::MIN)] {
            assert_eq!(probe_bytes(&header(w, h), None).size, None);
        }
        let b = header(100, 200);
        for n in 0..b.len() {
            assert_eq!(probe_bytes(&b[..n], Some("sample.bmp")).size, None);
        }
        for i in [0, 10, 14, 26] {
            let mut invalid = b;
            invalid[i] = 0;
            assert_eq!(probe_bytes(&invalid, Some("sample.bmp")).size, None);
        }
        for height in [1024, -1024] {
            let mut data = header(17000, height);
            data[10] = 70;
            data[28] = 32;
            assert_eq!(
                probe_bytes(&data, None).bmp,
                Some(BmpLayout::Bgra {
                    offset: 70,
                    bottom_up: height > 0,
                })
            );
        }
        for (len, bits, compression) in [(40, 32, 3), (40, 16, 3), (108, 24, 0), (124, 24, 0)] {
            let mut data = header(17000, 1024).to_vec();
            data.resize(14 + len, 0);
            data[10] = (14 + len) as u8;
            data[14] = len as u8;
            data[28] = bits;
            data[30] = compression;
            let photo = probe_bytes(&data, None);
            assert_eq!(photo.bmp, Some(BmpLayout::Other));
            assert_eq!(photo.vf_chain(0).as_deref(), Some("scale=w=8192:h=-2"));
        }
    }

    #[test]
    fn animation_probe_uses_container_flags_instead_of_the_filenames() {
        let gif = probe_bytes(b"GIF89a\x10\0\x08\0", Some("renamed.png"));
        assert_eq!(gif.size, Some((16, 8)));
        assert!(gif.animation_candidate);
        assert!(!probe_bytes(b"GIF87a\0\0\x08\0", None).animation_candidate);

        let png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x10\0\0\0\x08\x08\x06\0\0\0\0\0\0\0";
        assert!(!probe_bytes(png, Some("single.apng")).animation_candidate);
        let control = b"\0\0\0\x08acTL\0\0\0\x02\0\0\0\0\0\0\0\0";
        let animated = probe_bytes(&[&png[..], &control[..]].concat(), Some("animated.png"));
        assert_eq!(animated.size, Some((16, 8)));
        assert!(animated.animation_candidate);

        let mut webp = *b"RIFF\x16\0\0\0WEBPVP8X\x0a\0\0\0\x10\0\0\0\x0f\0\0\x07\0\0";
        assert!(!probe_bytes(&webp, Some("single.gif")).animation_candidate);
        webp[20] |= 2;
        let animated = probe_bytes(&webp, None);
        assert!(animated.animation_candidate);
        assert_eq!(animated.size, Some((16, 8)));
    }

    #[test]
    fn reads_colour_size_and_heif_rotation_from_test_media() {
        let icc_dir = media_root().join("icc");
        if icc_dir.is_dir() {
            for (file, want) in [
                ("icc/red-untagged.png", None),
                ("icc/red-srgb.png", Some("bt.709")),
                ("icc/red-p3.png", Some("display-p3")),
                ("icc/red-adobergb.png", Some("adobe")),
                ("icc/red-p3-jpeg.jpg", Some("display-p3")),
                ("icc/red-p3-webp.webp", Some("display-p3")),
            ] {
                let p = media_root().join(file);
                assert!(p.exists(), "missing canonical ICC fixture {file}");
                assert_eq!(probe(&p).colour.map(|c| c.primaries), want, "{file}");
            }
        }
        for (file, size, rotate) in [
            ("exif/exif-o6.jpg", (3000, 2000), 0),
            ("exif/heic-o6.heic", (3000, 2000), 90),
            ("heic/heic-48mp-8064x6048.heic", (8064, 6048), 0),
            ("huge/huge-20000x3000.png", (20000, 3000), 0),
        ] {
            let Some(p) = media(file) else { continue };
            let photo = probe(&p);
            assert_eq!(
                (photo.size, photo.rotate_cw),
                (Some(size), rotate),
                "{file}"
            );
            if file == "exif/heic-o6.heic" {
                assert_eq!(exif_orientation(&p), 6);
            }
        }
    }

    #[test]
    fn heif_irot_and_imir_map_to_exif_orientation() {
        assert_eq!(source_transform_to_exif(None, 0), 1);
        assert_eq!(source_transform_to_exif(Some(Mirror::Horizontal), 0), 2);
        assert_eq!(source_transform_to_exif(None, 180), 3);
        assert_eq!(source_transform_to_exif(Some(Mirror::Vertical), 0), 4);
        assert_eq!(source_transform_to_exif(Some(Mirror::Vertical), 90), 5);
        assert_eq!(source_transform_to_exif(None, 90), 6);
        assert_eq!(source_transform_to_exif(Some(Mirror::Vertical), 270), 7);
        assert_eq!(source_transform_to_exif(None, 270), 8);

        // Synthetic minimal HEIF with `ftyp(heic)` + `meta` -> `iprp` -> `ipco` -> `irot(3)` (90° CW).
        fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            out
        }
        let ipco = atom(b"ipco", &atom(b"irot", &[3]));
        let iprp = atom(b"iprp", &ipco);
        let mut meta_body = vec![0, 0, 0, 0];
        meta_body.extend_from_slice(&iprp);
        let mut heif = atom(b"ftyp", b"heic\0\0\0\0heic");
        heif.extend_from_slice(&atom(b"meta", &meta_body));

        let dir = TestDir::new("photo-heif-irot");
        let file = dir.join("rotated.heic");
        std::fs::write(&file, &heif).unwrap();
        assert_eq!(exif_orientation(&file), 6);
    }

    #[test]
    fn structured_mpv_options_and_mirror_math() {
        use super::PhotoBackground;
        assert_eq!(
            Photo::default().mpv_options(PhotoBackground::default()),
            vec![
                ("background-color", "#000000".into()),
                ("background", "color".into())
            ]
        );
        let tiles = Photo::default().mpv_options(PhotoBackground::Checker);
        assert_eq!(tiles.last(), Some(&("background", "tiles".into())));
        assert!(tiles.contains(&("background-tile-color-0", "#808080".into())));
        assert!(tiles.contains(&("background-tile-color-1", "#C0C0C0".into())));
        let portrait = Photo {
            colour: Some(Colour {
                primaries: "display-p3",
                gamma: Some("srgb"),
            }),
            size: Some((4000, 40000)),
            rotate_cw: 90,
            heif: Some(super::HeifKind::Generic),
            ..Default::default()
        };
        let fit_edge = portrait.mpv_fit_side();
        assert_eq!(
            portrait.mpv_options(PhotoBackground::Light),
            vec![
                ("background-color", "#FFFFFF".into()),
                ("background", "color".into()),
                (
                    "vf",
                    format!(
                        "scale=w=-2:h={fit_edge},format=primaries=display-p3:gamma=srgb:rotate=90"
                    )
                ),
                ("gamut-mapping-mode", "clip".into()),
            ]
        );

        let mut h = Header {
            rotate_cw: 90,
            ..Default::default()
        };
        containers::add_mirror(&mut h, Mirror::Horizontal);
        assert_eq!((h.mirror, h.rotate_cw), (Some(Mirror::Horizontal), 270));
        containers::add_mirror(&mut h, Mirror::Vertical);
        assert_eq!((h.mirror, h.rotate_cw), (None, 270));

        // A source-space vertical flip preserves the P3 format tail.
        assert_eq!(
            portrait
                .vf_chain_with_transforms(0, false, true, true, MAX_SIDE)
                .as_deref(),
            Some("scale=w=-2:h=8192,vflip,format=primaries=display-p3:gamma=srgb:rotate=90")
        );
        let p3_png = Photo {
            colour: Some(Colour {
                primaries: "display-p3",
                gamma: Some("srgb"),
            }),
            size: Some((1200, 900)),
            ..Default::default()
        };
        assert_eq!(
            p3_png
                .vf_chain_with_transforms(0, true, false, false, MAX_SIDE)
                .as_deref(),
            Some("hflip,format=primaries=display-p3:gamma=srgb")
        );
    }

    #[test]
    fn cancelling_a_source_mirror_clears_the_decoder_matrix_but_keeps_rotation_and_colour() {
        for (orientation, horizontal, rotation) in
            [(2, true, 0), (4, false, 0), (5, false, 90), (7, false, 270)]
        {
            let mut photo = super::finish_header(
                Header {
                    exif_orientation: Some(orientation),
                    ..Header::default()
                },
                super::PhotoFormat::Jpeg,
            );
            photo.colour = Some(Colour {
                primaries: "display-p3",
                gamma: Some("srgb"),
            });
            for extra in [0, 90, 180, 270] {
                let chain = photo
                    .vf_chain_with_transforms(extra, horizontal, !horizontal, true, MAX_SIDE)
                    .unwrap();
                assert_eq!(
                    chain,
                    format!(
                        "lavfi=[sidedata=mode=delete:type=DISPLAYMATRIX],format=primaries=display-p3:gamma=srgb:rotate={}",
                        (rotation + extra) % 360
                    )
                );
            }
            // Toggling back must reinstate the source mirror.
            let source = if horizontal { "hflip," } else { "vflip," };
            assert!(photo.vf_chain(0).unwrap().starts_with(source));
        }
    }

    #[test]
    fn probe_and_exif_orientation_sniff_magic_bytes_even_with_missing_or_wrong_extension() {
        let dir = TestDir::new("photo-sniff");

        // JPEG with EXIF orientation=6 saved with `.bin` extension.
        let mut tiff_exif = Vec::new();
        tiff_exif.extend_from_slice(b"II*\0");
        tiff_exif.extend_from_slice(&8u32.to_le_bytes());
        tiff_exif.extend_from_slice(&1u16.to_le_bytes());
        tiff_exif.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff_exif.extend_from_slice(&3u16.to_le_bytes());
        tiff_exif.extend_from_slice(&1u32.to_le_bytes());
        tiff_exif.extend_from_slice(&6u16.to_le_bytes());
        tiff_exif.extend_from_slice(&0u16.to_le_bytes());
        tiff_exif.extend_from_slice(&0u32.to_le_bytes());

        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff_exif);
        let mut jpeg_bytes = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg_bytes.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        jpeg_bytes.extend_from_slice(&app1);
        jpeg_bytes.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        jpeg_bytes.extend_from_slice(&3000u16.to_be_bytes());
        jpeg_bytes.extend_from_slice(&4000u16.to_be_bytes());
        jpeg_bytes.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xFF, 0xDA]);

        let disguised = dir.join("extensionless_jpeg");
        std::fs::write(&disguised, &jpeg_bytes).unwrap();
        assert_eq!(exif_orientation(&disguised), 6);
        assert_eq!(probe(&disguised).display_rotation(), 90);
        assert_eq!(probe(&disguised).size, Some((4000, 3000)));
        assert_eq!(probe_bytes(&jpeg_bytes, None).size, Some((4000, 3000)));

        let tiff_file = dir.join("raw_tiff");
        std::fs::write(&tiff_file, &tiff_exif).unwrap();
        assert_eq!(exif_orientation(&tiff_file), 6);
        assert_eq!(
            probe(&tiff_file).vf_chain(0).as_deref(),
            Some("format=rotate=90")
        );

        // PNG with `eXIf` orientation=6 and JPEG with mirrored EXIF=2 / EXIF=5.
        let mut png_bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        png_bytes.extend_from_slice(&13u32.to_be_bytes());
        png_bytes.extend_from_slice(b"IHDR");
        png_bytes.extend_from_slice(&200u32.to_be_bytes());
        png_bytes.extend_from_slice(&100u32.to_be_bytes());
        png_bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        png_bytes.extend_from_slice(&(tiff_exif.len() as u32).to_be_bytes());
        png_bytes.extend_from_slice(b"eXIf");
        png_bytes.extend_from_slice(&tiff_exif);
        png_bytes.extend_from_slice(&[0, 0, 0, 0]);
        png_bytes.extend_from_slice(&0u32.to_be_bytes());
        png_bytes.extend_from_slice(b"IEND");
        png_bytes.extend_from_slice(&[0, 0, 0, 0]);

        let png_file = dir.join("oriented.png");
        std::fs::write(&png_file, &png_bytes).unwrap();
        assert_eq!(exif_orientation(&png_file), 6);
        let probed_png = probe(&png_file);
        assert_eq!(probed_png.display_rotation(), 90);
        assert_eq!(probed_png.vf_chain(0).as_deref(), Some("format=rotate=90"));

        // Mirrored JPEG EXIF 2 must override mjpegdec's 180-deg displaymatrix with hflip + rotate=0.
        let mut tiff_o2 = tiff_exif.clone();
        tiff_o2[18..20].copy_from_slice(&2u16.to_le_bytes());
        let mut app1_o2 = b"Exif\0\0".to_vec();
        app1_o2.extend_from_slice(&tiff_o2);
        let mut jpeg_o2 = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg_o2.extend_from_slice(&((app1_o2.len() + 2) as u16).to_be_bytes());
        jpeg_o2.extend_from_slice(&app1_o2);
        jpeg_o2.extend_from_slice(&[0xFF, 0xDA]);
        let probed_o2 = probe_bytes(&jpeg_o2, Some("jpg"));
        assert_eq!(probed_o2.display_rotation(), 0);
        assert_eq!(
            probed_o2.vf_chain(0).as_deref(),
            Some("hflip,format=rotate=0")
        );
        assert_eq!(probed_o2.normalized_orientation().to_exif_orientation(), 2);

        // Non-mirrored JPEG EXIF=6 (`rotate_cw == 0` for decoder displaymatrix) still reports
        // 90° CW `normalized_orientation` and swapped `display_dimensions`.
        let probed_jpeg_o6 = probe_bytes(&jpeg_bytes, None);
        assert_eq!(
            probed_jpeg_o6
                .normalized_orientation()
                .to_exif_orientation(),
            6
        );
        assert_eq!(probed_jpeg_o6.display_dimensions(0), Some((3000, 4000)));
        assert_eq!(probed_jpeg_o6.display_dimensions(90), Some((4000, 3000)));
        assert_eq!(probed_png.display_dimensions(0), Some((100, 200)));
        assert_eq!(Photo::default().display_dimensions(90), None);
    }
}
