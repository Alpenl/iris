//! A bounded CPU classifier for one 20 ms frame of mono PCM16 at 16 kHz.
//! Inputs are mean absolute sample magnitude and zero crossings. The only
//! parameters are integer bias and two weights. No dynamic operators.

pub const FRAME_BYTES: usize = 320 * size_of::<i16>();

pub fn classify(weights: [i32; 3], pcm: &[u8], frame: usize) -> Option<bool> {
    if !pcm.len().is_multiple_of(FRAME_BYTES) {
        return None;
    }
    let offset = frame.checked_mul(FRAME_BYTES)?;
    let samples = pcm.get(offset..)?.get(..FRAME_BYTES)?;
    let [bias, magnitude, edges] = weights;
    let mut sum = 0_i64;
    let mut crossings = 0_i64;
    let mut negative = None;
    for &sample in samples.as_chunks::<2>().0 {
        let value = i16::from_le_bytes(sample);
        let sign = value.is_negative();
        if negative.replace(sign).is_some_and(|old| old != sign) {
            crossings += 1;
        }
        sum += i64::from(value.unsigned_abs());
    }
    // Each feature is bounded by 32768. Even the maximum i32 coefficients fit.
    Some(i64::from(bias) + i64::from(magnitude) * (sum / 320) + i64::from(edges) * crossings > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_crossings_and_signed_extremes() {
        let loud = [-100, 1, 0];
        let frame = |level: i16| level.to_le_bytes().repeat(320);
        assert_eq!(classify(loud, &frame(100), 0), Some(false));
        assert_eq!(classify(loud, &frame(-101), 0), Some(true));
        assert_eq!(classify([i32::MAX; 3], &frame(i16::MIN), 0), Some(true));
        assert_eq!(classify([i32::MIN; 3], &frame(i16::MAX), 0), Some(false));
        let alternating = [1, 0, 255, 255].repeat(160);
        assert_eq!(classify([-318, 0, 1], &alternating, 0), Some(true));
        assert_eq!(classify([-319, 0, 1], &alternating, 0), Some(false));
    }

    #[test]
    fn resume_reads_exactly_the_next_frame_and_refuses_bad_boundaries() {
        let pcm: Vec<_> = [100_i16, 250, -50]
            .into_iter()
            .flat_map(|s| s.to_le_bytes().repeat(320))
            .collect();
        let evaluate = |index| classify([-125, 1, 0], &pcm, index);
        assert_eq!(evaluate(0), Some(false));
        assert_eq!(evaluate(1), Some(true));
        assert_eq!(evaluate(2), Some(false));
        assert_eq!(evaluate(3), None);
        assert_eq!(evaluate(usize::MAX), None);
        assert_eq!(classify([-125, 1, 0], &pcm[..641], 0), None);
        assert_eq!(classify([-125, 1, 0], &[], 0), None);
    }
}
