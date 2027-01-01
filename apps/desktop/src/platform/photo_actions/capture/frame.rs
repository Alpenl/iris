use iris_base::rt::CancelToken;
use std::io::{self, ErrorKind};

pub(super) struct Raster {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bgra: Vec<u8>,
}

pub(super) fn span(width: usize, height: usize, stride: usize) -> Option<usize> {
    if !(1..=4096).contains(&width)
        || !(1..=4096).contains(&height)
        || width * height > 3840 * 2160
        || !(width * 4..=65536).contains(&stride)
    {
        return None;
    }
    Some(stride * (height - 1) + width * 4)
}

impl Raster {
    /// The source is top-down and opaque. The software renderer already
    /// baked in both orientations. Native surfaces only bake in the file's.
    pub(super) fn copy(
        bytes: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        rotation: u16,
        mirrors: (bool, bool),
        cancel: &CancelToken,
    ) -> io::Result<Self> {
        let length = span(width, height, stride).ok_or(ErrorKind::InvalidData)?;
        if bytes.len() < length || !matches!(rotation, 0 | 90 | 180 | 270) {
            return Err(ErrorKind::InvalidData.into());
        }
        Self::rows(width, height, rotation, mirrors, cancel, |row| {
            &bytes[row * stride..row * stride + width * 4]
        })
    }

    pub(super) fn rows<'a>(
        width: usize,
        height: usize,
        rotation: u16,
        mirrors: (bool, bool),
        cancel: &CancelToken,
        line_at: impl Fn(usize) -> &'a [u8],
    ) -> io::Result<Self> {
        if span(width, height, width.saturating_mul(4)).is_none()
            || !matches!(rotation, 0 | 90 | 180 | 270)
        {
            return Err(ErrorKind::InvalidData.into());
        }
        if cancel.is_cancelled() {
            return Err(ErrorKind::Interrupted.into());
        }
        let (w, h) = if matches!(rotation, 90 | 270) {
            (height, width)
        } else {
            (width, height)
        };
        let mut bgra = Vec::new();
        bgra.try_reserve_exact(w * h * 4)
            .map_err(io::Error::other)?;
        bgra.resize(w * h * 4, 0);
        for row in 0..height {
            if cancel.is_cancelled() {
                return Err(ErrorKind::Interrupted.into());
            }
            let line = line_at(row);
            if line.len() != width * 4 {
                return Err(ErrorKind::InvalidData.into());
            }
            if rotation == 0 && !mirrors.0 {
                let y = if mirrors.1 { h - 1 - row } else { row };
                let dest = &mut bgra[y * w * 4..(y + 1) * w * 4];
                let (s8, s_rem) = line.as_chunks::<8>();
                let (d8, d_rem) = dest.as_chunks_mut::<8>();
                for (d, &s) in d8.iter_mut().zip(s8) {
                    *d = (u64::from_le_bytes(s) | 0xFF00_0000_FF00_0000).to_le_bytes();
                }
                if let ([b0, b1, b2, _], [d0, d1, d2, d3]) = (s_rem, d_rem) {
                    (*d0, *d1, *d2, *d3) = (*b0, *b1, *b2, 255);
                }
                continue;
            }
            let dst_px = bgra.as_chunks_mut::<4>().0;
            // Hoist affine start index and stride step outside the per-column loop.
            let map_pt = |col: usize| -> usize {
                let (x, y) = match rotation {
                    90 => (height - 1 - row, col),
                    180 => (width - 1 - col, height - 1 - row),
                    270 => (row, width - 1 - col),
                    _ => (col, row),
                };
                let x = if mirrors.0 { w - 1 - x } else { x };
                let y = if mirrors.1 { h - 1 - y } else { y };
                y * w + x
            };
            let start = map_pt(0) as isize;
            let step = if width > 1 {
                map_pt(1) as isize - start
            } else {
                0
            };
            let mut idx = start;
            for &pixel in line.as_chunks::<4>().0 {
                dst_px[idx as usize] = [pixel[0], pixel[1], pixel[2], 255];
                idx += step;
            }
        }
        Ok(Self {
            width: w as u32,
            height: h as u32,
            bgra,
        })
    }
}

pub(super) fn crop_size(w: u32, h: u32, viewport: [f32; 2]) -> Option<(u32, u32)> {
    let [x, y] = viewport;
    if w == 0 || h == 0 || !x.is_finite() || !y.is_finite() || x < 1. || y < 1. {
        return None;
    }
    let ratio = f64::from(x) / f64::from(y);
    let (fw, fh) = (f64::from(w), f64::from(h));
    Some(if fw / fh > ratio {
        ((fh * ratio).round().clamp(1., fw) as u32, h)
    } else {
        (w, (fw / ratio).round().clamp(1., fh) as u32)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_stride_rotation_and_mirror_are_applied_exactly_once() {
        // 123 / 456 with padding not belonging to any pixel.
        let bytes = [
            1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 94, 95, 96, 97, 4, 0, 0, 0, 5, 0, 0, 0, 6, 0, 0, 0,
        ];
        for (rotation, mirrors, width, order) in [
            (0, (false, false), 3, [1, 2, 3, 4, 5, 6]),
            (90, (false, false), 2, [4, 1, 5, 2, 6, 3]),
            (90, (true, false), 2, [1, 4, 2, 5, 3, 6]),
            (180, (false, true), 3, [3, 2, 1, 6, 5, 4]),
            (270, (false, false), 2, [3, 6, 2, 5, 1, 4]),
            (0, (false, true), 3, [4, 5, 6, 1, 2, 3]),
        ] {
            let image =
                Raster::copy(&bytes, 3, 2, 16, rotation, mirrors, &CancelToken::new()).unwrap();
            assert_eq!((image.width, image.height), (width, 6 / width));
            assert_eq!(
                image
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| p[0])
                    .collect::<Vec<_>>(),
                order
            );
            assert!(image.bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        }
    }

    #[test]
    fn no_partial_or_over_budget_reads_after_revocation() {
        assert_eq!(span(3840, 2160, 15360), Some(3840 * 2160 * 4));
        assert_eq!(span(4096, 4096, 16384), None);
        assert_eq!(span(2, 3, 7), None);
        assert_eq!(span(1, 1, usize::MAX), None);
        let token = CancelToken::new();
        assert!(Raster::copy(&[1, 2, 3], 1, 1, 4, 0, (false, false), &token).is_err());
        assert!(Raster::copy(&[1, 2, 3, 4], 1, 1, 4, 45, (false, false), &token).is_err());
        token.cancel();
        assert!(Raster::copy(&[1, 2, 3, 4], 1, 1, 4, 0, (false, false), &token).is_err());
    }

    #[test]
    fn revoking_an_in_progress_read_stops_before_the_next_source_row() {
        let input = [21, 84, 240, 0, 200, 30, 60, 127];
        for rotation in [0, 90] {
            let token = CancelToken::new();
            let rows = std::cell::Cell::new(0);
            let result = Raster::rows(2, 3, rotation, (false, false), &token, |row| {
                assert_eq!(row, rows.get());
                rows.set(row + 1);
                if row == 1 {
                    token.cancel();
                }
                &input
            });
            assert!(matches!(result, Err(e) if e.kind() == ErrorKind::Interrupted));
            assert_eq!(rows.get(), 2);
        }
    }

    #[test]
    fn fill_crop_follows_the_visible_center_without_upscaling() {
        assert_eq!(crop_size(1280, 720, [400., 400.]), Some((720, 720)));
        assert_eq!(crop_size(720, 1280, [1600., 900.]), Some((720, 405)));
        assert_eq!(crop_size(1280, 720, [f32::NAN, 10.]), None);
    }
}
