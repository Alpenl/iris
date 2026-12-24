//! One canvas, one patch, one published frame. All three formats share the
//! same straight-alpha compositor. Nothing here touches the window or mpv.
mod webp;

use std::io::Cursor;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use image::{Rgba, RgbaImage};
use png::{BlendOp, DisposeOp};

pub(super) const MAX_INPUT: u64 = 32 << 20;
const MAX_FRAMES: u32 = 4096;
const MAX_PIXELS: u64 = 8 * 1024 * 1024;
type Input = Cursor<Arc<[u8]>>;

pub(super) fn workspace(size: (u32, u32), bytes: u64) -> Option<u64> {
    let (w, h) = size;
    let pixels = u64::from(w) * u64::from(h);
    if !(1..=MAX_INPUT).contains(&bytes) || pixels == 0 || pixels > MAX_PIXELS || w.max(h) > 4096 {
        return None;
    }
    // Encoded snapshot, canvas, patch, conversion and orientation, plus codec
    // scratch. Published surfaces are charged separately by the platform.
    Some((bytes + pixels * 16 + (16 << 20)).max(bytes * 2))
}

pub(super) struct Frames {
    data: Arc<[u8]>,
    canvas: RgbaImage,
    reader: Reader,
    index: u32,
    restart: bool,
}

impl Frames {
    pub(super) fn new(data: Arc<[u8]>, size: (u32, u32)) -> Option<Self> {
        workspace(size, data.len() as u64)?;
        Some(Self {
            reader: Reader::open(&data, size)?,
            data,
            canvas: RgbaImage::new(size.0, size.1),
            index: 0,
            restart: false,
        })
    }

    pub(super) fn has_profile(&self) -> bool {
        match &self.reader {
            Reader::Png(reader, _) => reader.info().icc_profile.is_some(),
            Reader::Webp { has_icc, .. } => *has_icc,
            Reader::Gif(_) => false,
        }
    }

    /// Start each loop with a transparent canvas. Treat a single image as
    /// a still, irrespective of its filename or loop extension.
    pub(super) fn advance(&mut self) -> Option<(RgbaImage, Duration)> {
        if self.restart {
            self.reader = Reader::open(&self.data, self.canvas.dimensions())?;
            self.canvas.fill(0);
            self.index = 0;
        }
        self.index += 1;
        if self.index > MAX_FRAMES {
            return None;
        }
        let patch = match &mut self.reader {
            Reader::Gif(reader) => gif_patch(reader)?,
            Reader::Png(reader, remaining) => png_patch(reader, remaining)?,
            Reader::Webp { pos, .. } => webp::next(&self.data, pos, self.canvas.dimensions())?,
        };
        self.restart = patch.last;
        if self.index == 1 && patch.last {
            return None;
        }
        let frame = patch.compose(&mut self.canvas)?;
        // A missing duration should not spin the UI, and a corrupt delay
        // cannot park the animation indefinitely.
        let duration = if patch.hold.is_zero() {
            Duration::from_millis(100)
        } else {
            patch
                .hold
                .clamp(Duration::from_millis(10), Duration::from_secs(60))
        };
        Some((frame, duration))
    }
}

enum Reader {
    Gif(Box<gif::Decoder<Input>>),
    Png(Box<png::Reader<Input>>, u32),
    Webp { pos: usize, has_icc: bool },
}

impl Reader {
    fn open(bytes: &Arc<[u8]>, size: (u32, u32)) -> Option<Self> {
        let input = Cursor::new(bytes.clone());
        match image::guess_format(bytes).ok()? {
            image::ImageFormat::Gif => {
                let mut options = gif::DecodeOptions::new();
                options.set_color_output(gif::ColorOutput::RGBA);
                options.set_memory_limit(gif::MemoryLimit::Bytes(NonZeroU64::new(MAX_PIXELS * 4)?));
                options.check_frame_consistency(true);
                let mut reader = options.read_info(input).ok()?;
                if (reader.width().into(), reader.height().into()) != size {
                    return None;
                }
                reader.next_frame_info().ok()??;
                Some(Self::Gif(Box::new(reader)))
            }
            image::ImageFormat::Png => {
                let mut decoder =
                    png::Decoder::new_with_limits(input, png::Limits { bytes: 8 << 20 });
                decoder.set_ignore_text_chunk(true);
                decoder.set_transformations(
                    png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
                );
                let mut reader = decoder.read_info().ok()?;
                let info = reader.info();
                let count = info.animation_control?.num_frames;
                if info.size() != size
                    || !(2..=MAX_FRAMES).contains(&count)
                    || info
                        .source_gamma
                        .is_some_and(|g| (g.into_value() - 0.45455).abs() > 1e-4)
                    || info.coding_independent_code_points.is_some()
                {
                    return None;
                }
                if info.frame_control.is_none() {
                    // A separate IDAT poster must never enter the animation.
                    let mut poster = vec![0; reader.output_buffer_size()?];
                    reader.next_frame(&mut poster).ok()?;
                }
                Some(Self::Png(Box::new(reader), count))
            }
            image::ImageFormat::WebP => {
                let header = webp::first(bytes, size)?;
                Some(Self::Webp {
                    pos: header.first_frame,
                    has_icc: header.has_icc,
                })
            }
            _ => None,
        }
    }
}

struct Patch {
    x: u32,
    y: u32,
    pixels: RgbaImage,
    blend: BlendOp,
    dispose: DisposeOp,
    hold: Duration,
    last: bool,
}

impl Patch {
    fn compose(&self, canvas: &mut RgbaImage) -> Option<RgbaImage> {
        if self.x.checked_add(self.pixels.width())? > canvas.width()
            || self.y.checked_add(self.pixels.height())? > canvas.height()
        {
            return None;
        }
        let mut out = canvas.clone();
        for (dx, dy, src) in self.pixels.enumerate_pixels() {
            let (x, y) = (self.x + dx, self.y + dy);
            let pixel = out.get_pixel_mut(x, y);
            *pixel = match self.blend {
                BlendOp::Source => *src,
                BlendOp::Over => Rgba(over(src.0, pixel.0)),
            };
            // Update the next frame's base only inside this patch. Previous
            // keeps the already-disposed canvas, not the last published frame.
            match self.dispose {
                DisposeOp::None => canvas.put_pixel(x, y, *pixel),
                DisposeOp::Background => canvas.put_pixel(x, y, Rgba([0; 4])),
                DisposeOp::Previous => {}
            }
        }
        Some(out)
    }
}

fn over(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    if src[3] == 0 {
        return dst;
    }
    if src[3] == 255 || dst[3] == 0 {
        return src;
    }
    let a = u32::from(src[3]) * 255;
    let b = u32::from(dst[3]) * (255 - u32::from(src[3]));
    let channel =
        |i: usize| ((u32::from(src[i]) * a + u32::from(dst[i]) * b + (a + b) / 2) / (a + b)) as u8;
    [
        channel(0),
        channel(1),
        channel(2),
        ((a + b + 127) / 255) as u8,
    ]
}

fn gif_patch(reader: &mut gif::Decoder<Input>) -> Option<Patch> {
    let frame = reader.current_frame_info()?;
    let (w, h) = (u32::from(frame.width), u32::from(frame.height));
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }
    let mut patch = Patch {
        x: frame.left.into(),
        y: frame.top.into(),
        pixels: RgbaImage::new(w, h),
        blend: BlendOp::Over,
        dispose: match frame.dispose {
            gif::DisposalMethod::Any | gif::DisposalMethod::Keep => DisposeOp::None,
            gif::DisposalMethod::Background => DisposeOp::Background,
            gif::DisposalMethod::Previous => DisposeOp::Previous,
        },
        hold: Duration::from_millis(u64::from(frame.delay) * 10),
        last: false,
    };
    reader.read_into_buffer(&mut patch.pixels).ok()?;
    patch.last = reader.next_frame_info().ok()?.is_none();
    Some(patch)
}

fn png_patch(reader: &mut png::Reader<Input>, remaining: &mut u32) -> Option<Patch> {
    let mut raw = vec![0; reader.output_buffer_size()?];
    let out = reader.next_frame(&mut raw).ok()?;
    let control = reader.info().frame_control?;
    if (out.width, out.height) != (control.width, control.height)
        || out.width == 0
        || out.height == 0
        || out.bit_depth != png::BitDepth::Eight
    {
        return None;
    }
    let channels = match out.color_type {
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgba => 4,
        _ => return None,
    };
    // Adam7 expands rows at the full canvas stride even for a sub-frame.
    let stride = if reader.info().interlaced {
        reader.info().width as usize * channels
    } else {
        out.line_size
    };
    let mut pixels = RgbaImage::new(out.width, out.height);
    for (y, row) in pixels.rows_mut().enumerate() {
        let row_data = raw.get(y * stride..y * stride + out.line_size)?;
        for (pixel, src) in row.zip(row_data.chunks_exact(channels)) {
            *pixel = if channels == 2 {
                Rgba([src[0], src[0], src[0], src[1]])
            } else {
                Rgba(src.try_into().ok()?)
            };
        }
    }
    *remaining = remaining.checked_sub(1)?;
    if *remaining == 0 {
        reader.finish().ok()?;
    }
    let den = if control.delay_den == 0 {
        100
    } else {
        control.delay_den
    };
    Some(Patch {
        x: control.x_offset,
        y: control.y_offset,
        pixels,
        dispose: control.dispose_op,
        blend: control.blend_op,
        hold: Duration::from_secs_f64(f64::from(control.delay_num) / f64::from(den)),
        last: *remaining == 0,
    })
}

#[cfg(test)]
mod tests;
