//! Inspect only classic TIFF image directories and explicit JPEG ranges.
//! Never scan arbitrary sensor bytes for a marker or parse private MakerNotes.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};

const IFD_LIMIT: usize = 16;
const MAX_STRIPS: u32 = 2048;
const MAX_JPEG: u32 = 16 << 20;

#[derive(Debug, Clone, Copy)]
pub(super) struct Jpeg {
    pub offset: u32,
    pub bytes: u32,
    pub declared: Option<(u32, u32)>,
}

#[derive(Debug)]
pub(super) struct Raw {
    pub size: (u32, u32),
    pub orientation: u16,
    pub jpeg: Option<Jpeg>,
    #[cfg(target_os = "macos")]
    pub direct: bool,
}

struct Tiff<R> {
    input: R,
    len: u64,
    little: bool,
}

#[derive(Clone, Copy)]
struct Tag {
    ty: u16,
    count: u32,
    value: [u8; 4],
}

type Directory = BTreeMap<u16, Tag>;

impl<R: Read + Seek> Tiff<R> {
    fn short(&self, data: &[u8]) -> u16 {
        let bytes = [data[0], data[1]];
        if self.little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    }

    fn long(&self, data: &[u8]) -> u32 {
        let bytes = [data[0], data[1], data[2], data[3]];
        if self.little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    }

    fn read(&mut self, offset: u32, n: usize) -> Option<Vec<u8>> {
        if offset < 8 || u64::from(offset) + n as u64 > self.len {
            return None;
        }
        self.input.seek(SeekFrom::Start(offset.into())).ok()?;
        let mut bytes = vec![0; n];
        self.input.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }

    fn values(&mut self, tag: Tag, limit: u32) -> Option<Vec<u32>> {
        if !(1..=limit).contains(&tag.count) {
            return None;
        }
        let stride = match tag.ty {
            3 => 2,
            4 | 13 => 4,
            _ => return None,
        };
        let n = tag.count as usize * stride;
        let bytes = if n <= 4 {
            tag.value[..n].to_vec()
        } else {
            self.read(self.long(&tag.value), n)?
        };
        Some(
            bytes
                .chunks_exact(stride)
                .map(|chunk| {
                    if stride == 2 {
                        u32::from(self.short(chunk))
                    } else {
                        self.long(chunk)
                    }
                })
                .collect(),
        )
    }

    fn scalar(&self, dir: &Directory, key: u16) -> Option<u32> {
        let tag = dir.get(&key)?;
        match (tag.ty, tag.count) {
            (3, 1) => Some(self.short(&tag.value).into()),
            (4, 1) => Some(self.long(&tag.value)),
            _ => None,
        }
    }

    fn directory(&mut self, pos: u32, todo: &mut Vec<u32>) -> Option<Directory> {
        let n = self.read(pos, 2)?;
        let count = self.short(&n) as usize;
        if !(1..=512).contains(&count) {
            return None;
        }
        let body = self.read(pos.checked_add(2)?, 12 * count + 4)?;
        let mut dir = Directory::new();
        for rec in body.as_chunks::<12>().0 {
            let key = self.short(rec);
            let tag = Tag {
                ty: self.short(&rec[2..]),
                count: self.long(&rec[4..]),
                value: rec[8..12].try_into().ok()?,
            };
            let bytes_per_item = match tag.ty {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                _ => return None,
            };
            let len = u64::from(tag.count) * bytes_per_item;
            if len > 4 {
                let offset = self.long(&tag.value);
                if offset < 8 || u64::from(offset) + len > self.len {
                    return None;
                }
            }
            if dir.insert(key, tag).is_some() {
                return None;
            }
        }
        if let Some(tag) = dir.get(&330) {
            todo.extend(self.values(*tag, IFD_LIMIT as u32)?);
        }
        let next = self.long(&body[12 * count..]);
        if next != 0 {
            todo.push(next);
        }
        Some(dir)
    }

    fn camera(&mut self, dir: &Directory, ext: &str, signature: &[u8]) -> Option<()> {
        if ext != "dng" && dir.contains_key(&50706) {
            return None;
        }
        match ext {
            "dng" => {
                let version = dir.get(&50706)?;
                (version.ty == 1 && version.count == 4 && version.value[0] == 1).then_some(())
            }
            "cr2" => (&signature[8..12] == b"CR\x02\0").then_some(()),
            "nef" | "arw" => {
                let make = dir.get(&271)?;
                if make.ty != 2 || !(5..=128).contains(&make.count) {
                    return None;
                }
                let bytes = self.read(self.long(&make.value), make.count as usize)?;
                let brand = if ext == "nef" { "NIKON" } else { "SONY" };
                let name = std::str::from_utf8(&bytes).ok()?.trim_end_matches('\0');
                name.split_whitespace()
                    .next()?
                    .eq_ignore_ascii_case(brand)
                    .then_some(())
            }
            _ => None,
        }
    }

    fn range_ok(&self, start: u32, n: u32) -> bool {
        start >= 8 && n > 0 && u64::from(start) + u64::from(n) <= self.len
    }

    fn sensor(&mut self, dir: &Directory, size: (u32, u32)) -> Option<Vec<(u32, u32)>> {
        let (starts, lengths) = if dir.contains_key(&324) {
            (324, 325)
        } else {
            (273, 279)
        };
        let offsets = self.values(*dir.get(&starts)?, MAX_STRIPS)?;
        let sizes = self.values(*dir.get(&lengths)?, MAX_STRIPS)?;
        if offsets.len() != sizes.len() {
            return None;
        }
        let mut ranges: Vec<_> = offsets.into_iter().zip(sizes).collect();
        ranges.sort_unstable();
        let mut end = 0;
        let mut total = 0;
        for &(start, n) in &ranges {
            if u64::from(start) < end || !self.range_ok(start, n) {
                return None;
            }
            end = u64::from(start) + u64::from(n);
            total += u64::from(n);
        }
        if self.scalar(dir, 259).unwrap_or(1) == 1 {
            let depths = self.values(*dir.get(&258)?, 4)?;
            if depths.len() != self.scalar(dir, 277).unwrap_or(1) as usize
                || !depths.iter().all(|n| (1..=32).contains(n))
            {
                return None;
            }
            let bits: u32 = depths.iter().sum();
            if total * 8 < u64::from(size.0) * u64::from(size.1) * u64::from(bits) {
                return None;
            }
        }
        Some(ranges)
    }
}

fn valid_size((w, h): (u32, u32)) -> bool {
    w > 0 && h > 0 && w.max(h) <= 16_384 && u64::from(w) * u64::from(h) <= 100_000_000
}

pub(super) fn inspect(mut input: impl Read + Seek, ext: &str) -> Option<Raw> {
    let len = input.seek(SeekFrom::End(0)).ok()?;
    input.rewind().ok()?;
    let mut head = [0; 16];
    input.read_exact(&mut head).ok()?;
    let little = match &head[..4] {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let mut t = Tiff { input, len, little };
    let root = t.long(&head[4..]);
    let mut todo = vec![root];
    let mut seen = Vec::new();
    let mut orientation = 1;
    let mut sensor = None;
    let mut candidates = Vec::new();
    #[cfg(target_os = "macos")]
    let mut direct = false;
    #[cfg(target_os = "macos")]
    let mut other_pixels = 0;
    while let Some(pos) = todo.pop() {
        if seen.contains(&pos) || seen.len() >= IFD_LIMIT {
            return None;
        }
        seen.push(pos);
        let dir = t.directory(pos, &mut todo)?;
        if seen.len() + todo.len() > IFD_LIMIT {
            return None;
        }
        if pos == root {
            t.camera(&dir, ext, &head)?;
            if dir.contains_key(&274) {
                orientation = u16::try_from(t.scalar(&dir, 274)?).ok()?;
                if !(1..=8).contains(&orientation) {
                    return None;
                }
            }
        }
        let size = if dir.contains_key(&256) || dir.contains_key(&257) {
            let dims = (t.scalar(&dir, 256)?, t.scalar(&dir, 257)?);
            Some(valid_size(dims).then_some(dims)?)
        } else {
            None
        };
        let reduced = t.scalar(&dir, 254).unwrap_or(0) & 1 != 0;
        let photo = t.scalar(&dir, 262);
        let sensor_plane = matches!(photo, Some(32803 | 34892));
        #[cfg(target_os = "macos")]
        if !sensor_plane || reduced {
            // Even with ImageAlways, ImageIO can open a DNG as ordinary
            // TIFF and return the first IFD. Equal-sized previews would
            // pass our dimension check and be mislabelled as sensor data.
            other_pixels = other_pixels.max(size.map_or(u32::MAX, |(w, h)| w * h));
        }
        if sensor_plane {
            // CFA / LinearRaw. Never treat a compressed sensor as a JPEG.
            if !reduced {
                if ext == "cr2" && t.long(&head[12..]) != pos {
                    return None;
                }
                let stored = size?;
                let ranges = t.sensor(&dir, stored)?;
                #[cfg(target_os = "macos")]
                {
                    // Limit full ImageIO demosaicing to small, uncompressed
                    // 16-bit Bayer DNGs whose complete strip we can account for.
                    direct = ext == "dng"
                        && photo == Some(32803)
                        && len <= 32 << 20
                        && t.scalar(&dir, 259) == Some(1)
                        && t.scalar(&dir, 258) == Some(16)
                        && t.scalar(&dir, 277) == Some(1)
                        && dir.contains_key(&273)
                        && stored.0.max(stored.1) <= 8192
                        && stored.0 * stored.1 <= 8 << 20
                        && ranges.len() == 1
                        && ranges[0].1 == stored.0 * stored.1 * 2;
                }
                if sensor.replace((stored, ranges)).is_some() {
                    return None;
                }
            }
            continue;
        }
        if ext == "dng" && !reduced {
            continue;
        }
        let (offset, bytes) = if dir.contains_key(&513) || dir.contains_key(&514) {
            (t.scalar(&dir, 513)?, t.scalar(&dir, 514)?)
        } else if matches!(photo, Some(2 | 6))
            && matches!(t.scalar(&dir, 259), Some(6 | 7))
            && let Some(pair) = t.scalar(&dir, 273).zip(t.scalar(&dir, 279))
        {
            pair
        } else {
            continue;
        };
        if !t.range_ok(offset, bytes) {
            return None;
        }
        if (4..=MAX_JPEG).contains(&bytes) {
            candidates.push(Jpeg {
                offset,
                bytes,
                declared: size,
            });
        }
    }
    let (size, ranges) = sensor?;
    let jpeg = candidates
        .into_iter()
        .filter(|j| {
            ranges.iter().all(|&(o, n)| {
                u64::from(j.offset) + u64::from(j.bytes) <= u64::from(o)
                    || u64::from(o) + u64::from(n) <= u64::from(j.offset)
            })
        })
        .max_by_key(|j| (j.declared.map_or(0, |(w, h)| w * h), j.bytes));
    Some(Raw {
        size,
        orientation,
        jpeg,
        #[cfg(target_os = "macos")]
        direct: direct && other_pixels < size.0 * size.1,
    })
}
