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
}
