//! Tiny reader for our integer Intel fixture only. Unsupported layouts fail.
use super::{Picture, Sample};

pub(super) struct Capture<'a> {
    samples: &'a [u8],
    start_ms: i64,
    step_ms: i64,
    scale: f32,
}

fn short(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn float(bytes: &[u8], offset: usize) -> Option<f32> {
    Some(f32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

impl<'a> Capture<'a> {
    pub(super) fn decode(bytes: &'a [u8]) -> Option<Self> {
        if bytes.get(..2)? != [2, 80]
            || short(bytes, 2)? != 4
            || short(bytes, 4)? != 0
            || short(bytes, 16)? != 3
            || short(bytes, 18)? != 0
        {
            return None;
        }
        let first = short(bytes, 6)?;
        let frames = short(bytes, 8)?.checked_sub(first)?.checked_add(1)?;
        let scale = float(bytes, 12)?;
        let hz = float(bytes, 20)?;
        if first == 0 || scale != 0.25 || hz != 100.0 || bytes.get(512..516)? != [1, 80, 1, 84] {
            return None;
        }
        // Independently verify the typed POINT parameters. Never interpret
        // samples as wrists when the count, units or label order changed.
        let mut records = bytes.get(516..1024)?;
        let mut points = std::collections::BTreeMap::new();
        while *records.first()? != 0 {
            let size = usize::from(records[0]);
            let group = *records.get(1)?;
            let name = records.get(2..2 + size)?;
            let ptr = records.get(2 + size..)?;
            let advance = usize::from(short(ptr, 0)?);
            let entry = ptr.get(2..advance)?.strip_suffix(&[0])?;
            if group == 255 && name != b"POINT" {
                return None;
            }
            if matches!(group, 1 | 255) && points.insert(name, entry).is_some() {
                return None;
            }
            records = ptr.get(advance..)?;
        }
        let param = |name: &[u8]| points.get(name).copied();
        if !param(b"POINT")?.is_empty()
            || param(b"UNITS")? != b"\xff\x01\x02mm"
            || param(b"LABELS")? != b"\xff\x02\x04\x04RSHORELBRWRITIME"
        {
            return None;
        }
        for (key, value) in [
            (b"USED".as_slice(), 4),
            (b"FRAMES", frames),
            (b"DATA_START", 3),
        ] {
            if param(key)?.strip_prefix(&[2, 0])? != value.to_le_bytes() {
                return None;
            }
        }
        for (key, value) in [(b"SCALE".as_slice(), scale), (b"RATE", hz)] {
            if param(key)?.strip_prefix(&[4, 0])? != value.to_le_bytes() {
                return None;
            }
        }
        let step_ms = 1000 / hz as i64;
        Some(Self {
            samples: bytes.get(1024..1024 + usize::from(frames) * 32)?,
            start_ms: (i64::from(first) - 1) * step_ms,
            step_ms,
            scale,
        })
    }

    pub(super) fn sample(&self, source_ms: i64) -> Sample {
        let elapsed = source_ms - self.start_ms;
        if elapsed < 0 {
            return Sample::Outside;
        }
        let index = ((elapsed + self.step_ms / 2) / self.step_ms) as usize;
        let Some(frame) = self.samples.as_chunks::<32>().0.get(index) else {
            return Sample::Outside;
        };
        let field = |at: usize| i16::from_le_bytes([frame[at], frame[at + 1]]);
        let mm = |at| (f32::from(field(at)) * self.scale).round() as i64;
        if (0..4).any(|point| field(point * 8 + 6) < 0) {
            return Sample::Missing;
        }
        // 10 mm per image pixel. The independent TIME channel is 1 mm/ms.
        Sample::Ready(Picture {
            time_ms: mm(24),
            joints: [0, 8, 16].map(|offset| (mm(offset) / 10, mm(offset + 2) / 10)),
        })
    }
}

#[test]
fn invalid_samples_and_unexpected_layouts_never_repeat_the_previous_wrist() {
    let bytes = super::ARM;
    let capture = Capture::decode(bytes).unwrap();
    assert_eq!(capture.sample(799), Sample::Outside);
    assert_eq!(capture.sample(800).picture().unwrap().time_ms, -200);
    assert_eq!(capture.sample(1015).picture().unwrap().time_ms, 20);
    assert_eq!(capture.sample(4390).picture().unwrap().time_ms, 3390);
    for i in 0..20 {
        assert_eq!(capture.sample(4400 + i * 10), Sample::Missing);
    }
    assert_eq!(capture.sample(4600).picture().unwrap().time_ms, 3600);
    assert_eq!(capture.sample(6200), Sample::Outside);
    let wrist = bytes.windows(4).position(|bytes| bytes == b"RWRI").unwrap();
    for index in [2, 16, 20, 515, wrist] {
        let mut damaged = bytes.to_vec();
        damaged[index] ^= 1;
        assert!(Capture::decode(&damaged).is_none());
    }
    assert!(Capture::decode(&bytes[..1024 + 32 * 540 - 1]).is_none());
}
