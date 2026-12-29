//! Share the application's existing GPUI font IDs and rasterizer. The
//! per-export line layout cache is dropped as soon as composition finishes.
use super::{Cues, blend::Band, frame::Raster};
use gpui::{
    App, PlatformTextSystem, RenderGlyphParams, TextRun, TextSystem, WindowTextSystem, font, point,
    px, rgb,
};
use iris_base::rt::CancelToken;
use std::{
    cell::RefCell,
    io::{self, ErrorKind},
    sync::{Arc, Weak},
};

struct Binding {
    system: Weak<TextSystem>,
    glyphs: Weak<dyn PlatformTextSystem>,
}

thread_local! {
    // No caption, file, or application lifetime is retained here.
    static BINDING: RefCell<Option<Binding>> = const { RefCell::new(None) };
}

pub(crate) fn attach_fonts(system: &Arc<TextSystem>, glyphs: &Arc<dyn PlatformTextSystem>) {
    BINDING.with_borrow_mut(|slot| {
        *slot = Some(Binding {
            system: Arc::downgrade(system),
            glyphs: Arc::downgrade(glyphs),
        })
    });
}

pub(crate) struct Fonts {
    system: Arc<TextSystem>,
    glyphs: Arc<dyn PlatformTextSystem>,
}

struct Glyph {
    params: RenderGlyphParams,
    x: f32,
    y: f32,
}

#[derive(Default)]
struct Row {
    glyphs: Vec<Glyph>,
    width: f32,
    baseline: f32,
}

struct Block {
    rows: Vec<Row>,
    color: [u8; 3],
    row_height: i32,
    pad: i32,
    width: i32,
    height: i32,
}

impl Fonts {
    pub(crate) fn current(cx: &App) -> Option<Self> {
        BINDING.with_borrow(|slot| {
            let binding = slot.as_ref()?;
            let system = binding.system.upgrade()?;
            if !Arc::ptr_eq(&system, cx.text_system()) {
                return None;
            }
            Some(Self {
                system,
                glyphs: binding.glyphs.upgrade()?,
            })
        })
    }

    pub(super) fn composite(
        &self,
        frame: &mut Raster,
        cues: &Cues,
        viewport: [f32; 2],
        token: &CancelToken,
    ) -> io::Result<()> {
        let w = frame.width as i32;
        let h = frame.height as i32;
        let scale = ((w as f32 / viewport[0]).max(h as f32 / viewport[1])).clamp(0.25, 6.);
        let bottom = h - (16. * scale).round() as i32;
        let top = (cues.top * scale).round() as i32;
        let paired = cues.primary.is_some() && cues.secondary.is_some();
        let gap = if paired && cues.follow {
            ((bottom - top) as f32 * cues.gap.clamp(0., 0.5)).round() as i32
        } else {
            0
        };
        let allowed = (bottom - top - gap) / if paired { 2 } else { 1 };
        if allowed < 6 || w < 8 || !scale.is_finite() {
            return Err(ErrorKind::Unsupported.into());
        }
        let system = WindowTextSystem::new(self.system.clone());
        let mut remaining = 32 * 1024 * 1024;
        let mut next_bottom = bottom;
        for (primary, cue) in [(true, &cues.primary), (false, &cues.secondary)] {
            let Some(text) = cue.as_deref() else { continue };
            if token.is_cancelled() {
                return Err(ErrorKind::Interrupted.into());
            }
            let size = (scale * cues.scale * if primary { 22. } else { 18. }).clamp(5., 144.);
            let block = Block::shape(&system, text, cues.font, primary, [w, allowed], scale, size)?;
            let y = if primary || cues.follow {
                next_bottom - block.height
            } else {
                top
            };
            let band = Band {
                left: (w - block.width) / 2,
                top: y,
                width: block.width,
                height: block.height,
            };
            self.draw(frame, &block, band, token, &mut remaining)?;
            next_bottom = y - gap;
        }
        Ok(())
    }

    fn draw(
        &self,
        frame: &mut Raster,
        block: &Block,
        band: Band,
        token: &CancelToken,
        remaining: &mut usize,
    ) -> io::Result<()> {
        band.background(frame);
        let mut painted = false;
        for (i, row) in block.rows.iter().enumerate() {
            let y = band.top + block.pad + i as i32 * block.row_height;
            if y >= band.top + band.height {
                break;
            }
            let x = band.left as f32 + (band.width as f32 - row.width) * 0.5;
            for glyph in &row.glyphs {
                if token.is_cancelled() {
                    return Err(ErrorKind::Interrupted.into());
                }
                let bounds = self
                    .glyphs
                    .glyph_raster_bounds(&glyph.params)
                    .map_err(|_| ErrorKind::Unsupported)?;
                let (w, h) = (bounds.size.width.0, bounds.size.height.0);
                if w == 0 || h == 0 {
                    continue;
                }
                if !(1..=1024).contains(&w) || !(1..=1024).contains(&h) {
                    return Err(ErrorKind::Unsupported.into());
                }
                *remaining = remaining
                    .checked_sub((w * h) as usize)
                    .ok_or(ErrorKind::Unsupported)?;
                let (size, bitmap) = self
                    .glyphs
                    .rasterize_glyph(&glyph.params, bounds)
                    .map_err(|_| ErrorKind::Unsupported)?;
                let origin = [
                    ((x + glyph.x).round() as i32).saturating_add(bounds.origin.x.0),
                    ((y as f32 + row.baseline + glyph.y).round() as i32)
                        .saturating_add(bounds.origin.y.0),
                ];
                let size = [size.width.0 as usize, size.height.0 as usize];
                let color = (!glyph.params.is_emoji).then_some(block.color);
                painted |= band.glyph(frame, origin, size, &bitmap, color)?;
            }
        }
        if !painted {
            return Err(ErrorKind::Unsupported.into());
        }
        Ok(())
    }
}

impl Block {
    fn shape(
        system: &WindowTextSystem,
        text: &str,
        family: &'static str,
        primary: bool,
        limits: [i32; 2],
        scale: f32,
        size: f32,
    ) -> io::Result<Self> {
        if text.is_empty() || text.len() > 16 * 1024 || !size.is_finite() {
            return Err(ErrorKind::Unsupported.into());
        }
        let pad = (scale * 3.).round() as i32;
        let side = (scale * 8.).round() as i32;
        let max_width = (limits[0] * 94 / 100 - 2 * side).max(1);
        let run = TextRun {
            len: text.len(),
            font: font(family),
            color: rgb(0xffffff).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let font_size = px(size);
        let shaped = system
            .shape_text(
                text.to_owned().into(),
                font_size,
                &[run],
                Some(px(max_width as f32)),
                None,
            )
            .map_err(|_| ErrorKind::Unsupported)?;
        let row_height = (size * 1.35).ceil() as i32;
        let mut rows = Vec::new();
        let mut count = 0;
        for line in &shaped {
            let raw = &line.unwrapped_layout;
            let baseline =
                (row_height as f32 + f32::from(raw.ascent) - f32::from(raw.descent)) * 0.5;
            let empty = || Row {
                baseline,
                ..Default::default()
            };
            let mut row = empty();
            let mut start = 0.;
            let mut wraps = line.wrap_boundaries.iter().peekable();
            for (i, run) in raw.runs.iter().enumerate() {
                for (j, glyph) in run.glyphs.iter().enumerate() {
                    count += 1;
                    if count > 4096 {
                        return Err(ErrorKind::Unsupported.into());
                    }
                    let x = f32::from(glyph.position.x);
                    if wraps
                        .peek()
                        .is_some_and(|b| b.run_ix == i && b.glyph_ix == j)
                    {
                        row.width = (x - start).max(0.);
                        rows.push(row);
                        row = empty();
                        start = x;
                        wraps.next();
                    }
                    row.glyphs.push(Glyph {
                        params: RenderGlyphParams {
                            font_id: run.font_id,
                            glyph_id: glyph.id,
                            font_size,
                            subpixel_variant: point(0, 0),
                            scale_factor: 1.,
                            is_emoji: glyph.is_emoji,
                            subpixel_rendering: false,
                            dilation: 0,
                        },
                        x: x - start,
                        y: f32::from(glyph.position.y),
                    });
                }
            }
            row.width = (f32::from(raw.width) - start).max(0.);
            rows.push(row);
        }
        let width = rows
            .iter()
            .map(|r| r.width.ceil() as i32)
            .max()
            .unwrap_or(0)
            .clamp(1, max_width)
            + 2 * side;
        let height = (rows.len() as i32 * row_height + 2 * pad).min(limits[1]);
        let color = if primary { [255; 3] } else { [183, 227, 255] };
        Ok(Self {
            rows,
            color,
            width,
            height,
            pad,
            row_height,
        })
    }
}
