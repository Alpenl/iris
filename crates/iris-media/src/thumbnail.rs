//! Bounded previews from the same immutable image as the viewer.
use super::{Image, MAX_INPUT, Pixels, Purpose, animation, bmp, jpeg, png, webp};
use crate::{Error, Frame};
use iris_base::{
    fs_util::{FileStamp, open_stamped_file},
    rt::CancelToken,
};
use std::{ffi::OsStr, io::Cursor, path::Path};

#[path = "thumbnail/raster.rs"]
mod raster;
pub(in crate::worker) use raster::resample;
pub(super) use raster::{sample_rgba_rows, tile_size};

/// GPUI-compatible pixels with the identity of the source file. Ordinary
/// gallery tiles are at most 160 pixels on the long edge.
pub struct Thumbnail {
    pub revision: FileStamp,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

type Decoder = fn(&[u8], Purpose, &CancelToken) -> Result<Option<Pixels>, Error>;

/// Canonical suffix for a local still that can be decoded as its own image.
/// Embedded previews and animation posters are never original stills.
pub fn still_extension(ext: &OsStr) -> Option<&'static str> {
    [
        "png", "jpg", "jpeg", "jpe", "jfif", "webp", "tif", "tiff", "bmp", "jxl",
    ]
    .into_iter()
    .find(|kind| ext.eq_ignore_ascii_case(kind))
}

/// The animation probe claims GIF, APNG and animated WebP before these
/// single-image decoders run. Never hand a movie to a preview decoder.
pub(super) fn decoder(header: &[u8]) -> Option<Decoder> {
    match header {
        [137, 80, 78, 71, 13, 10, 26, 10, ..] => Some(|data, _, stop| png(data, stop)),
        [255, 216, 255, ..] => Some(|data, _, stop| jpeg(data, stop)),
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
        ] => Some(|data, _, stop| webp(data, stop)),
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

pub(super) fn tile_pixels(mut pixels: Pixels, stop: &CancelToken) -> Result<Pixels, Error> {
    let Some((size, raw)) = raster::reduce(pixels.size, pixels.raw, || stop.is_cancelled()) else {
        checkpoint(stop)?;
        return Err(Error::Open);
    };
    pixels.size = size;
    pixels.raw = raw;
    Ok(pixels)
}

fn finish_bgra(
    pixels: Pixels,
    reduce: bool,
    stop: &CancelToken,
) -> Result<(u32, u32, Vec<u8>), Error> {
    let pixels = if reduce {
        tile_pixels(pixels, stop)?
    } else {
        pixels
    };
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

fn animation_tile(
    plan: animation::Plan,
    bytes: &[u8],
    stop: &CancelToken,
) -> Result<(u32, u32, Vec<u8>), Error> {
    // The compositor has already applied orientation and channel order.
    // The area sampler weights the first three channels by straight alpha.
    let (size, bgra) = match plan.first_frame(bytes, stop)? {
        Frame::Bgra {
            width,
            height,
            bgra,
        } => ((width, height), bgra),
        #[cfg(target_os = "macos")]
        Frame::Surface(_) => return Err(Error::Render),
    };
    let Some(((width, height), bgra)) = raster::reduce(size, bgra, || stop.is_cancelled()) else {
        checkpoint(stop)?;
        return Err(Error::Open);
    };
    checkpoint(stop)?;
    Ok((width, height, bgra))
}

/// Called only on a worker for an already granted local still. A cache hit
/// returns Ok(None) after validating the open object's identity and revision.
pub fn load(
    path: &Path,
    previous: Option<FileStamp>,
    stop: &CancelToken,
) -> Result<Option<Thumbnail>, Error> {
    read(path, None, previous, stop, Purpose::Tile)
}

/// Load only the file observed by the committed directory scan.
pub fn load_indexed(
    path: &Path,
    observed: FileStamp,
    previous: Option<FileStamp>,
    stop: &CancelToken,
) -> Result<Option<Thumbnail>, Error> {
    read(path, Some(observed), previous, stop, Purpose::Tile)
}

/// Explicit reference image for a comparison. Never use for list rows.
pub fn reference(path: &Path, stop: &CancelToken) -> Result<Thumbnail, Error> {
    read(path, None, None, stop, Purpose::Reference)?.ok_or(Error::Open)
}

/// Decode and downscale a bounded in-memory image to a 160px BGRA thumbnail.
pub fn decode_bytes(bytes: &[u8], stop: &CancelToken) -> Result<(u32, u32, Vec<u8>), Error> {
    checkpoint(stop)?;
    if bytes.is_empty() {
        return Err(Error::Open);
    }
    if bytes.len() > MAX_INPUT {
        return Err(Error::ImageLimit);
    }
    if super::jxl::signature(bytes) {
        return finish_bgra(super::jxl::decode(bytes, Purpose::Tile, stop)?, true, stop);
    }
    if let Some(plan) = animation::probe(
        bytes,
        &mut Cursor::new(bytes),
        bytes.len() as u64,
        Purpose::Tile,
        stop,
    )? {
        return animation_tile(plan, bytes, stop);
    }
    let _workspace = bmp::workspace(bytes, bytes.len() as u64, Purpose::Tile)?;
    let pixels = if super::tiff::signature(bytes) {
        super::tiff::decode(bytes, stop)?
    } else {
        decoder(bytes).ok_or(Error::Open)?(bytes, Purpose::Tile, stop)?
    }
    .ok_or(Error::Open)?;
    finish_bgra(pixels, true, stop)
}

fn read(
    path: &Path,
    observed: Option<FileStamp>,
    previous: Option<FileStamp>,
    stop: &CancelToken,
    purpose: Purpose,
) -> Result<Option<Thumbnail>, Error> {
    checkpoint(stop)?;
    if !path.is_absolute() {
        return Err(Error::Open);
    }
    if super::is_unsupported_image_extension(path) {
        return Err(Error::ImageUnsupported);
    }
    if !super::native_image(path)
        || (purpose == Purpose::Reference && path.extension().and_then(still_extension).is_none())
    {
        return Err(Error::Open);
    }
    let (file, revision) = open_stamped_file(path)
        .map_err(|_| Error::Open)?
        .ok_or(Error::Open)?;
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
    let still = super::read_image(path, file, revision, purpose, stop)?.ok_or(Error::Open)?;
    let (width, height, bgra) = match still.image {
        Image::Single(pixels) => finish_bgra(pixels, purpose == Purpose::Tile, stop)?,
        Image::Sequence(plan, bytes) => animation_tile(plan, &bytes, stop)?,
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
