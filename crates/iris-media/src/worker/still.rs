//! Decode one local picture on the existing media worker. A recognized image
//! that fails validation must not be retried through an unbounded decoder.
use crate::{Error, Frame, Shared, Update, geometry::Transform};
use iris_base::{fs_util::FileStamp, rt::CancelToken};
use iris_core::{Action, AudioLevels, Command, LoadId, Receipt, State, VideoAction};
use std::{
    fs::File,
    io::{Cursor, Read, Seek},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::Receiver,
    },
    thread,
};

mod animation;
#[cfg(test)]
pub(super) use animation::Patch;
mod bmp;
mod icc;
mod jxl;
mod orientation;
mod raw;
pub use raw::{EmbeddedSensor, RawFormat};
#[path = "../thumbnail.rs"]
pub mod thumbnail;
mod tiff;

// Recognized still formats whose bounded local decoder is intentionally not
// shipped. Fail closed instead of falling through to unbounded libmpv.
const UNSUPPORTED_IMAGE_EXTENSIONS: &[&str] = &["avif", "heic", "heif"];

pub(super) fn is_unsupported_image_extension(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        UNSUPPORTED_IMAGE_EXTENSIONS
            .iter()
            .any(|kind| ext.eq_ignore_ascii_case(kind))
    })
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
    embedded_sensor: Option<EmbeddedSensor>,
    revision: FileStamp,
}

enum Image {
    Single(Pixels),
    Sequence(animation::Plan, Vec<u8>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Viewer,
    Tile,
    Reference,
}

// Animations, JPEG XL, RAW and packed bitmap previews share this budget.
// Background tiles must leave room for one foreground decode across windows.
const SINGLE_WORKSPACE: usize = 200 << 20;
static RESERVED: AtomicUsize = AtomicUsize::new(0);
struct Reservation(usize);

impl Reservation {
    fn new(charge: usize, purpose: Purpose) -> Result<Self, Error> {
        let limit = if purpose == Purpose::Tile {
            SINGLE_WORKSPACE
        } else {
            2 * SINGLE_WORKSPACE
        };
        RESERVED
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_add(charge).filter(|sum| *sum <= limit)
            })
            .map_err(|_| Error::ImageLimit)?;
        Ok(Self(charge))
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        RESERVED.fetch_sub(self.0, Ordering::Relaxed);
    }
}

struct Viewer<'a> {
    full_size: Option<(u32, u32)>,
    embedded_sensor: Option<EmbeddedSensor>,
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

fn stage_transformed_publish(
    current: &mut Frame,
    step: Transform,
    mut clone: impl FnMut(&Frame) -> Option<Frame>,
) -> Option<Frame> {
    // Build the transformed replacement frame and its publish clone before
    // mutating `current` or committing `viewer` transform metadata.
    let mut next = clone(current)?;
    if !transform_frame(&mut next, step) {
        return None;
    }
    let published = clone(&next)?;
    *current = next;
    Some(published)
}

fn apply_command_batch(
    viewer: &mut Viewer<'_>,
    current: &mut Frame,
    commands: impl Iterator<Item = Command>,
    allow_toggle: bool,
) {
    apply_command_batch_with(viewer, current, commands, allow_toggle, clone_frame);
}

fn apply_command_batch_with(
    viewer: &mut Viewer<'_>,
    current: &mut Frame,
    commands: impl Iterator<Item = Command>,
    allow_toggle: bool,
    clone: impl FnMut(&Frame) -> Option<Frame>,
) {
    let mut receipts = Vec::new();
    let mut step = Transform::default();
    let mut next_transform = viewer.transform;
    let mut next_full_size = viewer.full_size;
    let mut next_sensor = viewer.embedded_sensor;
    let mut video_updated = false;
    for command in commands {
        if allow_toggle
            && command.id() == viewer.id
            && command.action() == Action::Toggle
            && viewer.state.can_toggle_animation()
        {
            viewer.state.paused = !viewer.state.paused;
            receipts.push(Receipt::Applied(command));
        } else if command.id() == viewer.id
            && let Action::Video(action) = command.action()
            && action.applies_to_still()
        {
            step.apply(action);
            next_transform.apply(action);
            if matches!(
                action,
                VideoAction::RotateClockwise | VideoAction::RotateCounterclockwise
            ) {
                next_full_size = next_full_size.map(|(w, h)| (h, w));
                if let Some(sensor) = &mut next_sensor {
                    sensor.size = (sensor.size.1, sensor.size.0);
                }
            }
            video_updated = true;
            receipts.push(Receipt::Applied(command));
        } else {
            receipts.push(Receipt::Rejected(command));
        }
    }
    if receipts.is_empty() {
        return;
    }
    let frame = if video_updated {
        match stage_transformed_publish(current, step, clone) {
            Some(published) => {
                viewer.transform = next_transform;
                viewer.full_size = next_full_size;
                viewer.embedded_sensor = next_sensor;
                Some(published)
            }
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
    fn wait_ready(&self, path: &Path) -> Result<(), Error> {
        while !self.shared.stop.is_cancelled() && !self.shared.visible.load(Ordering::Relaxed) {
            thread::park();
        }
        if self.shared.stop.is_cancelled() {
            return Err(Error::Closed);
        }
        if FileStamp::follow(path).ok() != Some(self.revision) {
            return Err(Error::Open);
        }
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
            earlier: Default::default(),
            frame_position: None,
            frame,
            receipts,
        }));
        (self.notify)();
    }

    fn present_static(&mut self, current: &mut Frame, commands: Receiver<Command>) {
        while !self.shared.stop.is_cancelled() {
            apply_command_batch(self, current, commands.try_iter(), false);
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
            full_size: None,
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
            Image::Single(pixels) => {
                viewer.full_size = pixels.full_size();
                pixels.into_frame(&shared.stop).and_then(|mut frame| {
                    viewer.wait_ready(path)?;
                    let first = clone_frame(&frame).ok_or(Error::ImageLimit)?;
                    viewer.publish(Some(first), Vec::new());
                    viewer.present_static(&mut frame, commands);
                    Ok(())
                })
            }
            Image::Sequence(plan, bytes) => plan.present(&bytes, &mut viewer, path, commands),
        };
        if shared.stop.is_cancelled() {
            return Ok(());
        }
        result
    }
}

pub(super) fn load(path: &Path, stop: &CancelToken) -> Result<Option<Still>, Error> {
    inspect(path, stop, false)
}

pub(super) fn photo(path: &Path, stop: &CancelToken) -> Result<Still, Error> {
    inspect(path, stop, true)?.ok_or(Error::ImageUnsupported)
}

fn native_image(path: &Path) -> bool {
    raw::format(path).is_some()
        || path.extension().is_some_and(|ext| {
            thumbnail::still_extension(ext).is_some()
                || ext.eq_ignore_ascii_case("gif")
                || ext.eq_ignore_ascii_case("apng")
        })
}

fn inspect(path: &Path, stop: &CancelToken, staged: bool) -> Result<Option<Still>, Error> {
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    // A bare MJPEG stream also begins with SOI. Leave movie containers and
    // explicit motion formats with the existing clocked backend.
    if !staged
        && path.extension().is_some()
        && !native_image(path)
        && !is_unsupported_image_extension(path)
    {
        return Ok(None);
    }

    let file = File::open(path).map_err(|_| Error::Open)?;
    let meta = file.metadata().map_err(|_| Error::Open)?;
    let revision = FileStamp::from_file(&file, &meta).map_err(|_| Error::Open)?;
    read_image(path, file, revision, Purpose::Viewer, stop)
}

// Read exactly the size charged to this revision. A cancelled gallery job
// must release its slot without reading the rest of a large file.
fn snapshot(reader: &mut impl Read, len: u64, stop: &CancelToken) -> Result<Vec<u8>, Error> {
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    if len > MAX_INPUT as u64 {
        return Err(Error::ImageLimit);
    }
    let len = len as usize;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| Error::ImageLimit)?;
    while bytes.len() < len {
        if stop.is_cancelled() {
            return Err(Error::Closed);
        }
        let from = bytes.len();
        bytes.resize((from + 256 * 1024).min(len), 0);
        reader
            .read_exact(&mut bytes[from..])
            .map_err(|_| Error::Open)?;
    }
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    if reader.read(&mut [0]).map_err(|_| Error::Open)? != 0 {
        return Err(Error::Open);
    }
    Ok(bytes)
}

// Viewer, gallery and comparison decode the same immutable bytes. The caller
// owns path access and must recheck the revision again before presentation.
fn read_image(
    path: &Path,
    mut file: File,
    revision: FileStamp,
    purpose: Purpose,
    stop: &CancelToken,
) -> Result<Option<Still>, Error> {
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    let camera = raw::format(path);
    let is_tiff = tiff::accepts(path);
    let mut header = [0; 30];
    let count = revision.len().min(header.len() as u64) as usize;
    file.read_exact(&mut header[..count])
        .map_err(|_| Error::Open)?;
    let header = &header[..count];
    if is_unsupported_image_extension(path) {
        return Err(Error::ImageUnsupported);
    }
    let is_jxl = jxl::signature(header);
    if is_jxl && revision.len() > jxl::MAX_INPUT as u64 {
        return Err(Error::ImageLimit);
    }
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jxl"))
        && !is_jxl
    {
        return Err(Error::ImageUnsupported);
    }
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("bmp"))
        && !header.starts_with(b"BM")
    {
        return Err(Error::ImageUnsupported);
    }
    if camera.is_some() || is_tiff {
        if revision.len() > MAX_INPUT as u64 {
            return Err(Error::ImageLimit);
        }
        if !tiff::signature(header) {
            return Err(if camera.is_some() || tiff::is_bigtiff(header) {
                Error::ImageUnsupported
            } else {
                Error::Open
            });
        }
    }
    let decode = thumbnail::decoder(header);
    let animation = if camera.is_some() || is_tiff {
        None
    } else {
        animation::probe(header, &mut file, revision.len(), purpose, stop)?
    };
    if camera.is_none() && !is_tiff && !is_jxl && animation.is_none() && decode.is_none() {
        return Ok(None);
    }
    file.rewind().map_err(|_| Error::Open)?;
    let _workspace = if camera.is_some() {
        Some(Reservation::new(revision.len() as usize, purpose)?)
    } else {
        bmp::workspace(header, revision.len(), purpose)?
    };
    let bytes = snapshot(&mut file, revision.len(), stop)?;
    if !bytes.starts_with(header) {
        return Err(Error::Open);
    }
    if purpose == Purpose::Viewer {
        if FileStamp::follow(path).ok() != Some(revision) {
            return Err(Error::Open);
        }
    } else {
        FileStamp::verify(path, Some(&revision)).map_err(|_| Error::Open)?;
    }
    if let Some(plan) = animation {
        return Ok(Some(Still {
            image: Image::Sequence(plan, bytes),
            embedded_sensor: None,
            revision,
        }));
    }
    let (pixels, embedded_sensor) = if let Some(format) = camera {
        let image = raw::decode(&bytes, format, purpose, stop)?.ok_or(Error::ImageUnsupported)?;
        (image.pixels, Some(image.sensor))
    } else if is_tiff {
        let pixels = tiff::decode(&bytes, stop)?.ok_or(Error::ImageUnsupported)?;
        (pixels, None)
    } else if is_jxl {
        (jxl::decode(&bytes, purpose, stop)?, None)
    } else {
        let Some(pixels) = decode.ok_or(Error::Open)?(&bytes, purpose, stop)? else {
            return Ok(None);
        };
        (pixels, None)
    };
    drop(bytes);
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    Ok(Some(Still {
        image: Image::Single(pixels),
        embedded_sensor,
        revision,
    }))
}

pub(super) struct Pixels {
    pub(super) size: (u32, u32),
    /// Stored size of the source, only when `raw` was sampled down from it.
    pub(super) reduced_from: Option<(u32, u32)>,
    pub(super) orientation: u8,
    pub(super) raw: Vec<u8>,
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

pub(in crate::worker) fn has_second_jpeg_frame(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 34 <= data.len() {
        let (s0, s2) = (&data[i..i + 32], &data[i + 2..i + 34]);
        let mut hit = false;
        for k in 0..32 {
            hit |= (s0[k] & s2[k]) == 0xff;
        }
        if hit
            && data[i..(i + 35).min(data.len())]
                .windows(4)
                .any(|p| p == b"\xff\xd9\xff\xd8")
        {
            return true;
        }
        i += 32;
    }
    data[i..].windows(4).any(|p| p == b"\xff\xd9\xff\xd8")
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
    if has_second_jpeg_frame(data) {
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
    animation::webp::validate_still(data, size)?;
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

#[cfg(test)]
mod tests;
