//! GIF and APNG patch coordinates are always in source space. Only the
//! delivered surface is oriented, after blending and before disposal.
use super::super::{Error, Frame, MAX_PIXELS, Pixels};
use super::{check, dimensions};
use iris_base::rt::CancelToken;

pub(in crate::worker) struct Patch<'a> {
    pub(in crate::worker) origin: (u32, u32),
    pub(in crate::worker) size: (u32, u32),
    pub(in crate::worker) channels: usize,
    pub(in crate::worker) stride: usize,
    pub(in crate::worker) bytes: &'a [u8],
    pub(in crate::worker) over: bool,
    pub(in crate::worker) dispose: png::DisposeOp,
}

impl Patch<'_> {
    pub(in crate::worker) fn render(
        self,
        canvas: &mut Pixels,
        backup: &mut Vec<u8>,
        stop: &CancelToken,
    ) -> Result<Frame, Error> {
        let (x, y) = self.origin;
        let (w, h) = self.size;
        let count = dimensions(self.size)?;
        let (row_w, src_row) = (w as usize, w as usize * self.channels);
        if x.checked_add(w).is_none_or(|v| v > canvas.size.0)
            || y.checked_add(h).is_none_or(|v| v > canvas.size.1)
            || !(1..=4).contains(&self.channels)
            || self.stride < src_row
            || self
                .stride
                .checked_mul((h as usize).saturating_sub(1))
                .and_then(|n| n.checked_add(src_row))
                .is_none_or(|min_len| self.bytes.len() < min_len)
        {
            return Err(Error::Open);
        }
        let save_prev = self.dispose == png::DisposeOp::Previous;
        if save_prev {
            let needed = count * 4;
            if needed > MAX_PIXELS * 4 {
                return Err(Error::ImageLimit);
            }
            backup.clear();
            if backup.capacity() < needed {
                backup
                    .try_reserve_exact(needed - backup.capacity())
                    .map_err(|_| Error::ImageLimit)?;
            }
        }
        let (width, stride) = (row_w * 4, canvas.size.0 as usize * 4);
        let first = y as usize * stride + x as usize * 4;
        for row in 0..h as usize {
            if row & 31 == 0 {
                check(stop)?;
            }
            let dst = &mut canvas.raw[first + row * stride..][..width];
            if save_prev {
                backup.extend_from_slice(dst);
            }
            let src = &self.bytes[row * self.stride..][..src_row];
            match (self.channels, self.over) {
                (4, false) => dst.copy_from_slice(src),
                (4, true) => {
                    for (&rgba, to) in src
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(dst.as_chunks_mut::<4>().0)
                    {
                        over(to, rgba);
                    }
                }
                (3, _) => {
                    for (&[r, g, b], to) in src
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .zip(dst.as_chunks_mut::<4>().0)
                    {
                        *to = [r, g, b, 255];
                    }
                }
                (2, is_over) => {
                    for (&[v, a], to) in src
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .zip(dst.as_chunks_mut::<4>().0)
                    {
                        if is_over {
                            over(to, [v, v, v, a]);
                        } else {
                            *to = [v, v, v, a];
                        }
                    }
                }
                (1, _) => {
                    for (&v, to) in src.iter().zip(dst.as_chunks_mut::<4>().0) {
                        *to = [v, v, v, 255];
                    }
                }
                _ => unreachable!(),
            }
        }
        let frame = canvas.frame(stop)?;
        if self.dispose != png::DisposeOp::None {
            for row in 0..h as usize {
                if row & 31 == 0 {
                    check(stop)?;
                }
                let dst = &mut canvas.raw[first + row * stride..][..width];
                if save_prev {
                    dst.copy_from_slice(&backup[row * width..(row + 1) * width]);
                } else {
                    dst.fill(0);
                }
            }
        }
        Ok(frame)
    }
}

#[inline]
fn over(dst: &mut [u8; 4], src: [u8; 4]) {
    if src[3] == 0 {
        return;
    }
    if src[3] == 255 || dst[3] == 0 {
        *dst = src;
        return;
    }
    let front = u32::from(src[3]) * 255;
    let back = u32::from(dst[3]) * (255 - u32::from(src[3]));
    let total = front + back;
    let half = total / 2;
    for c in 0..3 {
        dst[c] = ((u32::from(src[c]) * front + u32::from(dst[c]) * back + half) / total) as u8;
    }
    let t = total + 128;
    dst[3] = ((t + (t >> 8)) >> 8) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn alpha_is_straight_even_when_both_layers_are_translucent() {
        let mut color = [0, 0, 255, 128];
        over(&mut color, [255, 0, 0, 128]);
        assert_eq!(color, [170, 0, 85, 192]);
        over(&mut color, [0, 0, 0, 0]);
        assert_eq!(color, [170, 0, 85, 192]);
        for total in 0..=65_025_u32 {
            let t = total + 128;
            assert_eq!(((t + (t >> 8)) >> 8) as u8, ((total + 127) / 255) as u8);
        }
    }
}
