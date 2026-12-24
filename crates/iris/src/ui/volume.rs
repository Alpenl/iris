//! Shared volume geometry for the playback dock, presenter console and workbench sliders.

use iris_core::settings::DEFAULT_MAX_VOLUME;

pub(super) const VOLUME_BAR_COUNT: usize = 10;
const VOLUME_BOOST_NORMAL_BARS: usize = 7;
const VOLUME_BOOST_SPLIT_RATIO: f64 = VOLUME_BOOST_NORMAL_BARS as f64 / VOLUME_BAR_COUNT as f64;

/// Maps a normalized `[0.0, 1.0]` pointer position across the 10-bar dock volume slider to a
/// rounded playback volume percentage.
///
/// When `max_vol <= 100.0` (boost off), maps linearly `0..=100%`. When boost is enabled
/// (`max_vol > 100.0`, e.g. `200%`), maps piecewise so bars `1..=7` (`0.0..=0.7`) preserve
/// fine `0..=100%` precision and bars `8..=10` (`0.7..=1.0`) span `100..=max_vol`.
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

/// Number of lit bars (`0..=10`) for the dock volume slider.
pub(in crate::ui) fn volume_filled_bars(volume: f64, muted: bool, max_vol: f64) -> usize {
    if muted || !volume.is_finite() || volume <= 0.5 {
        return 0;
    }
    let ratio = volume_to_bar_ratio(volume, max_vol);
    ((ratio * VOLUME_BAR_COUNT as f64) - 1e-9)
        .ceil()
        .clamp(0.0, VOLUME_BAR_COUNT as f64) as usize
}

/// Returns `true` for bars `8..=10` (0-based indices `7..10`) when volume boost is enabled.
pub(in crate::ui) fn is_boost_zone_bar(bar_index: usize, max_vol: f64) -> bool {
    max_vol > DEFAULT_MAX_VOLUME && bar_index >= VOLUME_BOOST_NORMAL_BARS
}

#[cfg(test)]
mod tests {
    use iris_core::settings::{BOOST_MAX_VOLUME, DEFAULT_MAX_VOLUME};

    use super::{
        VOLUME_BAR_COUNT, VOLUME_BOOST_NORMAL_BARS, is_boost_zone_bar, volume_filled_bars,
        volume_from_bar_ratio, volume_to_bar_ratio,
    };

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

        for bar in 0..VOLUME_BAR_COUNT {
            assert!(!is_boost_zone_bar(bar, DEFAULT_MAX_VOLUME));
            let center = (bar as f64 + 0.5) / VOLUME_BAR_COUNT as f64;
            let vol = volume_from_bar_ratio(center, DEFAULT_MAX_VOLUME);
            assert_eq!(volume_filled_bars(vol, false, DEFAULT_MAX_VOLUME), bar + 1);
        }
        assert_eq!(volume_filled_bars(100.0, true, DEFAULT_MAX_VOLUME), 0);
        assert_eq!(volume_filled_bars(0.0, false, DEFAULT_MAX_VOLUME), 0);
        assert_eq!(volume_filled_bars(100.0, false, DEFAULT_MAX_VOLUME), 10);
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

        // Clicking the center of every bar 1..=10 lights exactly that bar count.
        for bar in 0..VOLUME_BAR_COUNT {
            assert_eq!(
                is_boost_zone_bar(bar, BOOST_MAX_VOLUME),
                bar >= VOLUME_BOOST_NORMAL_BARS
            );
            let center = (bar as f64 + 0.5) / VOLUME_BAR_COUNT as f64;
            let vol = volume_from_bar_ratio(center, BOOST_MAX_VOLUME);
            assert_eq!(volume_filled_bars(vol, false, BOOST_MAX_VOLUME), bar + 1);
        }

        // Boundary feedback: 100% fills bars 1..=7; >100% immediately lights bar 8; 200% fills 10.
        assert_eq!(volume_filled_bars(0.0, false, BOOST_MAX_VOLUME), 0);
        assert_eq!(volume_filled_bars(100.0, false, BOOST_MAX_VOLUME), 7);
        assert_eq!(volume_filled_bars(105.0, false, BOOST_MAX_VOLUME), 8);
        assert_eq!(volume_filled_bars(150.0, false, BOOST_MAX_VOLUME), 9);
        assert_eq!(volume_filled_bars(200.0, false, BOOST_MAX_VOLUME), 10);
        assert_eq!(volume_filled_bars(180.0, true, BOOST_MAX_VOLUME), 0);
    }
}
