//! Local PCM WAV only. Decode at most the requested 15-second excerpt.
//! The contribution sees a level curve, never a path or raw samples.
use std::io::{Read, Seek, SeekFrom};

pub(super) fn levels(
    source: &mut (impl Read + Seek),
    start_ms: u64,
    duration_ms: u64,
    active: impl Fn() -> bool,
) -> Option<Vec<(u64, f32)>> {
    let mut header = [0; 12];
    source.read_exact(&mut header).ok()?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" || start_ms >= duration_ms {
        return None;
    }
    let end = u64::from(u32::from_le_bytes(header[4..8].try_into().ok()?)) + 8;
    if end > source.seek(SeekFrom::End(0)).ok()? {
        return None;
    }
    let mut format = None;
    let mut at = 12;
    for _ in 0..64 {
        if !active() || at + 8 > end {
            return None;
        }
        source.seek(SeekFrom::Start(at)).ok()?;
        let mut chunk = [0; 8];
        source.read_exact(&mut chunk).ok()?;
        let n = u64::from(u32::from_le_bytes(chunk[4..].try_into().ok()?));
        at += 8;
        if at + n > end {
            return None;
        }
        if &chunk[..4] == b"fmt " {
            if format.is_some() || n != 16 {
                return None;
            }
            let mut info = [0; 16];
            source.read_exact(&mut info).ok()?;
            let channels = u16::from_le_bytes([info[2], info[3]]);
            let rate = u32::from_le_bytes(info[4..8].try_into().ok()?);
            if info[..2] != [1, 0]
                || !(1..=2).contains(&channels)
                || !(8_000..=192_000).contains(&rate)
                || info[14..] != [16, 0]
                || info[12..14] != (channels * 2).to_le_bytes()
                || info[8..12] != (u32::from(channels) * 2 * rate).to_le_bytes()
            {
                return None;
            }
            format = Some((u64::from(rate), u64::from(channels) * 2));
        } else if &chunk[..4] == b"data" {
            let (rate, stride) = format?;
            if n % stride != 0 {
                return None;
            }
            let offset = start_ms.checked_mul(rate)? / 1000;
            let limit = (duration_ms - start_ms).min(15_000) * rate / 1000;
            let frames = (n / stride).checked_sub(offset)?.min(limit);
            if frames == 0 {
                return None;
            }
            source.seek(SeekFrom::Start(at + offset * stride)).ok()?;
            let mut levels = Vec::with_capacity(256);
            let mut buf = vec![0; (frames.div_ceil(256) * stride) as usize];
            for bin in 0..256 {
                if !active() {
                    return None;
                }
                let first = bin * frames / 256;
                let count = (bin + 1) * frames / 256 - first;
                if count == 0 {
                    continue;
                }
                let slice = &mut buf[..(count * stride) as usize];
                source.read_exact(slice).ok()?;
                let sum: f64 = slice
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| (f64::from(i16::from_le_bytes(*p)) / 32768.).powi(2))
                    .sum();
                let energy = sum / (slice.len() / 2) as f64;
                let db = (10. * energy.max(1e-12).log10()) as f32;
                levels.push((start_ms + first * 1000 / rate, db));
            }
            return Some(levels);
        }
        at += n + n % 2;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn wav() -> Vec<u8> {
        let n = 8000 * 17;
        let mut data = b"RIFF".to_vec();
        data.extend_from_slice(&(36 + 2 * n as u32).to_le_bytes());
        data.extend_from_slice(
            b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data",
        );
        data.extend_from_slice(&(2 * n as u32).to_le_bytes());
        for i in 0..n {
            let v = if (32_000..40_000).contains(&i) {
                16_384_i16
            } else {
                0
            };
            data.extend_from_slice(&v.to_le_bytes());
        }
        data
    }

    #[test]
    fn approved_segment_is_bounded_and_preserves_real_energy() {
        let mut source = Cursor::new(wav());
        let data = levels(&mut source, 1000, 17_000, || true).unwrap();
        assert_eq!(data.len(), 256);
        assert!(data.iter().all(|(p, _)| (1000..16_000).contains(p)));
        assert!(
            data.iter()
                .any(|(p, v)| (4100..4500).contains(p) && (*v + 6.02).abs() < 0.05)
        );
        assert!(data.iter().all(|(p, v)| *p >= 3900 || *v < -90.));
        assert_eq!(source.position(), 44 + 16_000 * 16);
    }

    #[test]
    fn a_silent_rescan_retires_the_matching_audio_but_not_another_timeline_source() {
        use crate::ui::study::{
            Study,
            tests::{expires, with_library},
        };
        use iris_app::AudioTrack;
        use iris_plugin_host::{
            grants::{Access, Requester, Scope},
            highlights::{Capability, Generation, Highlights, Host, Id, Invocation, Scene},
            manifest::ManifestIndex,
            session::Session,
        };

        with_library(|_, target| {
            let mut index = ManifestIndex::default();
            let owner = index
                .register(include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../tests/fixtures/learning/highlights/plugin.json"
                )))
                .unwrap();
            let scope = Scope::normal(target.media.profile.0, 1, 2, 3);
            let access = Access::local(Capability::ReadMediaAudio, Requester::User, 3, 1);
            let mut session = Session::enabled(owner.clone(), scope);
            session
                .grant(&index, Requester::User, access, expires())
                .unwrap();
            let scene = Scene {
                key: target.media,
                generation: Generation {
                    media: Id(3),
                    seek: Id(1),
                    context: Id(2),
                },
                duration_ms: 17_000,
                live: false,
            };
            let source = wav();
            let mut scan = |start| {
                let samples =
                    levels(&mut Cursor::new(&source), start, scene.duration_ms, || true).unwrap();
                let binding = session.bind(&index, access).unwrap();
                let mut host = Host {
                    index: &index,
                    registration: &owner,
                    instance: 1,
                    session: &mut session,
                    scope,
                    access,
                    source: None,
                };
                let event = Invocation::begin(&mut host, &binding, expires()).unwrap();
                let mut result = Highlights::default();
                result.levels(&mut host, event, scene, &samples).unwrap();
                result
            };
            let track = AudioTrack {
                revision: 1,
                ordinal: 1,
                count: 1,
            };
            let mut study = Study::default();
            let mut timeline = None;
            let mut publish = |study: &mut Study, timeline: &mut _, track, ms| {
                study.publish_audio(timeline, target.load, scene, track, scan(ms))
            };
            assert_eq!(publish(&mut study, &mut timeline, track, 0), Some(true));
            assert!(timeline.as_ref().unwrap().2.has_peaks());
            assert_eq!(
                publish(&mut study, &mut timeline, track, 16_000),
                Some(false)
            );
            assert!(timeline.is_none() && study.audio_track.is_none());
            assert_eq!(publish(&mut study, &mut timeline, track, 0), Some(true));
            let old = AudioTrack {
                revision: 2,
                ..track
            };
            assert_eq!(publish(&mut study, &mut timeline, old, 16_000), None);
            let mut other = Study::default();
            assert_eq!(publish(&mut other, &mut timeline, track, 16_000), None);
            assert!(timeline.as_ref().unwrap().2.has_peaks());
        });
    }

    #[test]
    fn unknown_format_truncation_and_cancellation_have_no_output() {
        let mut sample = wav();
        assert!(levels(&mut Cursor::new(&sample), 0, 100, || false).is_none());
        assert!(levels(&mut Cursor::new(&sample[..40]), 0, 100, || true).is_none());
        sample[20] = 3;
        assert!(levels(&mut Cursor::new(sample), 0, 100, || true).is_none());
    }
}
