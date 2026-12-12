//! Unified TIFF-formatted EXIF parser (orientation + camera/exposure summary).

use std::io::{Read, Seek, SeekFrom};

use super::containers::{ColourTag, Header, MAX_ICC};

/// Lightweight EXIF summary extracted from file headers (no full decode).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExifSummary {
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub focal_length: Option<String>,
    pub aperture: Option<String>,
    pub exposure: Option<String>,
    pub iso: Option<u32>,
    pub date_taken: Option<String>,
}

impl ExifSummary {
    pub fn is_empty(&self) -> bool {
        self.camera.is_none()
            && self.lens.is_none()
            && self.focal_length.is_none()
            && self.aperture.is_none()
            && self.exposure.is_none()
            && self.iso.is_none()
            && self.date_taken.is_none()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Orientation,
    Summary,
    Image,
}

#[derive(Clone, Copy)]
struct Layout {
    little: bool,
    big: bool,
}

impl Layout {
    fn uint(self, bytes: &[u8]) -> u64 {
        let mut word = [0; 8];
        if self.little {
            word[..bytes.len()].copy_from_slice(bytes);
            u64::from_le_bytes(word)
        } else {
            word[8 - bytes.len()..].copy_from_slice(bytes);
            u64::from_be_bytes(word)
        }
    }

    fn directory<R: Read + Seek>(self, r: &mut R, offset: u64, limit: u64) -> Option<Vec<u8>> {
        r.seek(SeekFrom::Start(offset)).ok()?;
        let mut count = [0; 8];
        let count = &mut count[..if self.big { 8 } else { 2 }];
        r.read_exact(count).ok()?;
        let n = self.uint(count).min(limit) as usize;
        let mut entries = vec![0; n * self.entry_size()];
        // Keep complete entries at the end of a partial prefix as well.
        let mut used = 0;
        while used < entries.len() {
            match r.read(&mut entries[used..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => used += n,
            }
        }
        entries.truncate(used);
        Some(entries)
    }

    fn entry_size(self) -> usize {
        if self.big { 20 } else { 12 }
    }

    fn entry(self, bytes: &[u8]) -> Entry<'_> {
        let value_at = if self.big { 12 } else { 8 };
        Entry {
            layout: self,
            tag: self.uint(&bytes[..2]) as u16,
            ty: self.uint(&bytes[2..4]) as u16,
            count: self.uint(&bytes[4..value_at]),
            field: &bytes[value_at..],
        }
    }
}

#[derive(Clone, Copy)]
struct Entry<'a> {
    layout: Layout,
    tag: u16,
    ty: u16,
    count: u64,
    field: &'a [u8],
}

impl Entry<'_> {
    fn integer(self) -> Option<u64> {
        if self.count != 1 {
            return None;
        }
        let width = match self.ty {
            3 => 2,
            4 | 13 => 4,
            16 | 18 => 8,
            _ => return None,
        };
        Some(self.layout.uint(self.field.get(..width)?))
    }

    fn read<R: Read + Seek>(self, r: &mut R, out: &mut [u8]) -> Option<()> {
        if let Some(inline) = self.field.get(..out.len()) {
            out.copy_from_slice(inline);
        } else {
            r.seek(SeekFrom::Start(self.layout.uint(self.field))).ok()?;
            r.read_exact(out).ok()?;
        }
        Some(())
    }

    fn ascii<R: Read + Seek>(self, r: &mut R) -> Option<String> {
        let mut scratch = [0; 256];
        let out = scratch.get_mut(..usize::try_from(self.count).ok()?)?;
        self.read(r, out)?;
        let text = std::str::from_utf8(out.split(|&b| b == 0).next()?).ok()?;
        if text.chars().any(char::is_control) {
            return None;
        }
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    fn sensitivity(self) -> Option<u32> {
        let value = u32::try_from(self.integer()?).ok()?;
        // Exif PhotographicSensitivity saturates at SHORT_MAX (CIPA DC-008, Annex G).
        (value != 0 && (self.ty != 3 || value < u32::from(u16::MAX))).then_some(value)
    }

    fn rational<R: Read + Seek>(self, r: &mut R) -> Option<f64> {
        if self.count != 1 {
            return None;
        }
        let mut raw = [0; 8];
        self.read(r, &mut raw)?;
        let num = self.layout.uint(&raw[..4]);
        let den = self.layout.uint(&raw[4..]);
        (num != 0 && den != 0).then(|| num as f64 / den as f64)
    }

    // At one decimal place, smaller values would show up as f/0.0 or 0mm.
    // Shutter speeds use reciprocal notation and must keep small fractions.
    fn lens_measurement<R: Read + Seek>(self, r: &mut R) -> Option<f64> {
        self.rational(r).filter(|&v| v >= 0.05)
    }
}

// Only DateTimeOriginal identifies capture. IFD0 DateTime (0x0132) describes
// file modification, and DateTimeDigitized can refer to a later scan.
fn capture_time(value: String) -> Option<String> {
    if value.len() != 19
        || !value.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 | 13 | 16 => b == b':',
            10 => b == b' ',
            _ => b.is_ascii_digit(),
        })
    {
        return None;
    }
    let number = |range: std::ops::Range<usize>| value[range].parse::<u16>().ok();
    let year = number(0..4)?;
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match number(5..7)? {
        2 => 28 + u16::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    (year != 0
        && (1..=days).contains(&number(8..10)?)
        && number(11..13)? < 24
        && number(14..16)? < 60
        && number(17..19)? < 60)
        .then_some(value)
}

/// All offsets are relative to the start of this TIFF stream, including embedded EXIF.
pub(super) fn tiff<R: Read + Seek>(r: &mut R, h: &mut Header, mode: Mode) -> Option<()> {
    let mut head = [0; 8];
    r.read_exact(&mut head).ok()?;
    let little = match &head[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let mut layout = Layout { little, big: false };
    let ifd = match layout.uint(&head[2..4]) {
        42 => layout.uint(&head[4..]),
        43 if layout.uint(&head[4..6]) == 8 && head[6..] == [0, 0] => {
            layout.big = true;
            r.read_exact(&mut head).ok()?;
            layout.uint(&head)
        }
        _ => return None,
    };
    let entries = layout.directory(r, ifd, 4096)?;
    let mut summary = ExifSummary::default();
    let (mut make, mut model, mut sub_ifd, mut icc) = (None, None, None, None);
    let (mut width, mut height) = (None, None);
    for bytes in entries.chunks_exact(layout.entry_size()) {
        let e = layout.entry(bytes);
        if e.tag == 0x0112
            && let Some(v @ 1..=8) = e.integer()
        {
            h.exif_orientation = Some(v as u16);
            if mode == Mode::Orientation {
                return Some(());
            }
        }
        if mode == Mode::Orientation {
            continue;
        }
        match (e.tag, e.ty) {
            (256, _) => width = e.integer().and_then(|v| u32::try_from(v).ok()),
            (257, _) => height = e.integer().and_then(|v| u32::try_from(v).ok()),
            (34675, 1 | 7) if mode == Mode::Image && (1..=MAX_ICC as u64).contains(&e.count) => {
                icc = Some(e)
            }
            (0x010f, 2) => make = e.ascii(r),
            (0x0110, 2) => model = e.ascii(r),
            (0x8769, _) => sub_ifd = e.integer(),
            _ => {}
        }
    }
    if mode == Mode::Image {
        h.size = width.zip(height);
    }
    summary.camera = match (make, model) {
        (Some(make), Some(model))
            if !model
                .get(..make.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(&make)) =>
        {
            Some(format!("{make} {model}"))
        }
        (_, Some(model)) => Some(model),
        (make, None) => make,
    };
    if let Some(entries) = sub_ifd.and_then(|off| layout.directory(r, off, 128)) {
        let mut iso_speed = None;
        for bytes in entries.chunks_exact(layout.entry_size()) {
            let e = layout.entry(bytes);
            match (e.tag, e.ty) {
                (0x829a, 5) => summary.exposure = e.rational(r).map(format_exposure),
                (0x829d, 5) => {
                    summary.aperture = e.lens_measurement(r).map(|v| format!("f/{v:.1}"))
                }
                (0x8827, 3 | 4) => summary.iso = e.sensitivity(),
                (0x8833, 4) => iso_speed = e.sensitivity(),
                (0x9003, 2) => summary.date_taken = e.ascii(r).and_then(capture_time),
                (0x920a, 5) => {
                    summary.focal_length = e.lens_measurement(r).map(|v| {
                        if (v - v.round()).abs() < 0.05 {
                            format!("{v:.0}mm")
                        } else {
                            format!("{v:.1}mm")
                        }
                    })
                }
                (0xa434, 2) => summary.lens = e.ascii(r),
                _ => {}
            }
        }
        summary.iso = iso_speed.or(summary.iso);
    }
    if !summary.is_empty() {
        h.exif = Some(summary);
    }
    if let Some(e) = icc {
        let mut profile = vec![0; e.count as usize];
        e.read(r, &mut profile)?;
        h.colour = Some(ColourTag::Icc(profile));
    }
    Some(())
}

fn format_exposure(s: f64) -> String {
    debug_assert!(s.is_finite() && s > 0.0);
    if s >= 1.0 {
        return format!("{s:.1}s");
    }
    let recip = 1.0 / s;
    let nearest = recip.round();
    if s >= 0.4 && !(nearest >= 2.0 && (recip - nearest).abs() < 0.05) {
        format!("{s:.1}s")
    } else {
        format!("1/{nearest:.0}s")
    }
}

#[cfg(test)]
mod tests {
    use super::format_exposure;

    #[test]
    fn shutter_speed_formats_sub_second_stops_accurately() {
        assert_eq!(format_exposure(1.0 / 1000.0), "1/1000s");
        assert_eq!(format_exposure(1.0 / 125.0), "1/125s");
        assert_eq!(format_exposure(1.0 / 3.0), "1/3s");
        assert_eq!(format_exposure(0.4), "0.4s");
        assert_eq!(format_exposure(0.5), "1/2s");
        assert_eq!(format_exposure(0.6), "0.6s");
        assert_eq!(format_exposure(0.8), "0.8s");
        assert_eq!(format_exposure(1.0), "1.0s");
        assert_eq!(format_exposure(2.5), "2.5s");
    }
}
