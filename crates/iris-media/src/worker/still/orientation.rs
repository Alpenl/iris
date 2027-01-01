use super::{CancelToken, Error, Frame, Pixels, buffer, pixel_count, tiff::TiffHeader};

pub(super) fn read(data: Option<&[u8]>) -> u8 {
    data.and_then(ifd0).unwrap_or(1)
}

fn ifd0(data: &[u8]) -> Option<u8> {
    let bytes = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
    let hdr = TiffHeader::parse(bytes)?;
    let dir = bytes.get(hdr.first_ifd..)?;
    let count = usize::from(hdr.u16(*dir.first_chunk()?));
    for e in dir.get(2..2 + count.checked_mul(12)?)?.as_chunks::<12>().0 {
        if hdr.u16([e[0], e[1]]) == 0x112
            && hdr.u16([e[2], e[3]]) == 3
            && hdr.u32([e[4], e[5], e[6], e[7]]) == 1
        {
            let v = hdr.u16([e[8], e[9]]);
            return (1..=8).contains(&v).then_some(v as u8);
        }
    }
    None
}

impl Pixels {
    pub(super) fn full_size(&self) -> Option<(u32, u32)> {
        self.reduced_from.map(|(w, h)| {
            if self.orientation >= 5 {
                (h, w)
            } else {
                (w, h)
            }
        })
    }

    pub(in crate::worker) fn into_frame(mut self, stop: &CancelToken) -> Result<Frame, Error> {
        let count = pixel_count(self.size)?;
        let w = self.size.0 as usize;
        // Zero-allocation in-place fast path for 4-channel RGBA across orientations 1..=4.
        if self.orientation < 5 && self.raw.len() == count * 4 {
            if stop.is_cancelled() {
                return Err(Error::Closed);
            }
            let (flip_x, flip_y) = (
                matches!(self.orientation, 2 | 3),
                matches!(self.orientation, 3 | 4),
            );
            if flip_y && !flip_x {
                let row_bytes = w * 4;
                let mut rest = self.raw.as_mut_slice();
                while rest.len() >= 2 * row_bytes {
                    if stop.is_cancelled() {
                        return Err(Error::Closed);
                    }
                    let (top, tail) = rest.split_at_mut(row_bytes);
                    let (mid, bottom) = tail.split_at_mut(tail.len() - row_bytes);
                    top.swap_with_slice(bottom);
                    rest = mid;
                }
            } else if flip_x && flip_y {
                self.raw.as_chunks_mut::<4>().0.reverse();
            } else if flip_x {
                for (y, row) in self
                    .raw
                    .as_chunks_mut::<4>()
                    .0
                    .chunks_exact_mut(w)
                    .enumerate()
                {
                    if y & 63 == 0 && stop.is_cancelled() {
                        return Err(Error::Closed);
                    }
                    row.reverse();
                }
            }
            for (i, chunk) in self
                .raw
                .as_chunks_mut::<4>()
                .0
                .chunks_mut(16_384)
                .enumerate()
            {
                if i & 3 == 0 && stop.is_cancelled() {
                    return Err(Error::Closed);
                }
                for px in chunk {
                    let [r, g, b, a] = *px;
                    *px = [b, g, r, a];
                }
            }
            return Ok(Frame::Bgra {
                width: self.size.0,
                height: self.size.1,
                bgra: self.raw,
            });
        }
        self.frame(stop)
    }

    pub(in crate::worker) fn frame(&self, stop: &CancelToken) -> Result<Frame, Error> {
        let count = pixel_count(self.size)?;
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let transpose = self.orientation >= 5;
        let (width, height) = if transpose { (h, w) } else { (w, h) };
        let channels = self.raw.len() / count;
        if !(1..=4).contains(&channels) || channels * count != self.raw.len() {
            return Err(Error::Open);
        }
        if !transpose {
            let mut bgra = Vec::new();
            bgra.try_reserve_exact(count * 4)
                .map_err(|_| Error::ImageLimit)?;
            let (flip_x, flip_y) = (
                matches!(self.orientation, 2 | 3),
                matches!(self.orientation, 3 | 4),
            );
            // Stack-chunked L1-resident conversion when unflipped (zero scratch alloc).
            if !flip_x && !flip_y {
                let mut block = [[0_u8; 4]; 1024];
                for (i, src) in self.raw.chunks(1024 * channels).enumerate() {
                    if i & 15 == 0 && stop.is_cancelled() {
                        return Err(Error::Closed);
                    }
                    let n = src.len() / channels;
                    convert_row(src, &mut block[..n], channels, false);
                    bgra.extend_from_slice(block[..n].as_flattened());
                }
            } else {
                let stride = channels * w;
                let mut out_row = vec![[0_u8; 4]; width];
                for dy in 0..h {
                    if stop.is_cancelled() {
                        return Err(Error::Closed);
                    }
                    let sy = if flip_y { h - 1 - dy } else { dy };
                    convert_row(
                        &self.raw[sy * stride..(sy + 1) * stride],
                        &mut out_row,
                        channels,
                        flip_x,
                    );
                    bgra.extend_from_slice(out_row.as_flattened());
                }
            }
            Ok(Frame::Bgra {
                width: width as u32,
                height: height as u32,
                bgra,
            })
        } else {
            let mut bgra = buffer(count * 4)?;
            let (flip_x, flip_y) = (
                matches!(self.orientation, 6 | 7),
                matches!(self.orientation, 7 | 8),
            );
            transpose_tiled(
                &self.raw,
                bgra.as_chunks_mut::<4>().0,
                (w, h),
                channels,
                flip_x,
                flip_y,
                stop,
            )?;
            Ok(Frame::Bgra {
                width: width as u32,
                height: height as u32,
                bgra,
            })
        }
    }
}

#[inline]
fn convert_row(row: &[u8], out: &mut [[u8; 4]], channels: usize, flip_x: bool) {
    match channels {
        1 => {
            for (&v, o) in row.iter().zip(out.iter_mut()) {
                *o = [v, v, v, 255];
            }
        }
        2 => {
            for (&[v, a], o) in row.as_chunks::<2>().0.iter().zip(out.iter_mut()) {
                *o = [v, v, v, a];
            }
        }
        3 => {
            for (&[r, g, b], o) in row.as_chunks::<3>().0.iter().zip(out.iter_mut()) {
                *o = [b, g, r, 255];
            }
        }
        4 => {
            for (&[r, g, b, a], o) in row.as_chunks::<4>().0.iter().zip(out.iter_mut()) {
                *o = [b, g, r, a];
            }
        }
        _ => unreachable!(),
    }
    if flip_x {
        out.reverse();
    }
}

fn transpose_tiled(
    raw: &[u8],
    dst: &mut [[u8; 4]],
    (w, h): (usize, usize),
    channels: usize,
    flip_x: bool,
    flip_y: bool,
    stop: &CancelToken,
) -> Result<(), Error> {
    const TILE: usize = 32;
    const STRIDE: usize = TILE + 1;
    let mut tile = [[0_u8; 4]; TILE * STRIDE];
    let mut line = [[0_u8; 4]; TILE];
    for sy0 in (0..h).step_by(TILE) {
        if stop.is_cancelled() {
            return Err(Error::Closed);
        }
        let th = (h - sy0).min(TILE);
        let dst_col0 = if flip_x { h - sy0 - th } else { sy0 };
        for sx0 in (0..w).step_by(TILE) {
            let tw = (w - sx0).min(TILE);
            let dst_row0 = if flip_y { w - sx0 - tw } else { sx0 };
            for dy in 0..th {
                let s = ((sy0 + dy) * w + sx0) * channels;
                convert_row(
                    &raw[s..s + tw * channels],
                    &mut line[..tw],
                    channels,
                    flip_y,
                );
                let col = if flip_x { th - 1 - dy } else { dy };
                for (r, &px) in line[..tw].iter().enumerate() {
                    tile[r * STRIDE + col] = px;
                }
            }
            for r in 0..tw {
                let start = (dst_row0 + r) * h + dst_col0;
                dst[start..start + th].copy_from_slice(&tile[r * STRIDE..r * STRIDE + th]);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiled_orientation_matches_reference_for_all_orientations_and_channels() {
        let (stop, w, h) = (CancelToken::new(), 73usize, 51usize);
        for ch in 1..=4usize {
            let raw: Vec<u8> = (0..w * h * ch)
                .map(|i| ((i * 41 + 7) & 0xFF) as u8)
                .collect();
            for orient in 1..=8u8 {
                let (ew, eh) = if orient >= 5 { (h, w) } else { (w, h) };
                let mut exp = vec![0u8; w * h * 4];
                for y in 0..h {
                    for x in 0..w {
                        let (dx, dy) = match orient {
                            2 => (w - 1 - x, y),
                            3 => (w - 1 - x, h - 1 - y),
                            4 => (x, h - 1 - y),
                            5 => (y, x),
                            6 => (h - 1 - y, x),
                            7 => (h - 1 - y, w - 1 - x),
                            8 => (y, w - 1 - x),
                            _ => (x, y),
                        };
                        let out = match raw[(y * w + x) * ch..(y * w + x + 1) * ch] {
                            [v] => [v, v, v, 255],
                            [v, a] => [v, v, v, a],
                            [r, g, b] => [b, g, r, 255],
                            [r, g, b, a] => [b, g, r, a],
                            _ => unreachable!(),
                        };
                        exp[(dy * ew + dx) * 4..][..4].copy_from_slice(&out);
                    }
                }
                for use_into in [false, true] {
                    let px = Pixels {
                        size: (w as u32, h as u32),
                        reduced_from: None,
                        orientation: orient,
                        raw: raw.clone(),
                    };
                    let f = if use_into {
                        px.into_frame(&stop)
                    } else {
                        px.frame(&stop)
                    }
                    .unwrap();
                    let (width, height, bgra) = match f {
                        Frame::Bgra {
                            width,
                            height,
                            bgra,
                        } => (width, height, bgra),
                        #[cfg(target_os = "macos")]
                        Frame::Surface(_) => panic!("expected Bgra"),
                    };
                    assert_eq!(
                        (width as usize, height as usize, bgra.as_slice()),
                        (ew, eh, exp.as_slice())
                    );
                }
            }
        }
    }
}
