use super::{CancelToken, Error, Frame, Pixels, buffer, pixel_count};

pub(super) fn read(data: Option<&[u8]>) -> u8 {
    data.and_then(ifd0).unwrap_or(1)
}

// The orientation is one inline SHORT in the main TIFF directory. Never
// chase thumbnail offsets or linked directories. Invalid tags are optional.
fn ifd0(data: &[u8]) -> Option<u8> {
    let bytes = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
    let little = match bytes.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let short = |b| {
        if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    };
    let long = |b| {
        if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    };
    let offset = long(bytes.get(4..8)?.try_into().ok()?) as usize;
    if offset < 8 {
        return None;
    }
    let directory = bytes.get(offset..)?;
    let count = short(directory.get(..2)?.try_into().ok()?) as usize;
    for entry in directory.get(2..2 + count * 12)?.as_chunks::<12>().0 {
        if short(entry[..2].try_into().ok()?) == 0x112
            && short(entry[2..4].try_into().ok()?) == 3
            && long(entry[4..8].try_into().ok()?) == 1
        {
            let orientation = short(entry[8..10].try_into().ok()?);
            return (1..=8).contains(&orientation).then_some(orientation as u8);
        }
    }
    None
}

impl Pixels {
    /// Displayed size of the source, only when these pixels were reduced.
    pub(super) fn full_size(&self) -> Option<(u32, u32)> {
        self.reduced_from.map(|(w, h)| {
            if self.orientation >= 5 {
                (h, w)
            } else {
                (w, h)
            }
        })
    }

    pub(super) fn into_frame(self, stop: &CancelToken) -> Result<Frame, Error> {
        self.frame(stop)
    }

    pub(super) fn frame(&self, stop: &CancelToken) -> Result<Frame, Error> {
        let count = pixel_count(self.size)?;
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let transpose = self.orientation >= 5;
        let (width, height) = if transpose { (h, w) } else { (w, h) };
        let channels = self.raw.len() / count;
        if !(1..=4).contains(&channels) || channels * count != self.raw.len() {
            return Err(Error::Open);
        }
        let mut bgra = buffer(count * 4)?;
        let dst = bgra.as_chunks_mut::<4>().0;
        if !transpose {
            let flip_x = matches!(self.orientation, 2 | 3);
            let flip_y = matches!(self.orientation, 3 | 4);
            for (y, row) in self.raw.chunks_exact(channels * w).enumerate() {
                if stop.is_cancelled() {
                    return Err(Error::Closed);
                }
                let dy = if flip_y { h - 1 - y } else { y };
                let out_row = &mut dst[dy * width..(dy + 1) * width];
                convert_row(row, out_row, channels, flip_x);
            }
        } else {
            // Orientations 5..=8 map (x, y) -> (dx, dy) with axes swapped:
            //   5: (y, x)           6: (h-1-y, x)
            //   7: (h-1-y, w-1-x)   8: (y, w-1-x)
            let flip_x = matches!(self.orientation, 6 | 7);
            let flip_y = matches!(self.orientation, 7 | 8);
            transpose_tiled(&self.raw, dst, (w, h), channels, flip_x, flip_y, stop)?;
        }
        Ok(Frame::Bgra {
            width: width as u32,
            height: height as u32,
            bgra,
        })
    }
}

#[inline]
fn convert_row(row: &[u8], out: &mut [[u8; 4]], channels: usize, flip_x: bool) {
    match (channels, flip_x) {
        (1, false) => {
            for (&v, o) in row.iter().zip(out.iter_mut()) {
                *o = [v, v, v, 255];
            }
        }
        (1, true) => {
            for (&v, o) in row.iter().zip(out.iter_mut().rev()) {
                *o = [v, v, v, 255];
            }
        }
        (2, false) => {
            for (&[v, a], o) in row.as_chunks::<2>().0.iter().zip(out.iter_mut()) {
                *o = [v, v, v, a];
            }
        }
        (2, true) => {
            for (&[v, a], o) in row.as_chunks::<2>().0.iter().zip(out.iter_mut().rev()) {
                *o = [v, v, v, a];
            }
        }
        (3, false) => {
            for (&[r, g, b], o) in row.as_chunks::<3>().0.iter().zip(out.iter_mut()) {
                *o = [b, g, r, 255];
            }
        }
        (3, true) => {
            for (&[r, g, b], o) in row.as_chunks::<3>().0.iter().zip(out.iter_mut().rev()) {
                *o = [b, g, r, 255];
            }
        }
        (4, false) => {
            for (&[r, g, b, a], o) in row.as_chunks::<4>().0.iter().zip(out.iter_mut()) {
                *o = [b, g, r, a];
            }
        }
        (4, true) => {
            for (&[r, g, b, a], o) in row.as_chunks::<4>().0.iter().zip(out.iter_mut().rev()) {
                *o = [b, g, r, a];
            }
        }
        _ => unreachable!(),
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
    let mut tile = [[0_u8; 4]; TILE * TILE];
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
                let sy = sy0 + dy;
                let src_start = (sy * w + sx0) * channels;
                convert_row(
                    &raw[src_start..src_start + tw * channels],
                    &mut line[..tw],
                    channels,
                    flip_y,
                );
                let col = if flip_x { th - 1 - dy } else { dy };
                for (r, &px) in line[..tw].iter().enumerate() {
                    tile[r * TILE + col] = px;
                }
            }
            for r in 0..tw {
                let start = (dst_row0 + r) * h + dst_col0;
                dst[start..start + th].copy_from_slice(&tile[r * TILE..r * TILE + th]);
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
        let stop = CancelToken::new();
        // Dimensions cross the 32x32 tile boundary on both axes.
        let (w, h) = (73usize, 51usize);
        for channels in 1..=4usize {
            let raw: Vec<u8> = (0..w * h * channels)
                .map(|i| ((i * 41 + 7) & 0xFF) as u8)
                .collect();
            for orient in 1..=8u8 {
                let (ew, eh) = if orient >= 5 { (h, w) } else { (w, h) };
                let mut expected = vec![0u8; w * h * 4];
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
                        let px = &raw[(y * w + x) * channels..(y * w + x + 1) * channels];
                        let out = match *px {
                            [v] => [v, v, v, 255],
                            [v, a] => [v, v, v, a],
                            [r, g, b] => [b, g, r, 255],
                            [r, g, b, a] => [b, g, r, a],
                            _ => unreachable!(),
                        };
                        let i = (dy * ew + dx) * 4;
                        expected[i..i + 4].copy_from_slice(&out);
                    }
                }
                let pixels = Pixels {
                    size: (w as u32, h as u32),
                    reduced_from: None,
                    orientation: orient,
                    raw: raw.clone(),
                };
                let (width, height, bgra) = match pixels.frame(&stop).unwrap() {
                    Frame::Bgra {
                        width,
                        height,
                        bgra,
                    } => (width, height, bgra),
                    #[cfg(target_os = "macos")]
                    _ => panic!("expected Bgra frame"),
                };
                assert_eq!((width as usize, height as usize), (ew, eh));
                assert_eq!(bgra, expected, "ch={channels} orient={orient}");
            }
        }
    }
}
