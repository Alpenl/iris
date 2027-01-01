use super::frame::Raster;
use std::io::{self, ErrorKind};

const BG_DIM_LUT: [u8; 256] = {
    let mut lut = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        lut[i] = ((i as u32 * (255 - 191) + 127) / 255) as u8;
        i += 1;
    }
    lut
};

#[derive(Clone, Copy)]
pub(super) struct Band {
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) width: i32,
    pub(super) height: i32,
}

#[inline]
fn blend_pixel(pixel: &mut [u8; 4], ink: [u8; 3], alpha: u8) {
    if alpha == 255 {
        *pixel = [ink[0], ink[1], ink[2], 255];
        return;
    }
    let a = u32::from(alpha);
    let inv = 255 - a;
    pixel[0] = ((u32::from(pixel[0]) * inv + u32::from(ink[0]) * a + 127) / 255) as u8;
    pixel[1] = ((u32::from(pixel[1]) * inv + u32::from(ink[1]) * a + 127) / 255) as u8;
    pixel[2] = ((u32::from(pixel[2]) * inv + u32::from(ink[2]) * a + 127) / 255) as u8;
    pixel[3] = 255;
}

impl Band {
    /// Overflow-safe intersection of `self` with `0..frame_w` × `0..frame_h`.
    fn clipped(self, frame_w: u32, frame_h: u32) -> Option<(usize, usize, usize, usize)> {
        if self.width <= 0 || self.height <= 0 {
            return None;
        }
        let fw = i64::from(frame_w);
        let fh = i64::from(frame_h);
        let x0 = i64::from(self.left).max(0);
        let y0 = i64::from(self.top).max(0);
        let x1 = (i64::from(self.left) + i64::from(self.width)).min(fw);
        let y1 = (i64::from(self.top) + i64::from(self.height)).min(fh);
        (x0 < x1 && y0 < y1).then_some((x0 as usize, y0 as usize, x1 as usize, y1 as usize))
    }

    pub(super) fn background(self, frame: &mut Raster) {
        let Some((x0, y0, x1, y1)) = self.clipped(frame.width, frame.height) else {
            return;
        };
        let stride = frame.width as usize;
        let pixels = frame.bgra.as_chunks_mut::<4>().0;
        for y in y0..y1 {
            for p in &mut pixels[y * stride + x0..y * stride + x1] {
                *p = [
                    BG_DIM_LUT[p[0] as usize],
                    BG_DIM_LUT[p[1] as usize],
                    BG_DIM_LUT[p[2] as usize],
                    255,
                ];
            }
        }
    }

    pub(super) fn glyph(
        self,
        frame: &mut Raster,
        origin: [i32; 2],
        size: [usize; 2],
        data: &[u8],
        ink: Option<[u8; 3]>,
    ) -> io::Result<bool> {
        let [w, h] = size;
        let channels = if ink.is_some() { 1 } else { 4 };
        if w > 1024 || h > 1024 || data.len() != w * h * channels {
            return Err(ErrorKind::InvalidData.into());
        }
        let Some((bx0, by0, bx1, by1)) = self.clipped(frame.width, frame.height) else {
            return Ok(false);
        };
        let (ox, oy) = (i64::from(origin[0]), i64::from(origin[1]));
        let c0 = (bx0 as i64 - ox).max(0) as usize;
        let r0 = (by0 as i64 - oy).max(0) as usize;
        let c1 = (bx1 as i64 - ox).clamp(0, w as i64) as usize;
        let r1 = (by1 as i64 - oy).clamp(0, h as i64) as usize;
        if c0 >= c1 || r0 >= r1 {
            return Ok(false);
        }
        let stride = frame.width as usize;
        let pixels = frame.bgra.as_chunks_mut::<4>().0;
        let mut painted = false;
        for row in r0..r1 {
            let fy = (oy + row as i64) as usize;
            let dst_row = &mut pixels[fy * stride..fy * stride + stride];
            for col in c0..c1 {
                let (color, alpha) = match ink {
                    Some(color) => (color, data[row * w + col]),
                    None => {
                        let base = (row * w + col) * 4;
                        ([data[base], data[base + 1], data[base + 2]], data[base + 3])
                    }
                };
                if alpha != 0 {
                    blend_pixel(&mut dst_row[(ox + col as i64) as usize], color, alpha);
                    painted = true;
                }
            }
        }
        Ok(painted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_band(left: i32, top: i32, width: i32, height: i32) -> Band {
        Band {
            left,
            top,
            width,
            height,
        }
    }

    #[test]
    fn overlay_does_not_mutate_unselected_pixels_or_the_original_frame() {
        let raw = vec![255; 4 * 3 * 4];
        let mut output = Raster {
            width: 4,
            height: 3,
            bgra: raw.clone(),
        };
        let band = mk_band(1, 1, 2, 1);
        band.background(&mut output);
        assert!(
            band.glyph(
                &mut output,
                [0, 1],
                [3, 1],
                &[255, 255, 0],
                Some([183, 227, 255])
            )
            .unwrap()
        );
        assert_eq!(&output.bgra[20..28], &[183, 227, 255, 255, 64, 64, 64, 255]);
        assert_eq!(
            (&output.bgra[..20], &output.bgra[28..]),
            (&raw[..20], &raw[28..])
        );
        assert!(raw.iter().all(|v| *v == 255));
    }

    #[test]
    fn color_glyphs_extreme_band_coordinates_and_invalid_masks_stay_safe() {
        let mut output = Raster {
            width: 2,
            height: 2,
            bgra: vec![0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255],
        };
        let band = mk_band(0, 0, 1, 1);
        assert!(
            band.glyph(&mut output, [0, 0], [1, 1], &[22, 144, 204, 128], None)
                .unwrap()
        );
        assert_eq!(&output.bgra[..4], &[11, 72, 102, 255]);
        assert!(
            band.glyph(&mut output, [0, 0], [2, 1], &[255; 4], None)
                .is_err()
        );
        assert!(
            !band
                .glyph(&mut output, [-1, 0], [1, 1], &[255], Some([255; 3]))
                .unwrap()
        );
        let extreme = mk_band(i32::MAX - 2, 0, 100, i32::MAX);
        extreme.background(&mut output);
        assert!(
            !extreme
                .glyph(&mut output, [i32::MAX, 0], [1, 1], &[255], Some([1, 2, 3]))
                .unwrap()
        );
    }

    #[test]
    #[ignore]
    fn bench_capture_pixels_blend_rotate_4k() {
        use crate::platform::photo_actions::pixels;
        use iris_base::rt::CancelToken;
        use std::{hint::black_box as bb, time::Instant};

        let (w, h) = (3840usize, 2160usize);
        let src = vec![0x5Au8; w * h * 4];
        let t = Instant::now();
        for _ in 0..5 {
            bb(pixels::rgba(w as u32, h as u32, &src).unwrap());
        }
        println!("pixels_rgba_4k_x5: {:?}", t.elapsed());

        let mut frame = Raster {
            width: w as u32,
            height: h as u32,
            bgra: src.clone(),
        };
        let band = mk_band(160, 1760, 3520, 240);
        let t = Instant::now();
        for _ in 0..20 {
            band.background(&mut frame);
            bb(&frame.bgra);
        }
        println!("subtitle_band_4k_x20: {:?}", t.elapsed());

        let cancel = CancelToken::new();
        let t = Instant::now();
        for rot in [0u16, 90, 180, 270] {
            bb(Raster::copy(&src, w, h, w * 4, rot, (false, false), &cancel).unwrap());
        }
        println!("raster_copy_4_rotations_4k: {:?}", t.elapsed());
    }
}
