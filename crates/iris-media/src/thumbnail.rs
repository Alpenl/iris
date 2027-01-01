//! Bounded local still previews. This module is a child of worker::still so
//! it can share the native decoders and EXIF transform without exposing them.
use super::{MAX_INPUT, Pixels, bmp, jpeg, png, webp};
use crate::{Error, Frame};
use iris_base::{
    fs_util::{FileStamp, open_regular_file, read_file_bounded},
    rt::CancelToken,
};
use std::{
    ffi::OsStr,
    fs::File,
    io::{Read, Seek},
    path::Path,
};

#[path = "thumbnail/raster.rs"]
mod raster;
pub(in crate::worker) use raster::resample;

/// GPUI-compatible pixels with the identity of the source file. Ordinary
/// gallery tiles are at most 160 pixels on the long edge.
pub struct Thumbnail {
    pub revision: FileStamp,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

type Decoder = fn(&[u8], &CancelToken) -> Result<Option<Pixels>, Error>;

/// Canonical suffix for a local still that can be decoded as its own image.
/// Embedded previews and animation posters are never original stills.
pub fn still_extension(ext: &OsStr) -> Option<&'static str> {
    [
        "png", "jpg", "jpeg", "jpe", "jfif", "webp", "tif", "tiff", "bmp",
    ]
    .into_iter()
    .find(|kind| ext.eq_ignore_ascii_case(kind))
}

/// Use the same signatures for playback and thumbnails. Animated images
/// remain with the clocked backend, never decode a movie for a preview.
pub(super) fn decoder(header: &[u8]) -> Option<Decoder> {
    match header {
        [137, 80, 78, 71, 13, 10, 26, 10, ..] => Some(png),
        [255, 216, 255, ..] => Some(jpeg),
        [b'B', b'M', ..] => Some(bmp::decode),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some(webp),
        _ => None,
    }
}

fn checkpoint(stop: &CancelToken) -> Result<(), Error> {
    (!stop.is_cancelled()).then_some(()).ok_or(Error::Closed)
}

fn verify(path: &Path, revision: FileStamp, stop: &CancelToken) -> Result<(), Error> {
    checkpoint(stop)?;
    FileStamp::verify(path, Some(&revision)).map_err(|_| Error::Open)
}

fn finish_bgra(
    mut pixels: Pixels,
    reduce: bool,
    stop: &CancelToken,
) -> Result<(u32, u32, Vec<u8>), Error> {
    if reduce {
        let Some((size, raw)) = raster::reduce(pixels.size, pixels.raw, || stop.is_cancelled())
        else {
            checkpoint(stop)?;
            return Err(Error::Open);
        };
        pixels.size = size;
        pixels.raw = raw;
    }
    match pixels.into_frame(stop)? {
        Frame::Bgra {
            width,
            height,
            bgra,
        } => Ok((width, height, bgra)),
        #[cfg(target_os = "macos")]
        Frame::Surface(_) => Err(Error::Render),
    }
}

/// One signature probe and one bounded snapshot for the native decoder.
pub(super) fn read_pixels(
    file: &mut File,
    revision: FileStamp,
    stop: &CancelToken,
    grant: Option<&Path>,
) -> Result<Option<Pixels>, Error> {
    checkpoint(stop)?;
    let mut header = [0; 12];
    let count = revision.len().min(header.len() as u64) as usize;
    file.read_exact(&mut header[..count])
        .map_err(|_| Error::Open)?;
    let header = &header[..count];
    let decode = if grant.is_some_and(super::dng::accepts) {
        super::tiff::signature(header).then_some(super::dng::tile as Decoder)
    } else if grant.is_some_and(super::tiff::accepts) {
        super::tiff::signature(header).then_some(super::tiff::decode as Decoder)
    } else {
        decoder(header)
    };
    let Some(decode) = decode else {
        return Ok(None);
    };
    file.rewind().map_err(|_| Error::Open)?;
    checkpoint(stop)?;
    let bytes = read_file_bounded(file, MAX_INPUT).map_err(|err| match err.kind() {
        std::io::ErrorKind::InvalidData | std::io::ErrorKind::OutOfMemory => Error::ImageLimit,
        _ => Error::Open,
    })?;
    if let Some(path) = grant {
        verify(path, revision, stop)?;
    }
    checkpoint(stop)?;
    let pixels = decode(&bytes, stop)?;
    drop(bytes);
    checkpoint(stop)?;
    Ok(pixels)
}

/// Called only on a worker for an already granted local still. A cache hit
/// returns Ok(None) after validating the open object's identity and revision.
pub fn load(
    path: &Path,
    previous: Option<FileStamp>,
    stop: &CancelToken,
) -> Result<Option<Thumbnail>, Error> {
    read(path, None, previous, stop, true)
}

/// Load only the file observed by the committed directory scan.
pub fn load_indexed(
    path: &Path,
    observed: FileStamp,
    previous: Option<FileStamp>,
    stop: &CancelToken,
) -> Result<Option<Thumbnail>, Error> {
    read(path, Some(observed), previous, stop, true)
}

/// Explicit reference image for a comparison. Never use for list rows.
pub fn reference(path: &Path, stop: &CancelToken) -> Result<Thumbnail, Error> {
    read(path, None, None, stop, false)?.ok_or(Error::Open)
}

/// Decode and downscale already-bounded in-memory still image bytes to a 160px BGRA thumbnail.
pub fn decode_bytes(bytes: &[u8], stop: &CancelToken) -> Result<(u32, u32, Vec<u8>), Error> {
    checkpoint(stop)?;
    if bytes.is_empty() {
        return Err(Error::Open);
    }
    if bytes.len() > MAX_INPUT {
        return Err(Error::ImageLimit);
    }
    if super::is_jxl_signature(bytes) {
        return Err(Error::ImageUnsupported);
    }
    let decode: Decoder = decoder(bytes)
        .or_else(|| super::tiff::signature(bytes).then_some(super::tiff::decode))
        .ok_or(Error::Open)?;
    let pixels = decode(bytes, stop)?.ok_or(Error::Open)?;
    finish_bgra(pixels, true, stop)
}

fn read(
    path: &Path,
    observed: Option<FileStamp>,
    previous: Option<FileStamp>,
    stop: &CancelToken,
    reduce: bool,
) -> Result<Option<Thumbnail>, Error> {
    checkpoint(stop)?;
    if !path.is_absolute() {
        return Err(Error::Open);
    }
    if super::is_unsupported_image_extension(path) {
        return Err(Error::ImageUnsupported);
    }
    if !(path.extension().and_then(still_extension).is_some()
        || (reduce && super::dng::accepts(path)))
    {
        return Err(Error::Open);
    }
    let mut file = open_regular_file(path)
        .map_err(|_| Error::Open)?
        .ok_or(Error::Open)?;
    let meta = file.metadata().map_err(|_| Error::Open)?;
    let revision = FileStamp::from_file(&file, &meta).map_err(|_| Error::Open)?;
    if observed.is_some_and(|grant| grant != revision) {
        return Err(Error::Open);
    }
    if revision.len() > MAX_INPUT as u64 {
        return Err(Error::ImageLimit);
    }
    if previous == Some(revision) {
        verify(path, revision, stop)?;
        return Ok(None);
    }
    let pixels = read_pixels(&mut file, revision, stop, Some(path))?.ok_or(Error::Open)?;
    let (width, height, bgra) = finish_bgra(pixels, reduce, stop)?;
    verify(path, revision, stop)?;
    Ok(Some(Thumbnail {
        revision,
        width,
        height,
        bgra,
    }))
}

#[cfg(test)]
#[path = "thumbnail/tests.rs"]
mod tests;
