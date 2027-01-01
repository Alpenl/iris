//! A short stereo calibration pulse. Synthesize the selected sample locally,
//! without reading a file from the user's machine or packaging a recording.
const RATE: u32 = 16_000;
const SECONDS: u32 = 12;
const SIZE: u32 = SECONDS * RATE * 4;
const ONE_SEC_BYTES: usize = RATE as usize * 4;
const TWO_SEC_BYTES: usize = ONE_SEC_BYTES * 2;

fn write_wav_header(out: &mut [u8]) {
    out[0..4].copy_from_slice(b"RIFF");
    out[4..8].copy_from_slice(&(SIZE + 36).to_le_bytes());
    out[8..16].copy_from_slice(b"WAVEfmt ");
    out[16..20].copy_from_slice(&16u32.to_le_bytes());
    out[20..22].copy_from_slice(&1u16.to_le_bytes());
    out[22..24].copy_from_slice(&2u16.to_le_bytes());
    out[24..28].copy_from_slice(&RATE.to_le_bytes());
    out[28..32].copy_from_slice(&(RATE * 4).to_le_bytes());
    out[32..34].copy_from_slice(&4u16.to_le_bytes());
    out[34..36].copy_from_slice(&16u16.to_le_bytes());
    out[36..40].copy_from_slice(b"data");
    out[40..44].copy_from_slice(&SIZE.to_le_bytes());
}

pub(super) fn pulse_name(object: u64) -> &'static str {
    if object.is_multiple_of(2) { "A" } else { "B" }
}

pub(super) fn wave(object: u64) -> Vec<u8> {
    let mut out = vec![0u8; 44 + SIZE as usize];
    write_wav_header(&mut out);

    let frequency = if object.is_multiple_of(2) { 400. } else { 750. };
    // Synthesize the 0.22 s pulse once and write both the even-second (left)
    // and odd-second (right) channels of the first 2-second stereo cycle.
    for frame in 0..RATE as usize {
        let t = frame as f32 / RATE as f32;
        if t >= 0.22 {
            break;
        }
        let fade = (t.min(0.22 - t) * 100.).min(1.);
        let sample =
            ((4200. * fade * (std::f32::consts::TAU * frequency * t).sin()) as i16).to_le_bytes();
        let left_at = 44 + frame * 4;
        let right_at = 44 + ONE_SEC_BYTES + frame * 4 + 2;
        out[left_at..left_at + 2].copy_from_slice(&sample);
        out[right_at..right_at + 2].copy_from_slice(&sample);
    }
    for pair in 1..(SECONDS as usize / 2) {
        out.copy_within(44..44 + TWO_SEC_BYTES, 44 + pair * TWO_SEC_BYTES);
    }
    out
}

pub(super) const WIDTH: usize = 384;
pub(super) const HEIGHT: usize = 52;

/// Rasterize the same 12-second PCM sample as the player. Each column is
/// a pair of channel peaks. GPUI's RenderImage consumes BGRA bytes.
pub(super) fn waveform(bytes: &[u8]) -> Option<Vec<u8>> {
    let pcm = bytes.get(44..)?;
    if pcm.len() != SIZE as usize {
        return None;
    }
    let mut image = [35, 30, 26, 255].repeat(WIDTH * HEIGHT);
    for (x, block) in pcm.chunks_exact(pcm.len() / WIDTH).enumerate() {
        let mut peak_l = 0u16;
        let mut peak_r = 0u16;
        for &[a, b, c, d] in block.as_chunks::<4>().0 {
            peak_l = peak_l.max(i16::from_le_bytes([a, b]).unsigned_abs());
            peak_r = peak_r.max(i16::from_le_bytes([c, d]).unsigned_abs());
        }
        for (channel, peak) in [peak_l, peak_r].into_iter().enumerate() {
            let center = 12 + channel * (HEIGHT / 2);
            let extent = (usize::from(peak) * 10 / 4200).min(10);
            let color = if extent == 0 {
                [105, 93, 86, 255]
            } else if channel == 0 {
                [241, 190, 91, 255]
            } else {
                [99, 184, 255, 255]
            };
            for y in center - extent..=center + extent {
                let i = (y * WIDTH + x) * 4;
                image[i..i + 4].copy_from_slice(&color);
            }
        }
    }
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_wave_uses_the_announced_duration_and_alternating_channels() {
        let data = wave(6);
        assert_eq!(&data[0..4], b"RIFF");
        assert_eq!(&data[8..16], b"WAVEfmt ");
        assert_eq!(
            u32::from_le_bytes(data[40..44].try_into().unwrap()) as usize,
            data.len() - 44
        );
        assert!(data.len() <= 1024 * 1024);
        for (i, pair) in data[44..].as_chunks::<4>().0.iter().enumerate() {
            let side = (i / RATE as usize) % 2;
            let other = 2 * (1 - side);
            assert_eq!(pair[other..other + 2], [0, 0]);
        }
        assert_ne!(wave(7), data);
    }

    #[test]
    fn preview_has_alternating_channel_peaks_and_no_unbounded_read() {
        let data = wave(6);
        let chart = waveform(&data).unwrap();
        assert_eq!(chart.len(), WIDTH * HEIGHT * 4);
        let pixel = |x: usize, y: usize| &chart[(y * WIDTH + x) * 4..][..4];
        for sec in 0..SECONDS as usize {
            let x = sec * WIDTH / SECONDS as usize;
            let left = pixel(x + 2, 8);
            let right = pixel(x + 2, 34);
            let background = pixel(x + 20, 8);
            assert_eq!(left != background, sec.is_multiple_of(2));
            assert_eq!(right != background, !sec.is_multiple_of(2));
        }
        assert!(waveform(&data[..data.len() - 1]).is_none());
        assert!(waveform(&[]).is_none());
    }

    #[test]
    fn benchmark_pulse_wave_synthesis_matches_reference_bit_for_bit() {
        use std::time::Instant;
        let reference_wave = |object: u64| {
            let mut out = vec![0u8; 44];
            write_wav_header(&mut out);
            out.reserve_exact(SIZE as usize);
            let frequency = if object.is_multiple_of(2) { 400. } else { 750. };
            for i in 0..SECONDS * RATE {
                let second = i / RATE;
                let t = (i % RATE) as f32 / RATE as f32;
                let sample = if t < 0.22 {
                    let fade = (t.min(0.22 - t) * 100.).min(1.);
                    (4200. * fade * (std::f32::consts::TAU * frequency * t).sin()) as i16
                } else {
                    0
                };
                let (left, right) = if second.is_multiple_of(2) {
                    (sample, 0)
                } else {
                    (0, sample)
                };
                out.extend_from_slice(&left.to_le_bytes());
                out.extend_from_slice(&right.to_le_bytes());
            }
            out
        };

        assert_eq!(wave(6), reference_wave(6));
        assert_eq!(wave(7), reference_wave(7));

        let t0 = Instant::now();
        let mut guard = 0usize;
        for i in 0..50 {
            guard ^= reference_wave(i).len();
        }
        let before = t0.elapsed();

        let t1 = Instant::now();
        for i in 0..50 {
            guard ^= wave(i).len();
        }
        let after = t1.elapsed();
        assert_eq!(guard, 0);
        let speedup = before.as_secs_f64() / after.as_secs_f64().max(1e-9);
        eprintln!(
            "[BENCH feed::signal 50x 12s stereo WAV] BEFORE={:?} AFTER={:?} SPEEDUP={:.1}x",
            before, after, speedup
        );
    }
}
