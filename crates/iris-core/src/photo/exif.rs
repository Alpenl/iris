//! Unified TIFF-formatted EXIF parser (orientation + camera/exposure summary).

use std::io::{Read, Seek, SeekFrom};

use super::containers::{ColourTag, Header, MAX_ICC};
use crate::text::is_bidi_format;

/// Lightweight EXIF summary extracted from file headers (no full decode).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExifSummary {
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub focal_length: Option<String>,
    pub focal_length_35mm: Option<u16>,
    pub aperture: Option<String>,
    pub exposure: Option<String>,
    pub exposure_bias: Option<String>,
    pub iso: Option<u32>,
    pub date_taken: Option<String>,
}

impl ExifSummary {
    pub fn is_empty(&self) -> bool {
        self.camera.is_none()
            && self.lens.is_none()
            && self.focal_length.is_none()
            && self.focal_length_35mm.is_none()
            && self.aperture.is_none()
            && self.exposure.is_none()
            && self.exposure_bias.is_none()
            && self.iso.is_none()
            && self.date_taken.is_none()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Orientation,
    CaptureTime,
    Summary,
    Image,
}

#[derive(Clone, Copy)]
struct Layout {
    little: bool,
    big: bool,
}

impl Layout {
    fn external_offset(self, offset: u64, length: usize) -> Option<u64> {
        offset.checked_add(length as u64)?;
        (offset >= if self.big { 16 } else { 8 }).then_some(offset)
    }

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
        r.seek(SeekFrom::Start(
            self.external_offset(offset, if self.big { 8 } else { 2 })?,
        ))
        .ok()?;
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
            let offset = self
                .layout
                .external_offset(self.layout.uint(self.field), out.len())?;
            r.seek(SeekFrom::Start(offset)).ok()?;
            r.read_exact(out).ok()?;
        }
        Some(())
    }

    // Cameras use both legacy ASCII fields containing UTF-8 bytes and the
    // explicit UTF-8 type introduced in Exif 3.0. Discard malformed fields.
    fn text_into<'a, R: Read + Seek>(
        self,
        r: &mut R,
        scratch: &'a mut [u8; 256],
    ) -> Option<&'a str> {
        let out = scratch.get_mut(..usize::try_from(self.count).ok()?)?;
        self.read(r, out)?;
        let text = std::str::from_utf8(out.split(|&b| b == 0).next()?).ok()?;
        if text
            .chars()
            .any(|c| c.is_control() || is_bidi_format(c) || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            return None;
        }
        let text = text.trim_start_matches('\u{feff}').trim();
        (!text.is_empty()).then_some(text)
    }

    fn text<R: Read + Seek>(self, r: &mut R) -> Option<String> {
        let mut scratch = [0; 256];
        self.text_into(r, &mut scratch).map(str::to_owned)
    }

    fn sensitivity(self) -> Option<u32> {
        let value = u32::try_from(self.integer()?).ok()?;
        // Exif PhotographicSensitivity saturates at SHORT_MAX (CIPA DC-008, Annex G).
        (value != 0 && value != u32::MAX && (self.ty != 3 || value < u32::from(u16::MAX)))
            .then_some(value)
    }

    fn rational<R: Read + Seek>(self, r: &mut R) -> Option<f64> {
        if self.count != 1 {
            return None;
        }
        let mut raw = [0; 8];
        self.read(r, &mut raw)?;
        let number = |bytes: &[u8]| {
            let bits = self.layout.uint(bytes) as u32;
            if self.ty == 10 {
                f64::from(bits as i32)
            } else {
                f64::from(bits)
            }
        };
        let num = number(&raw[..4]);
        let den = number(&raw[4..]);
        // Zero is a valid exposure compensation or APEX value. The direct
        // measures (seconds, f-number and focal length) require positive values.
        (den > 0.).then(|| num / den)
    }

    fn lens_measurement<R: Read + Seek>(self, r: &mut R) -> Option<f64> {
        self.rational(r).filter(|&v| v >= 0.05)
    }
}

fn equipment_name(make: Option<String>, model: Option<String>) -> Option<String> {
    match (make, model) {
        (Some(make), Some(model))
            if !model
                .get(..make.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(&make)) =>
        {
            Some(format!("{make} {model}"))
        }
        (_, Some(model)) => Some(model),
        (make, None) => make,
    }
}

fn valid_offset(offset: &str) -> bool {
    let Ok([sign, h1, h2, colon, m1, m2]) = <[u8; 6]>::try_from(offset.as_bytes()) else {
        return false;
    };
    matches!(sign, b'+' | b'-')
        && colon == b':'
        && [h1, h2, m1, m2].iter().all(u8::is_ascii_digit)
        && m1 <= b'5'
        && [h1, h2, m1, m2] <= *b"1400"
}

fn decimal(value: f64, precision: usize) -> String {
    let mut text = format!("{value:.precision$}");
    while text.ends_with('0') && !text.ends_with(".0") {
        text.pop();
    }
    text
}

fn exposure_bias(value: f64) -> Option<String> {
    if value.abs() > 99.99 {
        return None;
    }
    let hundredths = (value * 100.).round();
    if hundredths == 0. {
        return Some("0".into());
    }
    let signed = format!("{:+.2}", hundredths / 100.);
    Some(
        signed
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned(),
    )
}

// Limit computed APEX fallbacks to the range of an equivalent unsigned
// TIFF rational before exponentiation, including very long exposures.
fn apex_power(exponent: f64) -> Option<f64> {
    (exponent.abs() < 32.).then(|| exponent.exp2())
}

/// Chronological EXIF key. Apply an explicit OffsetTimeOriginal, otherwise
/// compare the camera's clock as-is, independent of this machine's time zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CaptureTime {
    seconds: i64,
    nanos: u32,
}

// Only DateTimeOriginal identifies capture. IFD0 DateTime (0x0132) describes
// file modification, and DateTimeDigitized can refer to a later scan.
fn parse_capture_time(value: &str) -> Option<CaptureTime> {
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
    let february = 28 + u16::from(leap);
    let months = [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let month = usize::from(number(5..7)?.checked_sub(1)?);
    let day = number(8..10)?;
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if year == 0
        || !(1..=*months.get(month)?).contains(&day)
        || hour >= 24
        || minute >= 60
        || second >= 60
    {
        return None;
    }
    // Count completed Gregorian years, months and days from 0001-01-01.
    let y = i64::from(year - 1);
    let days = y * 365 + y / 4 - y / 100
        + y / 400
        + i64::from(months[..month].iter().sum::<u16>() + day - 1);
    let seconds = days * 86_400 + i64::from(hour) * 3600 + i64::from(minute * 60 + second);
    Some(CaptureTime { seconds, nanos: 0 })
}

fn capture_time(value: String) -> Option<(String, CaptureTime)> {
    parse_capture_time(&value).map(|time| (value, time))
}

fn parse_subsec_nanos(digits: &str) -> Option<u32> {
    if digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(digits.parse::<u32>().ok()? * 10u32.pow(9 - digits.len() as u32))
}

fn parse_offset_seconds(zone: &str) -> Option<i64> {
    if !valid_offset(zone) {
        return None;
    }
    let minutes = zone[1..3].parse::<i64>().ok()? * 60 + zone[4..].parse::<i64>().ok()?;
    let sign = if zone.starts_with('-') { -1 } else { 1 };
    Some(sign * minutes * 60)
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
    if mode == Mode::CaptureTime {
        let mut sub_ifd = None;
        for bytes in entries.chunks_exact(layout.entry_size()) {
            let e = layout.entry(bytes);
            if e.tag == 0x8769 {
                sub_ifd = e.integer();
                break;
            }
        }
        if let Some(sub_entries) = sub_ifd.and_then(|off| layout.directory(r, off, 128)) {
            let mut time = None;
            let mut subsec_nanos = None;
            let mut offset_secs = None;
            let mut scratch = [0u8; 256];
            for bytes in sub_entries.chunks_exact(layout.entry_size()) {
                let e = layout.entry(bytes);
                match (e.tag, e.ty) {
                    (0x9003, 2) => {
                        time = e.text_into(r, &mut scratch).and_then(parse_capture_time);
                    }
                    (0x9011, 2) => {
                        offset_secs = e.text_into(r, &mut scratch).and_then(parse_offset_seconds);
                    }
                    (0x9291, 2) => {
                        subsec_nanos = e.text_into(r, &mut scratch).and_then(parse_subsec_nanos);
                    }
                    _ => {}
                }
            }
            if let Some(mut ct) = time {
                if let Some(nanos) = subsec_nanos {
                    ct.nanos = nanos;
                }
                if let Some(delta) = offset_secs {
                    ct.seconds -= delta;
                }
                h.capture_time = Some(ct);
            }
        }
        return Some(());
    }
    let mut summary = ExifSummary::default();
    let (mut make, mut model, mut sub_ifd, mut icc) = (None, None, None, None);
    let (mut width, mut height) = (None, None);
    // A TIFF-based RAW may put a small preview in IFD0. Keep its dimensions
    // for metadata, but never authorize that preview as the original image.
    let mut primary = mode == Mode::Image && !layout.big;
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
            (254, _) => primary &= e.integer() == Some(0), // NewSubfileType
            (255, _) => primary &= e.integer() == Some(1), // SubfileType
            (330 | 50706, _) => primary = false,           // SubIFDs or DNGVersion
            (256, _) => width = e.integer().and_then(|v| u32::try_from(v).ok()),
            (257, _) => height = e.integer().and_then(|v| u32::try_from(v).ok()),
            (34675, 1 | 7) if mode == Mode::Image && (1..=MAX_ICC as u64).contains(&e.count) => {
                icc = Some(e)
            }
            (34675, _) => primary = false,
            (0x010f, 2 | 129) => make = e.text(r),
            (0x0110, 2 | 129) => model = e.text(r),
            (0x8769, _) => sub_ifd = e.integer(),
            _ => {}
        }
    }
    if mode == Mode::Image {
        h.size = width.zip(height);
    }
    summary.camera = equipment_name(make, model);
    if let Some(entries) = sub_ifd.and_then(|off| layout.directory(r, off, 128)) {
        let (mut iso_speed, mut sensitivity_type, mut sos, mut rei) = (None, None, None, None);
        let (mut shutter_apex, mut aperture_apex) = (None, None);
        let (mut original, mut subsecond, mut offset, mut lens_make) = (None, None, None, None);
        for bytes in entries.chunks_exact(layout.entry_size()) {
            let e = layout.entry(bytes);
            match (e.tag, e.ty) {
                (0x829a, 5) => {
                    summary.exposure = e.rational(r).filter(|v| *v > 0.).map(format_exposure)
                }
                (0x829d, 5) => {
                    summary.aperture = e
                        .lens_measurement(r)
                        .map(|v| format!("f/{}", decimal(v, 2)))
                }
                (0x8827, 3 | 4) => summary.iso = e.sensitivity(),
                (0x8830, 3) => sensitivity_type = e.integer(),
                (0x8831, 4) => sos = e.sensitivity(),
                (0x8832, 4) => rei = e.sensitivity(),
                (0x8833, 4) => iso_speed = e.sensitivity(),
                (0x9003, 2) => original = e.text(r).and_then(capture_time),
                (0x9011, 2) => offset = e.text(r).filter(|v| valid_offset(v)),
                (0x9201, 10) => shutter_apex = e.rational(r),
                (0x9202, 5) => aperture_apex = e.rational(r),
                (0x9204, 10) => summary.exposure_bias = e.rational(r).and_then(exposure_bias),
                (0x920a, 5) => {
                    summary.focal_length = e.lens_measurement(r).map(|v| {
                        let value = decimal(v, 2);
                        format!("{}mm", value.trim_end_matches(".0"))
                    })
                }
                (0x9291, 2) => {
                    subsecond = e
                        .text(r)
                        .filter(|v| v.len() <= 9 && v.bytes().all(|b| b.is_ascii_digit()))
                }
                (0xa405, 3) => {
                    summary.focal_length_35mm = e.integer().filter(|v| *v > 0).map(|v| v as u16)
                }
                (0xa433, 2 | 129) => lens_make = e.text(r),
                (0xa434, 2 | 129) => summary.lens = e.text(r),
                _ => {}
            }
        }
        // Use an alternate sensitivity only if SensitivityType identifies it
        // unambiguously. Do not guess from the other camera metering fields.
        summary.iso = iso_speed.or(summary.iso).or(match sensitivity_type {
            Some(1) => sos,
            Some(2) => rei,
            _ => None,
        });
        summary.lens = equipment_name(lens_make, summary.lens);
        if summary.exposure.is_none() {
            summary.exposure = shutter_apex
                .and_then(|v| apex_power(-v))
                .map(format_exposure);
        }
        if summary.aperture.is_none() {
            summary.aperture = aperture_apex
                .and_then(|v| apex_power(v / 2.))
                .map(|v| format!("f/{v:.1}"));
        }
        if let Some((mut date, mut time)) = original {
            if let Some(digits) = subsecond {
                time.nanos = parse_subsec_nanos(&digits)?;
                date.push('.');
                date.push_str(&digits);
            }
            if let Some(zone) = offset {
                time.seconds -= parse_offset_seconds(&zone)?;
                date.push(' ');
                date.push_str(&zone);
            }
            summary.date_taken = Some(date);
            h.capture_time = Some(time);
        }
    }
    if !summary.is_empty() {
        h.exif = Some(summary);
    }
    if let Some(e) = icc {
        let mut profile = vec![0; e.count as usize];
        e.read(r, &mut profile)?;
        h.colour = Some(ColourTag::Icc(profile));
    }
    h.primary_tiff = primary && h.size.is_some();
    Some(())
}

fn format_exposure(s: f64) -> String {
    debug_assert!(s.is_finite() && s > 0.0);
    // Compare both display forms in seconds. A small error in the reciprocal
    // can hide several milliseconds near half a second.
    let nearest = (1.0 / s).round();
    let decimal_seconds = (s * 1000.0).round() / 1000.0;
    if nearest >= 2.0 && (s - 1.0 / nearest).abs() <= (s - decimal_seconds).abs() {
        format!("1/{nearest:.0}s")
    } else {
        format!("{}s", decimal(s, 3))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{Entry, Layout, format_exposure};

    #[test]
    fn shutter_speed_formats_sub_second_stops_accurately() {
        assert_eq!(format_exposure(1.0 / 1000.0), "1/1000s");
        assert_eq!(format_exposure(1.0 / 125.0), "1/125s");
        assert_eq!(format_exposure(1.0 / 3.0), "1/3s");
        assert_eq!(format_exposure(0.3), "0.3s");
        assert_eq!(format_exposure(0.375), "0.375s");
        assert_eq!(format_exposure(1.25), "1.25s");
        assert_eq!(format_exposure(0.4), "0.4s");
        assert_eq!(format_exposure(0.49), "0.49s");
        assert_eq!(format_exposure(0.5), "1/2s");
        assert_eq!(format_exposure(0.51), "0.51s");
        assert_eq!(format_exposure(0.6), "0.6s");
        assert_eq!(format_exposure(0.8), "0.8s");
        assert_eq!(format_exposure(1.0), "1.0s");
        assert_eq!(format_exposure(2.5), "2.5s");
    }

    #[test]
    fn exif_text_rejects_bidi_format_controls() {
        let bytes = [b'A', 0xd8, 0x9c, 0]; // U+061C between visible characters.
        let entry = Entry {
            layout: Layout {
                little: true,
                big: false,
            },
            tag: 0x010f,
            ty: 2,
            count: bytes.len() as u64,
            field: &bytes,
        };
        assert!(entry.text(&mut Cursor::new(Vec::<u8>::new())).is_none());
    }
}
