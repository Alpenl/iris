//! A capture is an immutable lease on the video layer from one GPUI paint.
//! It has no permission to seek the decoder, read a path or capture the screen.
mod blend;
mod captions;
mod frame;
#[cfg(target_os = "macos")]
mod surface;
#[cfg(test)]
mod tests;

use super::{Clipboard, pixels, save::encode_png, source::active};
use frame::{Raster, crop_size};
use gpui::{Div, RenderImage, canvas, prelude::*};
use image::{
    ExtendedColorType, RgbaImage,
    codecs::{jpeg::JpegEncoder, webp::WebPEncoder},
    imageops,
};
use iris_app::LoadId;
use iris_base::{fs_util::new_file::NewFile, rt::CancelToken};
use iris_media::{VideoAspect, VideoLayout};
use std::{
    cell::RefCell,
    io::{self, ErrorKind},
    rc::Rc,
    sync::Arc,
};

pub(crate) use captions::{Fonts, attach_fonts};

#[derive(Clone)]
pub(crate) struct Cues {
    pub(crate) owner: LoadId,
    pub(crate) primary: Option<Arc<str>>,
    pub(crate) secondary: Option<Arc<str>>,
    pub(crate) follow: bool,
    pub(crate) gap: f32,
    pub(crate) scale: f32,
    pub(crate) top: f32,
    pub(crate) font: &'static str,
}

#[derive(Clone)]
pub(crate) enum Plane {
    Software(Arc<RenderImage>),
    #[cfg(target_os = "macos")]
    Surface(iris_media::SurfaceFrame),
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    plane: Plane,
    cues: Cues,
    layout: VideoLayout,
    viewport: [f32; 2],
}

#[derive(Default)]
pub(crate) struct Displayed(Rc<RefCell<Option<Snapshot>>>);

impl Displayed {
    pub(crate) fn snapshot(&self, owner: LoadId) -> Option<Snapshot> {
        self.0
            .borrow()
            .as_ref()
            .filter(|s| s.cues.owner == owner)
            .cloned()
    }

    pub(crate) fn paint(
        &self,
        stage: Div,
        layout: Option<VideoLayout>,
        plane: Option<Plane>,
        cues: Option<Cues>,
    ) -> Div {
        let (Some(layout), Some(plane), Some(cues)) = (layout, plane, cues) else {
            self.0.replace(None);
            return stage;
        };
        let slot = self.0.clone();
        // Use the bounds and captions from the same scene, independently of
        // a newer clock tick waiting for its first draw. A retired load's
        // pending paint can only write to its detached slot.
        stage.child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    let viewport = [f32::from(bounds.size.width), f32::from(bounds.size.height)];
                    let valid =
                        window.is_visible() && viewport.iter().all(|v| v.is_finite() && *v >= 1.);
                    slot.replace(valid.then_some(Snapshot {
                        plane,
                        cues,
                        layout,
                        viewport,
                    }));
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Format {
    #[default]
    Png,
    Jpeg,
    Webp,
}

impl Format {
    pub(crate) fn filename(self) -> &'static str {
        match self {
            Self::Png => "Iris-frame.png",
            Self::Jpeg => "Iris-frame.jpg",
            Self::Webp => "Iris-frame.webp",
        }
    }
}

pub(crate) struct Capture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) captions: bool,
    pub(crate) content: Content,
}

pub(crate) enum Content {
    Clipboard(Clipboard),
    File(Vec<u8>),
}

impl Snapshot {
    #[cfg(feature = "devtools")]
    pub(crate) fn probe_scene(&self) -> (VideoLayout, &Cues, [f32; 2], &'static str) {
        let output = match &self.plane {
            Plane::Software(_) => "software",
            #[cfg(target_os = "macos")]
            Plane::Surface(_) => "iosurface",
        };
        (self.layout, &self.cues, self.viewport, output)
    }

    fn read(&self, token: &CancelToken) -> io::Result<Raster> {
        active(token)?;
        let image = match &self.plane {
            Plane::Software(bitmap) => {
                let size = bitmap.size(0);
                let width = usize::try_from(size.width.0).map_err(|_| ErrorKind::InvalidData)?;
                let height = usize::try_from(size.height.0).map_err(|_| ErrorKind::InvalidData)?;
                let bytes = bitmap.as_bytes(0).ok_or(ErrorKind::InvalidData)?;
                let stride = width.checked_mul(4).ok_or(ErrorKind::InvalidData)?;
                if stride.checked_mul(height) != Some(bytes.len()) {
                    return Err(ErrorKind::InvalidData.into());
                }
                Raster::copy(bytes, width, height, stride, 0, (false, false), token)?
            }
            #[cfg(target_os = "macos")]
            Plane::Surface(frame) => surface::read(frame, self.layout, token)?,
        };
        active(token)?;
        frame_geometry(image, self.layout, self.viewport)
    }

    pub(crate) fn prepare(
        self,
        include: bool,
        file: Option<Format>,
        fonts: Option<Fonts>,
        token: &CancelToken,
    ) -> io::Result<Capture> {
        let image = self.read(token)?;
        // Release the surface before shaping or waiting for a file picker.
        drop(self.plane);
        encode_frame(image, &self.cues, include, file, token, |image| {
            let fonts = fonts.ok_or(ErrorKind::Unsupported)?;
            fonts.composite(image, &self.cues, self.viewport, token)
        })
    }
}

fn encode_frame(
    mut image: Raster,
    cues: &Cues,
    include: bool,
    file: Option<Format>,
    token: &CancelToken,
    draw: impl FnOnce(&mut Raster) -> io::Result<()>,
) -> io::Result<Capture> {
    active(token)?;
    let captions = include && (cues.primary.is_some() || cues.secondary.is_some());
    if captions {
        draw(&mut image)?;
    }
    active(token)?;
    let Raster {
        width,
        height,
        bgra,
    } = image;
    let content = match file {
        None => Content::Clipboard(Clipboard::frame(cues.owner, width, height, &bgra, token)?),
        Some(Format::Png) => Content::File(encode_png(width, height, &bgra, token)?),
        Some(Format::Jpeg) => Content::File(jpeg(width, height, &bgra, token)?),
        Some(Format::Webp) => Content::File(webp(width, height, &bgra, token)?),
    };
    active(token)?;
    Ok(Capture {
        width,
        height,
        captions,
        content,
    })
}

fn frame_geometry(raster: Raster, layout: VideoLayout, viewport: [f32; 2]) -> io::Result<Raster> {
    let (w, h) = (raster.width, raster.height);
    let (nw, nh) = match layout.aspect() {
        VideoAspect::Original => return Ok(raster),
        VideoAspect::FillCrop => crop_size(w, h, viewport).ok_or(ErrorKind::InvalidData)?,
        _ => {
            let (x, y) = layout
                .fit_aspect(f64::from(w), f64::from(h))
                .ok_or(ErrorKind::InvalidData)?;
            (
                x.round().clamp(1., f64::from(w)) as u32,
                y.round().clamp(1., f64::from(h)) as u32,
            )
        }
    };
    if (nw, nh) == (w, h) {
        return Ok(raster);
    }
    // The channels remain BGRA. Both operations are channel-independent.
    let raw = RgbaImage::from_raw(w, h, raster.bgra).ok_or(ErrorKind::InvalidData)?;
    let output = if layout.aspect() == VideoAspect::FillCrop {
        imageops::crop_imm(&raw, (w - nw) / 2, (h - nh) / 2, nw, nh).to_image()
    } else {
        imageops::resize(&raw, nw, nh, imageops::FilterType::Triangle)
    };
    Ok(Raster {
        width: nw,
        height: nh,
        bgra: output.into_raw(),
    })
}

fn jpeg(w: u32, h: u32, bgra: &[u8], token: &CancelToken) -> io::Result<Vec<u8>> {
    let mut rgb = pixels::rgba(w, h, bgra)?;
    for i in 0..rgb.len() / 4 {
        rgb.copy_within(i * 4..i * 4 + 3, i * 3);
    }
    rgb.truncate(rgb.len() / 4 * 3);
    active(token)?;
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 92)
        .encode(&rgb, w, h, ExtendedColorType::Rgb8)
        .map_err(io::Error::other)?;
    Ok(bytes)
}

fn webp(w: u32, h: u32, bgra: &[u8], token: &CancelToken) -> io::Result<Vec<u8>> {
    let rgba = pixels::rgba(w, h, bgra)?;
    active(token)?;
    let mut bytes = Vec::new();
    WebPEncoder::new_lossless(&mut bytes)
        .encode(&rgba, w, h, ExtendedColorType::Rgba8)
        .map_err(io::Error::other)?;
    active(token)?;
    Ok(bytes)
}

pub(crate) fn save(target: NewFile, bytes: &[u8], token: &CancelToken) -> io::Result<()> {
    active(token)?;
    let mut pending = target.stage(bytes.len() as u64, None)?;
    for part in bytes.chunks(64 * 1024) {
        active(token)?;
        pending.append(part)?;
    }
    pending.publish(|| !token.is_cancelled())?;
    Ok(())
}
