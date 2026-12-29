use super::frame::Raster;
use std::io::{self, ErrorKind};

#[derive(Clone, Copy)]
pub(super) struct Band {
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) width: i32,
    pub(super) height: i32,
}

fn blend(pixel: &mut [u8], ink: [u8; 3], alpha: u8) {
    let a = u32::from(alpha);
    for (dst, src) in pixel[..3].iter_mut().zip(ink) {
        *dst = ((u32::from(*dst) * (255 - a) + u32::from(src) * a + 127) / 255) as u8;
    }
    pixel[3] = 255;
}

impl Band {
    fn paint(self, frame: &mut Raster, point: [i32; 2], ink: [u8; 3], alpha: u8) -> bool {
        let [x, y] = point;
        if x < 0
            || y < 0
            || x < self.left
            || y < self.top
            || x >= self.left + self.width
            || y >= self.top + self.height
            || x as u32 >= frame.width
            || y as u32 >= frame.height
            || alpha == 0
        {
            return false;
        }
        let offset = (y as usize * frame.width as usize + x as usize) * 4;
        blend(&mut frame.bgra[offset..offset + 4], ink, alpha);
        true
    }

    pub(super) fn background(self, frame: &mut Raster) {
        for y in self.top..self.top + self.height {
            for x in self.left..self.left + self.width {
                self.paint(frame, [x, y], [0; 3], 191);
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
        let mut painted = false;
        for row in 0..h {
            for column in 0..w {
                let i = (row * w + column) * channels;
                let (color, alpha) = match ink {
                    Some(color) => (color, data[i]),
                    None => ([data[i], data[i + 1], data[i + 2]], data[i + 3]),
                };
                let p = [
                    origin[0].saturating_add(column as i32),
                    origin[1].saturating_add(row as i32),
                ];
                painted |= self.paint(frame, p, color, alpha);
            }
        }
        Ok(painted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_does_not_mutate_unselected_pixels_or_the_original_frame() {
        let raw = vec![255; 4 * 3 * 4];
        let mut output = Raster {
            width: 4,
            height: 3,
            bgra: raw.clone(),
        };
        let band = Band {
            left: 1,
            top: 1,
            width: 2,
            height: 1,
        };
        band.background(&mut output);
        let ink = [183, 227, 255];
        assert!(
            band.glyph(&mut output, [0, 1], [3, 1], &[255, 255, 0], Some(ink))
                .unwrap()
        );
        assert_eq!(&output.bgra[20..24], &[183, 227, 255, 255]);
        assert_eq!(&output.bgra[24..28], &[64, 64, 64, 255]);
        assert_eq!(output.bgra[..20], raw[..20]);
        assert_eq!(output.bgra[28..], raw[28..]);
        assert!(raw.iter().all(|v| *v == 255));
    }

    #[test]
    fn color_glyphs_are_bgra_and_invalid_masks_never_index_outside_their_rows() {
        let mut output = Raster {
            width: 1,
            height: 1,
            bgra: vec![0, 0, 0, 255],
        };
        let band = Band {
            left: 0,
            top: 0,
            width: 1,
            height: 1,
        };
        assert!(
            band.glyph(&mut output, [0, 0], [1, 1], &[22, 144, 204, 128], None)
                .unwrap()
        );
        assert_eq!(output.bgra, [11, 72, 102, 255]);
        assert!(
            band.glyph(&mut output, [0, 0], [2, 1], &[255; 4], None)
                .is_err()
        );
        assert!(
            !band
                .glyph(&mut output, [-1, 0], [1, 1], &[255], Some([255; 3]))
                .unwrap()
        );
    }
}
