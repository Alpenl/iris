//! GIF and APNG patch coordinates are always in source space. Only the
//! delivered surface is oriented, after blending and before disposal.
use super::super::{Error, Frame, Pixels, buffer};
use super::{check, dimensions};
use iris_base::rt::CancelToken;

pub(super) struct Patch<'a> {
    pub(super) origin: (u32, u32),
    pub(super) size: (u32, u32),
    pub(super) channels: usize,
    pub(super) stride: usize,
    pub(super) bytes: &'a [u8],
    pub(super) over: bool,
    pub(super) dispose: png::DisposeOp,
}

impl Patch<'_> {
    pub(super) fn render(self, canvas: &mut Pixels, stop: &CancelToken) -> Result<Frame, Error> {
        let (x, y) = self.origin;
        let (w, h) = self.size;
        let count = dimensions(self.size)?;
        if x.checked_add(w).is_none_or(|v| v > canvas.size.0)
            || y.checked_add(h).is_none_or(|v| v > canvas.size.1)
            || !(1..=4).contains(&self.channels)
            || self.stride < w as usize * self.channels
        {
            return Err(Error::Open);
        }
        let mut backup = if self.dispose == png::DisposeOp::Previous {
            buffer(count * 4)?
        } else {
            Vec::new()
        };
        let width = w as usize * 4;
        let stride = canvas.size.0 as usize * 4;
        let first = y as usize * stride + x as usize * 4;
        for row in 0..h as usize {
            check(stop)?;
            let offset = first + row * stride;
            let dst = &mut canvas.raw[offset..offset + width];
            if !backup.is_empty() {
                backup[row * width..(row + 1) * width].copy_from_slice(dst);
            }
            let offset = row * self.stride;
            let src = self
                .bytes
                .get(offset..offset + w as usize * self.channels)
                .ok_or(Error::Open)?;
            for (from, to) in src
                .chunks_exact(self.channels)
                .zip(dst.as_chunks_mut::<4>().0)
            {
                let rgba = match *from {
                    [v] => [v, v, v, 255],
                    [v, a] => [v, v, v, a],
                    [r, g, b] => [r, g, b, 255],
                    [r, g, b, a] => [r, g, b, a],
                    _ => return Err(Error::Open),
                };
                if self.over {
                    over(to, rgba);
                } else {
                    *to = rgba;
                }
            }
        }
        let frame = canvas.frame(stop)?;
        if self.dispose != png::DisposeOp::None {
            for row in 0..h as usize {
                check(stop)?;
                let offset = first + row * stride;
                let dst = &mut canvas.raw[offset..offset + width];
                if backup.is_empty() {
                    dst.fill(0);
                } else {
                    dst.copy_from_slice(&backup[row * width..(row + 1) * width]);
                }
            }
        }
        Ok(frame)
    }
}

fn over(dst: &mut [u8; 4], src: [u8; 4]) {
    if src[3] == 0 {
        return;
    }
    if src[3] == 255 || dst[3] == 0 {
        *dst = src;
        return;
    }
    // Straight-alpha output. Keep alpha at full precision until the final
    // division so faint colors don't become opaque or develop dark edges.
    let front = u32::from(src[3]) * 255;
    let back = u32::from(dst[3]) * (255 - u32::from(src[3]));
    let total = front + back;
    for channel in 0..3 {
        dst[channel] = ((u32::from(src[channel]) * front
            + u32::from(dst[channel]) * back
            + total / 2)
            / total) as u8;
    }
    dst[3] = ((total + 127) / 255) as u8;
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
    }
}
