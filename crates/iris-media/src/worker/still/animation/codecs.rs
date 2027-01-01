//! Read one frame at a time from the immutable snapshot. Only image-webp
//! supplies an already composited canvas. GIF and APNG provide subframes.
use super::super::{MAX_METADATA, Pixels, buffer, orientation};
use super::{
    Error, Format, MAX_FRAMES, MAX_INPUT, Plan, TimedFrame, check, compose::Patch, dimensions, webp,
};
use iris_base::rt::CancelToken;
use std::{io::Cursor, num::NonZeroU64, time::Duration};

type Source<'a> = Cursor<&'a [u8]>;
enum Decoder<'a> {
    Gif(Box<gif::Decoder<Source<'a>>>),
    Png(Box<png::Reader<Source<'a>>>, Vec<u8>),
    WebP(Box<image_webp::WebPDecoder<Source<'a>>>),
}

pub(super) struct Frames<'a> {
    decoder: Decoder<'a>,
    canvas: Pixels,
    backup: Vec<u8>,
    pub(super) count: u32,
    pub(super) plays: u32,
    shown: u32,
}

fn gif_reader(bytes: &[u8], headers_only: bool) -> Result<gif::Decoder<Source<'_>>, Error> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    options.check_frame_consistency(true);
    options.skip_frame_decoding(headers_only);
    options.set_memory_limit(gif::MemoryLimit::Bytes(
        NonZeroU64::new(MAX_INPUT as u64).ok_or(Error::ImageLimit)?,
    ));
    options
        .read_info(Cursor::new(bytes))
        .map_err(|_| Error::Open)
}

fn png_error(error: png::DecodingError) -> Error {
    match error {
        png::DecodingError::LimitsExceeded => Error::ImageLimit,
        _ => Error::Open,
    }
}

fn png_reader(bytes: &[u8]) -> Result<png::Reader<Source<'_>>, Error> {
    let mut png = png::Decoder::new_with_limits(
        Cursor::new(bytes),
        png::Limits {
            bytes: MAX_METADATA,
        },
    );
    png.set_transformations(png::Transformations::normalize_to_color8());
    png.set_ignore_text_chunk(true);
    png.set_ignore_iccp_chunk(true);
    let mut reader = png.read_info().map_err(png_error)?;
    let control = reader.info().animation_control.ok_or(Error::Open)?;
    if control.num_frames > MAX_FRAMES {
        return Err(Error::ImageLimit);
    }
    if reader.info().frame_control.is_none() {
        // A separate default image is a poster only. Advance over its IDAT
        // without using it as the first canvas.
        reader.next_frame_info().map_err(png_error)?;
    }
    Ok(reader)
}

impl<'a> Frames<'a> {
    pub(super) fn open(plan: &Plan, bytes: &'a [u8], stop: &CancelToken) -> Result<Self, Error> {
        check(stop)?;
        let size = plan.size;
        let rgba = dimensions(size)? * 4;
        let (decoder, count, plays, orientation, len) = match plan.format {
            Format::Gif => {
                // Skip LZW for the census. In particular, a one-frame GIF
                // is an ordinary still even if it has a loop extension.
                let mut scan = gif_reader(bytes, true)?;
                if (u32::from(scan.width()), u32::from(scan.height())) != size {
                    return Err(Error::Open);
                }
                let mut count = 0;
                while let Some(info) = scan.next_frame_info().map_err(|_| Error::Open)? {
                    check(stop)?;
                    dimensions((u32::from(info.width), u32::from(info.height)))?;
                    count += 1;
                    if count > MAX_FRAMES {
                        return Err(Error::ImageLimit);
                    }
                }
                let plays = match scan.repeat() {
                    gif::Repeat::Finite(repeats) => u32::from(repeats) + 1,
                    gif::Repeat::Infinite => 0,
                };
                drop(scan);
                (
                    Decoder::Gif(Box::new(gif_reader(bytes, false)?)),
                    count,
                    plays,
                    1,
                    rgba,
                )
            }
            Format::Png => {
                let reader = png_reader(bytes)?;
                let info = reader.info();
                if (info.width, info.height) != size {
                    return Err(Error::Open);
                }
                let control = info.animation_control.ok_or(Error::Open)?;
                let orientation = orientation::read(info.exif_metadata.as_deref());
                (
                    Decoder::Png(Box::new(reader), Vec::new()),
                    control.num_frames,
                    control.num_plays,
                    orientation,
                    rgba,
                )
            }
            Format::WebP => {
                let count = webp::validate(bytes, size, stop)?;
                let mut reader =
                    image_webp::WebPDecoder::new(Cursor::new(bytes)).map_err(|_| Error::Open)?;
                if reader.dimensions() != size
                    || !reader.is_animated()
                    || reader.num_frames() != count
                {
                    return Err(Error::Open);
                }
                reader.set_memory_limit(MAX_METADATA);
                let metadata = reader.exif_metadata().map_err(|e| match e {
                    image_webp::DecodingError::MemoryLimitExceeded => Error::ImageLimit,
                    _ => Error::Open,
                })?;
                let orientation = orientation::read(metadata.as_deref());
                let plays = match reader.loop_count() {
                    image_webp::LoopCount::Forever => 0,
                    image_webp::LoopCount::Times(n) => u32::from(n.get()),
                };
                let len = reader.output_buffer_size().ok_or(Error::ImageLimit)?;
                (
                    Decoder::WebP(Box::new(reader)),
                    count,
                    plays,
                    orientation,
                    len,
                )
            }
        };
        if count == 0 {
            return Err(Error::Open);
        }
        check(stop)?;
        Ok(Self {
            decoder,
            count,
            plays,
            shown: 0,
            backup: Vec::new(),
            canvas: Pixels {
                reduced_from: None,
                size,
                orientation,
                raw: buffer(len)?,
            },
        })
    }

    // Rewind the same immutable bytes. The GIF frame census and WebP
    // nested size checks belong to the snapshot, not each iteration.
    pub(super) fn rewind(&mut self, bytes: &'a [u8], stop: &CancelToken) -> Result<(), Error> {
        check(stop)?;
        match &mut self.decoder {
            Decoder::Gif(reader) => **reader = gif_reader(bytes, false)?,
            Decoder::Png(reader, _) => **reader = png_reader(bytes)?,
            Decoder::WebP(reader) => reader.reset_animation(),
        }
        self.canvas.raw.fill(0);
        self.shown = 0;
        Ok(())
    }

    pub(super) fn finished(&self) -> bool {
        self.shown == self.count
    }

    pub(super) fn next(&mut self, stop: &CancelToken) -> Result<TimedFrame, Error> {
        check(stop)?;
        if self.finished() {
            return Err(Error::Open);
        }
        let (frame, delay) = match &mut self.decoder {
            Decoder::Gif(reader) => {
                let image = reader
                    .read_next_frame()
                    .map_err(|_| Error::Open)?
                    .ok_or(Error::Open)?;
                let patch = Patch {
                    origin: (u32::from(image.left), u32::from(image.top)),
                    size: (u32::from(image.width), u32::from(image.height)),
                    channels: 4,
                    stride: usize::from(image.width) * 4,
                    bytes: &image.buffer,
                    over: true,
                    dispose: match image.dispose {
                        gif::DisposalMethod::Previous => png::DisposeOp::Previous,
                        gif::DisposalMethod::Background => png::DisposeOp::Background,
                        _ => png::DisposeOp::None,
                    },
                };
                (
                    patch.render(&mut self.canvas, &mut self.backup, stop)?,
                    Duration::from_millis(u64::from(image.delay) * 10),
                )
            }
            Decoder::Png(reader, scratch) => {
                let needed = reader.output_buffer_size().ok_or(Error::ImageLimit)?;
                if scratch.len() < needed {
                    scratch
                        .try_reserve_exact(needed - scratch.len())
                        .map_err(|_| Error::ImageLimit)?;
                    scratch.resize(needed, 0);
                }
                let info = reader
                    .next_frame(&mut scratch[..needed])
                    .map_err(png_error)?;
                let ctl = reader.info().frame_control.ok_or(Error::Open)?;
                if (info.width, info.height) != (ctl.width, ctl.height)
                    || info.bit_depth != png::BitDepth::Eight
                {
                    return Err(Error::Open);
                }
                let channels = info.color_type.samples();
                // Adam7 expands into rows with the full canvas stride.
                let stride = if reader.info().interlaced {
                    self.canvas.size.0 as usize * channels
                } else {
                    info.line_size
                };
                let patch = Patch {
                    origin: (ctl.x_offset, ctl.y_offset),
                    size: (ctl.width, ctl.height),
                    channels,
                    stride,
                    bytes: &scratch[..needed],
                    over: ctl.blend_op == png::BlendOp::Over,
                    dispose: ctl.dispose_op,
                };
                let denominator = if ctl.delay_den == 0 {
                    100
                } else {
                    ctl.delay_den
                };
                let delay =
                    Duration::from_secs_f64(f64::from(ctl.delay_num) / f64::from(denominator));
                let frame = patch.render(&mut self.canvas, &mut self.backup, stop)?;
                if self.shown + 1 == self.count {
                    reader.finish().map_err(png_error)?;
                }
                (frame, delay)
            }
            Decoder::WebP(reader) => {
                let ms = reader
                    .read_frame(&mut self.canvas.raw)
                    .map_err(|_| Error::Open)?;
                (
                    self.canvas.frame(stop)?,
                    Duration::from_millis(u64::from(ms)),
                )
            }
        };
        self.shown += 1;
        // Zero duration is legal in these containers. Never busy-spin.
        Ok(TimedFrame {
            frame,
            delay: delay.max(Duration::from_millis(10)),
        })
    }
}
