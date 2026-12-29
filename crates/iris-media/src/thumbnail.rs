//! Bounded local still previews. This module is a child of worker::still so
//! it can share the native decoders and EXIF transform without exposing them.
use super::{MAX_INPUT, Pixels, jpeg, png, webp};
use crate::{Error, Frame};
use iris_base::{
    fs_util::{FileStamp, open_regular_file, read_file_bounded},
    rt::CancelToken,
};
use std::{
    io::{Read, Seek},
    path::Path,
};

#[path = "thumbnail/raster.rs"]
mod raster;

/// GPUI-compatible pixels with the identity of the source file. Ordinary
/// gallery tiles are at most 160 pixels on the long edge.
pub struct Thumbnail {
    pub revision: FileStamp,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

type Decoder = fn(&[u8]) -> Result<Option<Pixels>, Error>;

/// Use the same signatures for playback and thumbnails. Animated images
/// remain with the clocked backend, never decode a movie for a preview.
pub(super) fn decoder(header: &[u8]) -> Option<Decoder> {
    match header {
        [137, 80, 78, 71, 13, 10, 26, 10, ..] => Some(png),
        [255, 216, 255, ..] => Some(jpeg),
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
    if stop.is_cancelled() {
        Err(Error::Closed)
    } else {
        Ok(())
    }
}

fn verify(path: &Path, revision: FileStamp, stop: &CancelToken) -> Result<(), Error> {
    checkpoint(stop)?;
    FileStamp::verify(path, Some(&revision)).map_err(|_| Error::Open)
}

/// Called only on a worker for an already granted local still. A cache hit
/// returns Ok(None) after validating the open object's identity and revision.
/// Unsupported, changed and oversized inputs never fall back to another codec.
pub fn load(
    path: &Path,
    previous: Option<FileStamp>,
    stop: &CancelToken,
) -> Result<Option<Thumbnail>, Error> {
    read(path, previous, stop, true)
}

/// Explicit reference image for a comparison. This keeps the oriented
/// original within the playback decoder's limits. Never use for list rows.
pub fn reference(path: &Path, stop: &CancelToken) -> Result<Thumbnail, Error> {
    read(path, None, stop, false)?.ok_or(Error::Open)
}

fn read(
    path: &Path,
    previous: Option<FileStamp>,
    stop: &CancelToken,
    reduce: bool,
) -> Result<Option<Thumbnail>, Error> {
    checkpoint(stop)?;
    if !path.is_absolute()
        || !path.extension().is_some_and(|ext| {
            ["png", "jpg", "jpeg", "jpe", "jfif", "webp"]
                .iter()
                .any(|kind| ext.eq_ignore_ascii_case(kind))
        })
    {
        return Err(Error::Open);
    }
    let mut file = open_regular_file(path)
        .map_err(|_| Error::Open)?
        .ok_or(Error::Open)?;
    let meta = file.metadata().map_err(|_| Error::Open)?;
    let revision = FileStamp::from_file(&file, &meta).map_err(|_| Error::Open)?;
    if revision.len() > MAX_INPUT as u64 {
        return Err(Error::ImageLimit);
    }
    if previous == Some(revision) {
        verify(path, revision, stop)?;
        return Ok(None);
    }
    let mut header = [0; 12];
    file.read_exact(&mut header).map_err(|_| Error::Open)?;
    let decode = decoder(&header).ok_or(Error::Open)?;
    file.rewind().map_err(|_| Error::Open)?;
    checkpoint(stop)?;
    let bytes = read_file_bounded(&file, MAX_INPUT).map_err(|err| match err.kind() {
        std::io::ErrorKind::InvalidData | std::io::ErrorKind::OutOfMemory => Error::ImageLimit,
        _ => Error::Open,
    })?;
    verify(path, revision, stop)?;
    let mut pixels = decode(&bytes)?.ok_or(Error::Open)?;
    drop(bytes);

    // Reduce raw channels first. Converting the full source to a second
    // full-resolution BGRA allocation is unnecessary for a 160-pixel tile.
    if reduce {
        let Some((size, raw)) = raster::reduce(pixels.size, pixels.raw, || stop.is_cancelled())
        else {
            checkpoint(stop)?;
            return Err(Error::Open);
        };
        pixels.size = size;
        pixels.raw = raw;
    }
    let (width, height, bgra) = match pixels.into_frame(stop)? {
        Frame::Bgra {
            width,
            height,
            bgra,
        } => (width, height, bgra),
        #[cfg(target_os = "macos")]
        Frame::Surface(_) => return Err(Error::Render),
    };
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
