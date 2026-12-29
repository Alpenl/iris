//! The worker only opens the explicitly selected file. Names from the
//! archive are labels, never combined with a local path or a network origin.
use super::{limits, session::Selection};
use crate::startup;
use image::{
    DynamicImage, ImageDecoder, Limits, RgbaImage,
    codecs::{jpeg::JpegDecoder, png::PngDecoder},
};
use iris_app::resources::{
    ReadError, ReadHandle, ReadPurpose, ReadSource, ResourceId, archive::Archive,
};
use iris_base::{
    fs_util::{FileStamp, open_regular_file},
    rt::CancelToken,
    text::{has_control_or_bidi, has_disallowed_multiline_char},
};
use std::{
    io::Cursor,
    path::{Component, Path},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

pub(super) struct Row {
    pub name: String,
    pub size: u64,
    pub packed: u64,
}

impl Row {
    pub fn eligible(&self) -> bool {
        limits::member(self.size, self.packed)
    }
}

pub(super) struct Directory {
    pub archive: Arc<Archive>,
    pub rows: Vec<Row>,
}

pub(super) enum Preview {
    Image(RgbaImage),
    Text(String),
}

pub(super) fn local(
    selected: &Path,
    profile: u64,
    owner: &CancelToken,
    expires: Instant,
) -> Result<Selection, ReadError> {
    if owner.is_cancelled() || Instant::now() >= expires {
        return Err(ReadError::Revoked);
    }
    if !selected.is_absolute() || selected.components().any(|c| c == Component::ParentDir) {
        return Err(ReadError::Denied);
    }
    let path = startup::resolve_local(selected).ok_or(ReadError::Denied)?;
    let file = open_regular_file(&path)
        .ok()
        .flatten()
        .ok_or(ReadError::Denied)?;
    let file = iris_base::fs_util::selected_file::SelectedFile::new(file)
        .map_err(|_| ReadError::Denied)?;
    let stamp = file.stamp();
    let (source, object) = stamp.object_id().ok_or(ReadError::Denied)?;
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let revision = NEXT
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| ReadError::LimitExceeded)?;
    let id = ResourceId {
        profile,
        account: 0,
        source,
        object,
        revision,
        representation: 1,
    };
    let source = ReadSource::from_file(id, file)?.no_store();
    FileStamp::verify(&path, Some(&stamp)).map_err(|_| ReadError::Changed)?;
    if owner.is_cancelled() || Instant::now() >= expires {
        return Err(ReadError::Revoked);
    }
    Ok(Selection {
        title: startup::file_title(&path),
        size: source.size(),
        source,
        expires,
    })
}

/// Capture the index once on the worker. Rendering and paging touch only
/// the bounded labels below, including for local descriptors.
pub(super) fn list(reader: ReadHandle) -> Result<Directory, ReadError> {
    if reader.purpose() != ReadPurpose::Open
        || reader.cacheable()
        || reader.range() != (0..reader.size())
    {
        return Err(ReadError::Denied);
    }
    let archive = Arc::new(Archive::open(reader)?);
    let entries = archive.entries()?;
    let mut rows = Vec::with_capacity(entries.len());
    for entry in entries {
        if has_control_or_bidi(&entry.name) || entry.name.contains(['\u{2028}', '\u{2029}']) {
            return Err(ReadError::InvalidResponse);
        }
        rows.push(Row {
            name: entry.name.clone(),
            size: entry.size,
            packed: entry.compressed_size,
        });
    }
    archive.check()?;
    Ok(Directory { archive, rows })
}

pub(super) fn preview(archive: &Archive, index: usize) -> Result<Option<Preview>, ReadError> {
    let entry = archive.entries()?.get(index).ok_or(ReadError::Denied)?;
    if !limits::member(entry.size, entry.compressed_size) {
        return Err(ReadError::LimitExceeded);
    }
    let bytes = archive.read(index, limits::BYTES)?;
    archive.check()?;
    let preview = decode(bytes, || archive.is_active());
    archive.check()?;
    Ok(preview)
}

fn bounds() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(limits::SIDE);
    limits.max_image_height = Some(limits::SIDE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    limits
}

fn picture(mut decoder: impl ImageDecoder, live: impl Fn() -> bool) -> Option<Preview> {
    let (width, height) = decoder.dimensions();
    if !limits::dimensions(width, height) || !live() {
        return None;
    }
    decoder.set_limits(bounds()).ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if !live() {
        return None;
    }
    image.apply_orientation(orientation);
    if image.width() > 1440 || image.height() > 1920 {
        image = image.thumbnail(1440, 1920);
    }
    let mut pixels = image.into_rgba8();
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    live().then_some(Preview::Image(pixels))
}

fn decode(bytes: Vec<u8>, live: impl Fn() -> bool) -> Option<Preview> {
    if bytes.len() > limits::BYTES || !live() {
        return None;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let decoder = PngDecoder::with_limits(Cursor::new(bytes), bounds()).ok()?;
        if decoder.is_apng().ok()? {
            return None;
        }
        return picture(decoder, live);
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return picture(JpegDecoder::new(Cursor::new(bytes)).ok()?, live);
    }
    if bytes.len() > limits::TEXT {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    (limits::text_shape(&text) && !has_disallowed_multiline_char(&text) && live())
        .then_some(Preview::Text(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{
        ExtendedColorType, ImageEncoder,
        codecs::{jpeg::JpegEncoder, png::PngEncoder},
    };

    #[test]
    fn preview_uses_inert_pixels_and_text_and_checks_withdrawal_during_decode() {
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&[1, 2, 3, 255], 1, 1, ExtendedColorType::Rgba8)
            .unwrap();
        let Some(Preview::Image(picture)) = decode(png.clone(), || true) else {
            panic!("PNG");
        };
        assert_eq!(picture.as_raw(), &[3, 2, 1, 255]);
        let calls = std::cell::Cell::new(0);
        assert!(
            decode(png, || {
                calls.set(calls.get() + 1);
                calls.get() < 3
            })
            .is_none()
        );
        let mut jpeg = Vec::new();
        JpegEncoder::new(&mut jpeg)
            .write_image(&[1, 2, 3], 1, 1, ExtendedColorType::Rgb8)
            .unwrap();
        assert!(matches!(decode(jpeg, || true), Some(Preview::Image(_))));
        let plain = "目录\n<image src='file:///never-read'>".to_owned();
        assert!(
            matches!(decode(plain.clone().into_bytes(), || true), Some(Preview::Text(text)) if text == plain)
        );
        for bad in ["\0", "\u{202e}abc", "abc\u{2067}"] {
            assert!(decode(bad.as_bytes().to_vec(), || true).is_none());
        }
    }
}
