//! Shared volume geometry for the playback dock, presenter console and workbench sliders.

use iris_core::settings::DEFAULT_MAX_VOLUME;

const VOLUME_BOOST_SPLIT_RATIO: f64 = 0.7;

/// Convert a pointer position along the continuous volume slider to percent.
/// With boost enabled, reserve the first 70% of the slider for 0–100% volume.
pub(in crate::ui) fn volume_from_bar_ratio(ratio: f64, max_vol: f64) -> f64 {
    let upper = max_vol.max(DEFAULT_MAX_VOLUME);
    let r = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let vol = if upper <= DEFAULT_MAX_VOLUME {
        r * DEFAULT_MAX_VOLUME
    } else if r <= VOLUME_BOOST_SPLIT_RATIO {
        (r / VOLUME_BOOST_SPLIT_RATIO) * DEFAULT_MAX_VOLUME
    } else {
        let boost_t = (r - VOLUME_BOOST_SPLIT_RATIO) / (1.0 - VOLUME_BOOST_SPLIT_RATIO);
        DEFAULT_MAX_VOLUME + boost_t * (upper - DEFAULT_MAX_VOLUME)
    };
    vol.round().clamp(0.0, upper)
}

/// Inverse of [`volume_from_bar_ratio`]: maps a playback volume percentage into `[0.0, 1.0]`.
pub(in crate::ui) fn volume_to_bar_ratio(volume: f64, max_vol: f64) -> f64 {
    let upper = max_vol.max(DEFAULT_MAX_VOLUME);
    let v = if volume.is_finite() {
        volume.clamp(0.0, upper)
    } else {
        0.0
    };
    if upper <= DEFAULT_MAX_VOLUME {
        v / DEFAULT_MAX_VOLUME
    } else if v <= DEFAULT_MAX_VOLUME {
        (v / DEFAULT_MAX_VOLUME) * VOLUME_BOOST_SPLIT_RATIO
    } else {
        let boost_t = (v - DEFAULT_MAX_VOLUME) / (upper - DEFAULT_MAX_VOLUME);
        VOLUME_BOOST_SPLIT_RATIO + boost_t * (1.0 - VOLUME_BOOST_SPLIT_RATIO)
    }
}

#[cfg(test)]
mod tests {
    use iris_core::settings::{BOOST_MAX_VOLUME, DEFAULT_MAX_VOLUME};

    use super::{volume_from_bar_ratio, volume_to_bar_ratio};

    #[test]
    fn volume_bar_linear_mode_roundtrips_0_to_100() {
        assert_eq!(volume_from_bar_ratio(0.0, DEFAULT_MAX_VOLUME), 0.0);
        assert_eq!(volume_from_bar_ratio(0.5, DEFAULT_MAX_VOLUME), 50.0);
        assert_eq!(volume_from_bar_ratio(0.7, DEFAULT_MAX_VOLUME), 70.0);
        assert_eq!(volume_from_bar_ratio(1.0, DEFAULT_MAX_VOLUME), 100.0);
        assert_eq!(volume_from_bar_ratio(f64::NAN, DEFAULT_MAX_VOLUME), 0.0);

        for vol in 0..=100 {
            let v = f64::from(vol);
            let ratio = volume_to_bar_ratio(v, DEFAULT_MAX_VOLUME);
            assert!((ratio - v / 100.0).abs() < 1e-12);
            assert_eq!(volume_from_bar_ratio(ratio, DEFAULT_MAX_VOLUME), v);
        }
    }

    #[test]
    fn volume_bar_piecewise_boost_mode_preserves_lower_70_precision_and_maps_upper_30_to_200() {
        assert_eq!(BOOST_MAX_VOLUME, 200.0);
        assert_eq!(volume_from_bar_ratio(0.0, BOOST_MAX_VOLUME), 0.0);
        assert_eq!(volume_from_bar_ratio(0.35, BOOST_MAX_VOLUME), 50.0);
        assert_eq!(volume_from_bar_ratio(0.7, BOOST_MAX_VOLUME), 100.0);
        assert_eq!(volume_from_bar_ratio(0.85, BOOST_MAX_VOLUME), 150.0);
        assert_eq!(volume_from_bar_ratio(1.0, BOOST_MAX_VOLUME), 200.0);

        // Exact integer round-trip across the entire 0..=200% range.
        for vol in 0..=200 {
            let v = f64::from(vol);
            let ratio = volume_to_bar_ratio(v, BOOST_MAX_VOLUME);
            if vol <= 100 {
                assert!(
                    ratio <= 0.7 + 1e-12,
                    "vol {vol} exceeded lower 70%: {ratio}"
                );
            } else {
                assert!(
                    ratio > 0.7 && ratio <= 1.0 + 1e-12,
                    "vol {vol} outside upper 30%: {ratio}"
                );
            }
            assert_eq!(volume_from_bar_ratio(ratio, BOOST_MAX_VOLUME), v);
        }
    }
}
