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
        let (width, height) = if self.orientation >= 5 {
            (h, w)
        } else {
            (w, h)
        };
        let channels = self.raw.len() / count;
        if !(1..=4).contains(&channels) || channels * count != self.raw.len() {
            return Err(Error::Open);
        }
        let mut bgra = buffer(count * 4)?;
        for (y, row) in self.raw.chunks_exact(channels * w).enumerate() {
            if stop.is_cancelled() {
                return Err(Error::Closed);
            }
            for (x, pixel) in row.chunks_exact(channels).enumerate() {
                let (dx, dy) = match self.orientation {
                    2 => (w - 1 - x, y),
                    3 => (w - 1 - x, h - 1 - y),
                    4 => (x, h - 1 - y),
                    5 => (y, x),
                    6 => (h - 1 - y, x),
                    7 => (h - 1 - y, w - 1 - x),
                    8 => (y, w - 1 - x),
                    _ => (x, y),
                };
                let out = match *pixel {
                    [v] => [v, v, v, 255],
                    [v, a] => [v, v, v, a],
                    [r, g, b] => [b, g, r, 255],
                    [r, g, b, a] => [b, g, r, a],
                    _ => return Err(Error::Open),
                };
                let i = (dy * width + dx) * 4;
                bgra[i..i + 4].copy_from_slice(&out);
            }
        }
        Ok(Frame::Bgra {
            width: width as u32,
            height: height as u32,
            bgra,
        })
    }
}
