//! Decode one local still on the existing media worker. A recognized image
//! that fails validation must not be retried through an unbounded decoder.
use crate::{Error, Frame, Shared, Update};
use iris_base::{
    fs_util::{FileStamp, read_file_bounded},
    rt::CancelToken,
};
use iris_core::{AudioLevels, LoadId, State};
use std::{
    fs::File,
    io::{Cursor, Read, Seek},
    path::Path,
    sync::atomic::Ordering,
    thread,
};

mod orientation;

// Independent bounds on the file snapshot, decoded pixels and each GPU tile.
// Image codecs can also own scratch space. These are not a process RSS limit.
const MAX_INPUT: usize = 64 * 1024 * 1024;
const MAX_PIXELS: usize = 16 * 1024 * 1024;
const MAX_EDGE: u32 = 8192;
const MAX_METADATA: usize = 8 * 1024 * 1024;

pub(super) struct Still {
    frame: Frame,
    revision: FileStamp,
}

impl Still {
    pub(super) fn present(
        self,
        id: LoadId,
        path: &Path,
        levels: AudioLevels,
        shared: &Shared,
        notify: &impl Fn(),
    ) -> Result<(), Error> {
        while !shared.stop.is_cancelled() && !shared.visible.load(Ordering::Relaxed) {
            thread::park();
        }
        if shared.stop.is_cancelled() {
            return Ok(());
        }
        if FileStamp::follow(path).ok() != Some(self.revision) {
            return Err(Error::Open);
        }
        shared.publish(Ok(Update {
            output: Default::default(),
            subtitles: Default::default(),
            id,
            state: State {
                still_image: true,
                paused: true,
                volume: levels.volume,
                muted: levels.muted,
                volume_boost: levels.volume_boost,
                ..State::default()
            },
            video: None,
            frame: Some(self.frame),
            receipts: Vec::new(),
        }));
        notify();
        // The window owns the only copy. Keep its notifier connected for
        // the life of this session, without a clock or periodic wakeups.
        while !shared.stop.is_cancelled() {
            thread::park();
        }
        Ok(())
    }
}

pub(super) fn load(path: &Path, stop: &CancelToken) -> Result<Option<Still>, Error> {
    // A bare MJPEG stream also begins with SOI. Leave movie containers and
    // explicit motion formats with the existing clocked backend.
    if let Some(ext) = path.extension()
        && !["png", "jpg", "jpeg", "jpe", "jfif", "webp"]
            .iter()
            .any(|kind| ext.eq_ignore_ascii_case(kind))
    {
        return Ok(None);
    }

    let mut file = File::open(path).map_err(|_| Error::Open)?;
    let meta = file.metadata().map_err(|_| Error::Open)?;
    let revision = FileStamp::from_file(&file, &meta).map_err(|_| Error::Open)?;
    let mut header = [0; 12];
    let count = revision.len().min(header.len() as u64) as usize;
    file.read_exact(&mut header[..count])
        .map_err(|_| Error::Open)?;
    let decode = match &header {
        [137, 80, 78, 71, 13, 10, 26, 10, ..] => png,
        [255, 216, 255, ..] => jpeg,
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P'] => webp,
        _ => return Ok(None),
    };
    file.rewind().map_err(|_| Error::Open)?;
    let bytes = read_file_bounded(&file, MAX_INPUT).map_err(|e| match e.kind() {
        std::io::ErrorKind::InvalidData | std::io::ErrorKind::OutOfMemory => Error::ImageLimit,
        _ => Error::Open,
    })?;
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    let Some(pixels) = decode(&bytes)? else {
        return Ok(None);
    };
    drop(bytes);
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    let frame = pixels.into_frame(stop)?;
    Ok(Some(Still { frame, revision }))
}

struct Pixels {
    size: (u32, u32),
    orientation: u8,
    raw: Vec<u8>,
}

fn pixel_count((w, h): (u32, u32)) -> Result<usize, Error> {
    if w == 0 || h == 0 {
        return Err(Error::Open);
    }
    if w > MAX_EDGE || h > MAX_EDGE || u64::from(w) * u64::from(h) > MAX_PIXELS as u64 {
        return Err(Error::ImageLimit);
    }
    Ok(w as usize * h as usize)
}

fn buffer(length: usize) -> Result<Vec<u8>, Error> {
    if length > MAX_PIXELS * 4 {
        return Err(Error::ImageLimit);
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| Error::ImageLimit)?;
    bytes.resize(length, 0);
    Ok(bytes)
}

fn png(data: &[u8]) -> Result<Option<Pixels>, Error> {
    let error = |e| match e {
        png::DecodingError::LimitsExceeded => Error::ImageLimit,
        _ => Error::Open,
    };
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(data),
        png::Limits {
            bytes: MAX_METADATA,
        },
    );
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let header = decoder.read_header_info().map_err(error)?;
    let size = (header.width, header.height);
    pixel_count(size)?;
    let mut reader = decoder.read_info().map_err(error)?;
    if reader.info().animation_control.is_some() {
        return Ok(None);
    }
    let mut raw = buffer(reader.output_buffer_size().ok_or(Error::ImageLimit)?)?;
    let info = reader.next_frame(&mut raw).map_err(error)?;
    reader.finish().map_err(error)?;
    if (info.width, info.height) != size || info.bit_depth != png::BitDepth::Eight {
        return Err(Error::Open);
    }
    let orientation = orientation::read(reader.info().exif_metadata.as_deref());
    Ok(Some(Pixels {
        size,
        orientation,
        raw,
    }))
}

fn jpeg(data: &[u8]) -> Result<Option<Pixels>, Error> {
    use zune_jpeg::zune_core::{
        bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions,
    };
    // Concatenated JPEG frames are a movie, not a static cover.
    if data.windows(4).any(|pair| pair == b"\xff\xd9\xff\xd8") {
        return Ok(None);
    }
    if !data.ends_with(b"\xff\xd9") {
        return Err(Error::Open);
    }
    let options = DecoderOptions::default()
        .set_strict_mode(true)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options);
    decoder.decode_headers().map_err(|_| Error::Open)?;
    let (w, h) = decoder.dimensions().ok_or(Error::Open)?;
    let size = (w as u32, h as u32);
    let mut raw = buffer(pixel_count(size)? * 3)?;
    if decoder.output_colorspace() != Some(ColorSpace::RGB) {
        return Err(Error::Open);
    }
    let orientation = orientation::read(decoder.exif().map(Vec::as_slice));
    decoder.decode_into(&mut raw).map_err(|_| Error::Open)?;
    Ok(Some(Pixels {
        size,
        orientation,
        raw,
    }))
}

fn webp(data: &[u8]) -> Result<Option<Pixels>, Error> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(data)).map_err(|_| Error::Open)?;
    if decoder.is_animated() || decoder.num_frames() > 0 {
        return Ok(None);
    }
    let size = decoder.dimensions();
    pixel_count(size)?;
    validate_webp(data, size)?;
    decoder.set_memory_limit(MAX_METADATA);
    let metadata = decoder.exif_metadata().map_err(|e| match e {
        image_webp::DecodingError::MemoryLimitExceeded => Error::ImageLimit,
        _ => Error::Open,
    })?;
    let orientation = orientation::read(metadata.as_deref());
    let mut raw = buffer(decoder.output_buffer_size().ok_or(Error::ImageLimit)?)?;
    decoder.read_image(&mut raw).map_err(|_| Error::Open)?;
    Ok(Some(Pixels {
        size,
        orientation,
        raw,
    }))
}

// image-webp 0.2 validates VP8 against VP8X after allocating YUV planes.
// Check the actual coded dimensions first, including even-byte RIFF padding.
fn validate_webp(data: &[u8], canvas: (u32, u32)) -> Result<(), Error> {
    let (header, mut chunks) = data.split_first_chunk::<12>().ok_or(Error::Open)?;
    let len = u32::from_le_bytes(header[4..8].try_into().map_err(|_| Error::Open)?) as usize;
    if len != data.len() - 8 {
        return Err(Error::Open);
    }
    while !chunks.is_empty() {
        let (header, rest) = chunks.split_first_chunk::<8>().ok_or(Error::Open)?;
        let len = u32::from_le_bytes(header[4..].try_into().map_err(|_| Error::Open)?) as usize;
        let (payload, next) = rest.split_at_checked(len).ok_or(Error::Open)?;
        chunks = next.get(len % 2..).ok_or(Error::Open)?;
        if &header[..4] == b"VP8 " {
            let &[a, b, c, d] = payload
                .get(6..10)
                .and_then(|p| p.first_chunk())
                .ok_or(Error::Open)?;
            let edge = |x, y| u32::from(u16::from_le_bytes([x, y]) & 0x3fff);
            let size = (edge(a, b), edge(c, d));
            pixel_count(size)?;
            if size != canvas {
                return Err(Error::Open);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
