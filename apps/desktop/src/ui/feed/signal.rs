//! A short stereo calibration pulse. Synthesize the selected sample locally,
//! without reading a file from the user's machine or packaging a recording.
const RATE: u32 = 16_000;
const SECONDS: u32 = 12;
const SIZE: u32 = SECONDS * RATE * 4;

pub(super) fn wave(object: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(44 + SIZE as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(SIZE + 36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&SIZE.to_le_bytes());
    let frequency = if object.is_multiple_of(2) { 400. } else { 750. };
    for frame in 0..RATE * SECONDS {
        let t = (frame % RATE) as f32 / RATE as f32;
        let value = if t < 0.22 {
            let fade = (t.min(0.22 - t) * 100.).min(1.);
            (4200. * fade * (std::f32::consts::TAU * frequency * t).sin()) as i16
        } else {
            0
        };
        let pair = if (frame / RATE).is_multiple_of(2) {
            [value, 0]
        } else {
            [0, value]
        };
        for channel in pair {
            out.extend_from_slice(&channel.to_le_bytes());
        }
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
        let mut peaks = [0; 2];
        for &[a, b, c, d] in block.as_chunks::<4>().0 {
            for (peak, raw) in peaks.iter_mut().zip([[a, b], [c, d]]) {
                *peak = (*peak).max(i16::from_le_bytes(raw).unsigned_abs());
            }
        }
        for (channel, peak) in peaks.into_iter().enumerate() {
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
}
