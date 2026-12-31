//! Decode one local picture on the existing media worker. A recognized image
//! that fails validation must not be retried through an unbounded decoder.
use crate::{Error, Frame, Shared, Update, geometry::Transform};
use iris_base::{
    fs_util::{FileStamp, read_file_bounded},
    rt::CancelToken,
};
use iris_core::{Action, AudioLevels, Command, LoadId, Receipt, State, VideoAction};
use std::{
    fs::File,
    io::{Cursor, Read, Seek},
    path::Path,
    sync::{atomic::Ordering, mpsc::Receiver},
    thread,
};

mod animation;
mod dng;
mod icc;
mod orientation;
#[path = "../thumbnail.rs"]
pub mod thumbnail;
mod tiff;

// Recognized still formats whose bounded local decoder is intentionally not
// shipped. Fail closed instead of falling through to unbounded libmpv.
const UNSUPPORTED_IMAGE_EXTENSIONS: &[&str] =
    &["jxl", "cr2", "nef", "arw", "avif", "heic", "heif", "bmp"];

pub(super) fn is_unsupported_image_extension(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        UNSUPPORTED_IMAGE_EXTENSIONS
            .iter()
            .any(|kind| ext.eq_ignore_ascii_case(kind))
    })
}

pub(super) fn is_jxl_signature(header: &[u8]) -> bool {
    header.starts_with(b"\xff\x0a") || header.starts_with(b"\x00\x00\x00\x0cJXL \x0d\x0a\x87\x0a")
}

// Independent bounds on the file snapshot and on one decoded source image.
// Image codecs can also own scratch space. These are not a process RSS limit.
const MAX_INPUT: usize = 256 * 1024 * 1024;
const MAX_PIXELS: usize = 256 * 1024 * 1024;
const MAX_EDGE: u32 = 65_535;
// A source beyond these is area-sampled down before it is shown, because the
// window keeps several copies and one GPU texture has a limited edge.
const SHOWN_PIXELS: usize = 32 * 1024 * 1024;
const SHOWN_EDGE: u32 = 8192;
const MAX_METADATA: usize = 8 * 1024 * 1024;

pub(super) struct Still {
    image: Image,
    full_size: Option<(u32, u32)>,
    embedded_sensor: Option<(u32, u32)>,
    revision: FileStamp,
}

enum Image {
    Single(Frame),
    Sequence(animation::Plan, Vec<u8>),
}

struct Viewer<'a> {
    full_size: Option<(u32, u32)>,
    embedded_sensor: Option<(u32, u32)>,
    id: LoadId,
    revision: FileStamp,
    shared: &'a Shared,
    notify: &'a dyn Fn(),
    state: State,
    transform: Transform,
}

fn clone_frame(frame: &Frame) -> Option<Frame> {
    match frame {
        Frame::Bgra {
            width,
            height,
            bgra,
        } => {
            let mut copy = Vec::new();
            copy.try_reserve_exact(bgra.len()).ok()?;
            copy.extend_from_slice(bgra);
            Some(Frame::Bgra {
                width: *width,
                height: *height,
                bgra: copy,
            })
        }
        #[cfg(target_os = "macos")]
        Frame::Surface(_) => None,
    }
}

fn transform_frame(frame: &mut Frame, transform: Transform) -> bool {
    match frame {
        Frame::Bgra {
            width,
            height,
            bgra,
        } => crate::geometry::apply_frame_transform(transform, width, height, bgra),
        #[cfg(target_os = "macos")]
        Frame::Surface(_) => false,
    }
}

fn apply_still_command(viewer: &mut Viewer<'_>, current: &mut Frame, command: Command) -> bool {
    if command.id() != viewer.id {
        return false;
    }
    let Action::Video(action) = command.action() else {
        return false;
    };
    if !action.applies_to_still() {
        return false;
    }
    let mut step = Transform::default();
    step.apply(action);
    if !transform_frame(current, step) {
        return false;
    }
    viewer.transform.apply(action);
    if matches!(
        action,
        VideoAction::RotateClockwise | VideoAction::RotateCounterclockwise
    ) {
        viewer.full_size = viewer.full_size.map(|(w, h)| (h, w));
    }
    true
}

fn publish_batch(viewer: &Viewer<'_>, current: &Frame, updated: bool, mut receipts: Vec<Receipt>) {
    let frame = if updated {
        match clone_frame(current) {
            Some(copy) => Some(copy),
            None => {
                for receipt in &mut receipts {
                    if let Receipt::Applied(cmd) = *receipt
                        && matches!(cmd.action(), Action::Video(_))
                    {
                        *receipt = Receipt::Rejected(cmd);
                    }
                }
                None
            }
        }
    } else {
        None
    };
    viewer.publish(frame, receipts);
}

impl Viewer<'_> {
    fn first_frame(&self, path: &Path, frame: Frame) -> Result<(), Error> {
        while !self.shared.stop.is_cancelled() && !self.shared.visible.load(Ordering::Relaxed) {
            thread::park();
        }
        if self.shared.stop.is_cancelled() {
            return Err(Error::Closed);
        }
        if FileStamp::follow(path).ok() != Some(self.revision) {
            return Err(Error::Open);
        }
        self.publish(Some(frame), Vec::new());
        Ok(())
    }

    fn publish(&self, frame: Option<Frame>, receipts: Vec<Receipt>) {
        if self.shared.stop.is_cancelled() {
            return;
        }
        self.shared.publish(Ok(Update {
            still_revision: Some(self.revision),
            embedded_sensor: self.embedded_sensor,
            full_size: self.full_size,
            timeline: None,
            source_color: None,
            output: Default::default(),
            audio_names: Default::default(),
            subtitles: Default::default(),
            stats: Default::default(),
            id: self.id,
            state: self.state,
            video: None,
            frame,
            receipts,
        }));
        (self.notify)();
    }

    fn present_static(&mut self, current: &mut Frame, commands: Receiver<Command>) {
        while !self.shared.stop.is_cancelled() {
            let mut receipts = Vec::new();
            let mut updated = false;
            for command in commands.try_iter() {
                if apply_still_command(self, current, command) {
                    updated = true;
                    receipts.push(Receipt::Applied(command));
                } else {
                    receipts.push(Receipt::Rejected(command));
                }
            }
            if !receipts.is_empty() {
                publish_batch(self, current, updated, receipts);
            }
            if !self.shared.stop.is_cancelled() {
                thread::park();
            }
        }
    }
}

impl Still {
    pub(super) fn present(
        self,
        id: LoadId,
        path: &Path,
        levels: AudioLevels,
        shared: &Shared,
        commands: Receiver<Command>,
        notify: &impl Fn(),
    ) -> Result<(), Error> {
        let mut viewer = Viewer {
            embedded_sensor: self.embedded_sensor,
            full_size: self.full_size,
            id,
            revision: self.revision,
            shared,
            notify,
            state: State {
                still_image: true,
                paused: true,
                volume: levels.volume,
                muted: levels.muted,
                volume_boost: levels.volume_boost,
                ..State::default()
            },
            transform: Transform::default(),
        };
        let result = match self.image {
            Image::Single(mut frame) => {
                let first = clone_frame(&frame).ok_or(Error::ImageLimit)?;
                let ok = viewer.first_frame(path, first);
                if ok.is_ok() {
                    viewer.present_static(&mut frame, commands);
                }
                ok
            }
            Image::Sequence(plan, bytes) => plan.present(&bytes, &mut viewer, path, commands),
        };
        if shared.stop.is_cancelled() {
            return Ok(());
        }
        result?;
        // A failed sequence keeps its last published frame until cancelled.
        while !shared.stop.is_cancelled() {
            thread::park();
        }
        Ok(())
    }
}

pub(super) fn load(path: &Path, stop: &CancelToken) -> Result<Option<Still>, Error> {
    inspect(path, stop, false)
}

pub(super) fn photo(path: &Path, stop: &CancelToken) -> Result<Still, Error> {
    inspect(path, stop, true)?.ok_or(Error::ImageUnsupported)
}

fn inspect(path: &Path, stop: &CancelToken, staged: bool) -> Result<Option<Still>, Error> {
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    // A bare MJPEG stream also begins with SOI. Leave movie containers and
    // explicit motion formats with the existing clocked backend.
    let is_dng = dng::accepts(path);
    let is_tiff = tiff::accepts(path);
    let is_unsupported_ext = is_unsupported_image_extension(path);
    if !staged
        && !is_dng
        && !is_tiff
        && !is_unsupported_ext
        && let Some(ext) = path.extension()
        && !["png", "apng", "gif", "jpg", "jpeg", "jpe", "jfif", "webp"]
            .iter()
            .any(|kind| ext.eq_ignore_ascii_case(kind))
    {
        return Ok(None);
    }

    let mut file = File::open(path).map_err(|_| Error::Open)?;
    let meta = file.metadata().map_err(|_| Error::Open)?;
    let revision = FileStamp::from_file(&file, &meta).map_err(|_| Error::Open)?;
    let mut header = [0; 30];
    let count = revision.len().min(header.len() as u64) as usize;
    file.read_exact(&mut header[..count])
        .map_err(|_| Error::Open)?;
    let header = &header[..count];
    if is_unsupported_ext || is_jxl_signature(header) {
        return Err(Error::ImageUnsupported);
    }
    if is_dng {
        if revision.len() > MAX_INPUT as u64 {
            return Err(Error::ImageLimit);
        }
        if !dng::signature(header) {
            return Err(Error::ImageUnsupported);
        }
    }
    if is_tiff {
        if revision.len() > MAX_INPUT as u64 {
            return Err(Error::ImageLimit);
        }
        if !tiff::signature(header) {
            return Err(if tiff::is_bigtiff(header) {
                Error::ImageUnsupported
            } else {
                Error::Open
            });
        }
    }
    let decode = thumbnail::decoder(header);
    let animation = if is_dng || is_tiff {
        None
    } else {
        animation::probe(header, &mut file, revision.len(), stop)?
    };
    if !is_dng && !is_tiff && animation.is_none() && decode.is_none() {
        return Ok(None);
    }
    // Read at most the stamped length reserved for this snapshot.
    // A file that grows while opening cannot bypass the animation budget.
    let limit = if animation.is_some() {
        revision.len() as usize
    } else {
        MAX_INPUT
    };
    file.rewind().map_err(|_| Error::Open)?;
    let bytes = read_file_bounded(&file, limit).map_err(|e| match e.kind() {
        std::io::ErrorKind::InvalidData | std::io::ErrorKind::OutOfMemory => Error::ImageLimit,
        _ => Error::Open,
    })?;
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    if let Some(plan) = animation {
        if bytes.len() as u64 != revision.len() || !bytes.starts_with(header) {
            return Err(Error::Open);
        }
        return Ok(Some(Still {
            image: Image::Sequence(plan, bytes),
            embedded_sensor: None,
            full_size: None,
            revision,
        }));
    }
    let (pixels, embedded_sensor) = if is_dng {
        let image = dng::decode(&bytes, stop)?.ok_or(Error::ImageUnsupported)?;
        (image.pixels, Some(image.sensor))
    } else if is_tiff {
        let pixels = tiff::decode(&bytes, stop)?.ok_or(Error::ImageUnsupported)?;
        (pixels, None)
    } else {
        let Some(pixels) = decode.ok_or(Error::Open)?(&bytes, stop)? else {
            return Ok(None);
        };
        (pixels, None)
    };
    drop(bytes);
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    let full_size = pixels.full_size();
    let frame = pixels.into_frame(stop)?;
    Ok(Some(Still {
        full_size,
        image: Image::Single(frame),
        embedded_sensor,
        revision,
    }))
}

struct Pixels {
    size: (u32, u32),
    /// Stored size of the source, only when `raw` was sampled down from it.
    reduced_from: Option<(u32, u32)>,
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

fn decoded(
    size: (u32, u32),
    orientation: u8,
    raw: Vec<u8>,
    profile: Option<&[u8]>,
    stop: &CancelToken,
) -> Result<Option<Pixels>, Error> {
    let mut pixels = Pixels {
        size,
        reduced_from: None,
        orientation,
        raw,
    };
    icc::convert(&mut pixels, profile, stop)?;
    let shown = shown_size(size);
    if shown != size {
        let raw = thumbnail::resample(size, &pixels.raw, shown, || stop.is_cancelled());
        if stop.is_cancelled() {
            return Err(Error::Closed);
        }
        pixels.raw = raw.ok_or(Error::Open)?;
        pixels.size = shown;
        pixels.reduced_from = Some(size);
    }
    Ok(Some(pixels))
}

/// The largest size with the same shape that the window shows directly.
fn shown_size((w, h): (u32, u32)) -> (u32, u32) {
    let (width, height) = (f64::from(w), f64::from(h));
    let scale = (f64::from(SHOWN_EDGE) / width.max(height))
        .min((SHOWN_PIXELS as f64 / (width * height)).sqrt());
    if scale >= 1. {
        return (w, h);
    }
    let edge = |value: f64| ((value * scale) as u32).max(1);
    (edge(width), edge(height))
}

fn png(data: &[u8], stop: &CancelToken) -> Result<Option<Pixels>, Error> {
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
    decoded(
        size,
        orientation,
        raw,
        reader.info().icc_profile.as_deref(),
        stop,
    )
}

fn jpeg(data: &[u8], stop: &CancelToken) -> Result<Option<Pixels>, Error> {
    jpeg_sized(data, stop, None)
}

fn jpeg_sized(
    data: &[u8],
    stop: &CancelToken,
    expected: Option<(u32, u32)>,
) -> Result<Option<Pixels>, Error> {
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
        .set_max_width(MAX_EDGE as usize)
        .set_max_height(MAX_EDGE as usize)
        .set_strict_mode(true)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options);
    decoder.decode_headers().map_err(|_| Error::Open)?;
    let (w, h) = decoder.dimensions().ok_or(Error::Open)?;
    let size = (w as u32, h as u32);
    if expected.is_some_and(|declared| declared != size) {
        return Err(Error::Open);
    }
    // Keep a grayscale JPEG in its source layout for the gray tone curve.
    let channels = if decoder.input_colorspace() == Some(ColorSpace::Luma) {
        decoder.set_options(options.jpeg_set_out_colorspace(ColorSpace::Luma));
        1
    } else if decoder.output_colorspace() == Some(ColorSpace::RGB) {
        3
    } else {
        return Err(Error::Open);
    };
    let mut raw = buffer(pixel_count(size)? * channels)?;
    let orientation = orientation::read(decoder.exif().map(Vec::as_slice));
    decoder.decode_into(&mut raw).map_err(|_| Error::Open)?;
    decoded(
        size,
        orientation,
        raw,
        icc::jpeg_profile(data, decoder.icc_profile().as_deref())?,
        stop,
    )
}

fn webp(data: &[u8], stop: &CancelToken) -> Result<Option<Pixels>, Error> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(data)).map_err(|_| Error::Open)?;
    if decoder.is_animated() || decoder.num_frames() > 0 {
        return Ok(None);
    }
    let size = decoder.dimensions();
    pixel_count(size)?;
    validate_webp(data, size)?;
    decoder.set_memory_limit(MAX_METADATA);
    let metadata_error = |e| match e {
        image_webp::DecodingError::MemoryLimitExceeded => Error::ImageLimit,
        _ => Error::Open,
    };
    let orientation =
        orientation::read(decoder.exif_metadata().map_err(metadata_error)?.as_deref());
    let profile = decoder.icc_profile().map_err(metadata_error)?;
    let mut raw = buffer(decoder.output_buffer_size().ok_or(Error::ImageLimit)?)?;
    decoder.read_image(&mut raw).map_err(|_| Error::Open)?;
    decoded(size, orientation, raw, profile.as_deref(), stop)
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
