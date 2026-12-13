//! Local-only previews. Verify input and display dimensions independently.
//! Never ask a general TIFF decoder to interpret a raw camera sensor as RGB.

mod jxl;
mod raw;

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::RenderImage;
use image::{DynamicImage, RgbaImage};
use iris_core::geometry::OrientationTransform;
use iris_core::photo::{FileVersion, icc::classify_icc, transfer::LocalPhoto};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};

use super::{PhotoCharge, PhotoPixels};

#[derive(Clone, Copy, Debug)]
pub(crate) struct PreviewInfo {
    pub(crate) stored: (u32, u32),
    pub(crate) orientation: u16,
    pub(super) embedded: bool,
}

impl PreviewInfo {
    pub(super) fn display(self) -> (u32, u32) {
        OrientationTransform::from_exif_orientation(self.orientation)
            .transformed_dimensions(self.stored.0, self.stored.1)
    }
}

pub(crate) fn decode_preview(
    path: &Path,
    version: &FileVersion,
    cancelled: &AtomicBool,
) -> Option<Arc<PhotoPixels>> {
    let (image, info) = decode(path, version, cancelled)?;
    super::photo::preview_from_rgba(image, info)
}

pub(super) fn thumbnail(path: &Path, max_dim: u32) -> Option<Arc<RenderImage>> {
    let version = FileVersion::read(path)?;
    let (mut image, _) = decode(path, &version, &AtomicBool::new(false))?;
    let _memory = PhotoCharge::workspace(image.len() as u64 + 4 * u64::from(max_dim).pow(2))?;
    // Average premultiplied samples to avoid colour bleed from hidden pixels.
    super::photo::premultiply_bgra(&mut image);
    if image.width().max(image.height()) > max_dim {
        image = DynamicImage::ImageRgba8(image)
            .thumbnail(max_dim, max_dim)
            .into_rgba8();
    }
    for px in image.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        if (1..255).contains(&a) {
            for channel in &mut px[..3] {
                *channel = ((u32::from(*channel) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(image)])))
}

fn decode(
    path: &Path,
    version: &FileVersion,
    cancelled: &AtomicBool,
) -> Option<(RgbaImage, PreviewInfo)> {
    let local = LocalPhoto::capture(path.to_owned(), Some(version)).ok()?;
    let mut file = local.open().ok()?;
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let result = if ext == "jxl" {
        jxl::decode(&mut file, cancelled)?
    } else {
        let sensor = raw::inspect(&mut file, &ext)?;
        decode_raw(&mut file, &sensor, cancelled)?
    };
    (version.matches_file(&file)
        && !cancelled.load(Ordering::Acquire)
        && FileVersion::read(path)? == *version)
        .then_some(result)
}

fn decode_raw(
    file: &mut File,
    sensor: &raw::Raw,
    cancelled: &AtomicBool,
) -> Option<(RgbaImage, PreviewInfo)> {
    let info = PreviewInfo {
        stored: sensor.size,
        orientation: sensor.orientation,
        embedded: false,
    };
    #[cfg(target_os = "macos")]
    if sensor.direct
        && let Some(image) = demosaic(file, info, cancelled)
    {
        return Some((image, info));
    }
    let jpeg = sensor.jpeg?;
    let _input = PhotoCharge::workspace(2 * u64::from(jpeg.bytes) + (1 << 20))?;
    file.seek(SeekFrom::Start(jpeg.offset.into())).ok()?;
    let mut data = vec![0; jpeg.bytes as usize];
    read_chunks(file, &mut data, cancelled)?;
    let image = embedded_jpeg(&data, jpeg.declared, info)?;
    Some((
        image,
        PreviewInfo {
            embedded: true,
            ..info
        },
    ))
}

fn read_chunks(file: &mut File, data: &mut [u8], cancelled: &AtomicBool) -> Option<()> {
    for chunk in data.chunks_mut(128 << 10) {
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        file.read_exact(chunk).ok()?;
    }
    Some(())
}

/// Limit full ImageIO demosaicing to verified small Bayer strips. Recheck
/// the actual bytes passed to ImageIO, never reopen a mutable file path.
#[cfg(target_os = "macos")]
fn demosaic(file: &mut File, info: PreviewInfo, cancelled: &AtomicBool) -> Option<RgbaImage> {
    let len = file.metadata().ok()?.len();
    if len > 32 << 20 {
        return None;
    }
    let area = u64::from(info.stored.0) * u64::from(info.stored.1);
    let _memory = PhotoCharge::workspace(len + area * 16)?;
    file.rewind().ok()?;
    let mut bytes = vec![0; len as usize];
    read_chunks(file, &mut bytes, cancelled)?;
    let check = raw::inspect(std::io::Cursor::new(&bytes), "dng")?;
    if !check.direct || check.size != info.stored || check.orientation != info.orientation {
        return None;
    }
    let image = super::macos::photo_transfer::decode_rgba(&bytes)?.into_rgba8();
    (image.dimensions() == info.display()).then_some(image)
}

fn embedded_jpeg(
    bytes: &[u8],
    declared: Option<(u32, u32)>,
    sensor: PreviewInfo,
) -> Option<RgbaImage> {
    if !bytes.starts_with(b"\xff\xd8\xff") || !bytes.ends_with(b"\xff\xd9") {
        return None;
    }
    let options = DecoderOptions::default()
        .set_max_width(8192)
        .set_max_height(8192)
        .set_strict_mode(true)
        .jpeg_set_max_scans(32)
        .jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().ok()?;
    let header = decoder.info()?;
    let (w, h) = (u32::from(header.width), u32::from(header.height));
    let (sw, sh) = sensor.stored;
    // Small optical black borders on a sensor can change the aspect ratio
    // slightly. Do not stretch an unrelated or differently oriented thumbnail.
    if w == 0
        || h == 0
        || w > sw
        || h > sh
        || w * h > 12 << 20
        || declared.is_some_and(|size| size != (w, h))
        || (w * sh).abs_diff(h * sw) > (h * sw) / 32
        || !matches!(
            decoder.input_colorspace()?,
            ColorSpace::RGB | ColorSpace::YCbCr
        )
        || decoder.output_colorspace()? != ColorSpace::RGBA
        || decoder.icc_profile().is_some_and(|icc| {
            classify_icc(&icc).is_none_or(|c| c.primaries != "bt.709" || c.gamma != Some("srgb"))
        })
    {
        return None;
    }
    let _memory = PhotoCharge::workspace(u64::from(w) * u64::from(h) * 14)?;
    let mut rgba = RgbaImage::new(w, h);
    decoder.decode_into(&mut rgba).ok()?;
    Some(
        super::apply_exif_orientation(DynamicImage::ImageRgba8(rgba), sensor.orientation)
            .into_rgba8(),
    )
}

#[cfg(test)]
mod tests;
