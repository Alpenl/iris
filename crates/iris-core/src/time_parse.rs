//! Strict timestamp parser for the `JumpToTime` dialog.
//!
//! Supported formats (leading/trailing ASCII whitespace trimmed):
//! - Seconds: `SS` or `SS.fff` (e.g. `90`, `42.5`)
//! - Minutes & seconds: `MM:SS` or `MM:SS.fff` (e.g. `01:30`, `95:12.5`)
//! - Hours, minutes & seconds: `H:MM:SS` or `H:MM:SS.fff` (e.g. `1:02:03`)
//! - Percentage of total duration: `P%` (e.g. `45%`, `12.5%`, bounded to `0..=100`)
//! - Relative offsets from `current_pos`: `+SS`, `-SS`, `+MM:SS`, `-MM:SS`, `+H:MM:SS`, `-H:MM:SS`
//!   (clamped to `0.0..=duration`)

/// Maximum absolute or relative span accepted by the parser (1 billion seconds, ~31.7 years).
pub(super) const MAX_JUMP_SECONDS: f64 = 1_000_000_000.0;
const MAX_INPUT_BYTES: usize = 64;

/// Parses a user-entered jump timestamp against `current_pos` and `duration` (both in seconds).
///
/// Rejects empty/overlong strings, non-finite or non-positive durations, non-finite/negative
/// `current_pos`, NaN/Inf/scientific notation, out-of-range clock components (`>= 60`),
/// percentages outside `0..=100`, absolute targets exceeding `duration`, and arithmetic overflow.
pub fn parse_jump_timestamp(input: &str, current_pos: f64, duration: f64) -> Option<f64> {
    if !duration.is_finite() || duration <= 0.0 || !current_pos.is_finite() || current_pos < 0.0 {
        return None;
    }
    let s = input.trim();
    if s.is_empty() || s.len() > MAX_INPUT_BYTES || !s.is_ascii() {
        return None;
    }

    if let Some(percent) = s.strip_suffix('%') {
        let (value, scale) = parse_amount(percent.trim_end(), true)?;
        let full = scale * 100.;
        if value == full {
            return Some(duration);
        }
        let product = duration * value;
        return Some(if product.is_finite() {
            product / full
        } else {
            duration * (value / full)
        });
    }

    let raw = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (value, scale) = parse_amount(raw, false)?;
    let span = value / scale;
    match s.as_bytes()[0] {
        b'+' => Some((current_pos + span).min(duration)),
        b'-' => Some((current_pos - span).clamp(0., duration)),
        _ => (span <= duration).then_some(span),
    }
}

fn digits(raw: &str) -> Option<u64> {
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

/// Convert only the integral clock fields so 1:01.096 and 61.096 round identically.
fn whole_seconds(raw: &str) -> Option<u64> {
    let Some((prefix, seconds)) = raw.rsplit_once(':') else {
        return digits(raw);
    };
    let seconds = digits(seconds)?;
    if seconds >= 60 {
        return None;
    }
    let minutes = if let Some((hours, minutes)) = prefix.split_once(':') {
        let minutes = digits(minutes)?;
        if minutes >= 60 {
            return None;
        }
        digits(hours)?.checked_mul(60)?.checked_add(minutes)?
    } else {
        digits(prefix)?
    };
    minutes.checked_mul(60)?.checked_add(seconds)
}

/// Keep the decimal numerator and scale until after multiplication by duration.
/// This avoids rounding 29% of 100 seconds down to 28.999... on the clock.
fn parse_amount(raw: &str, percent: bool) -> Option<(f64, f64)> {
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    let (whole, limit) = if percent {
        (digits(whole)?, 100)
    } else {
        (whole_seconds(whole)?, MAX_JUMP_SECONDS as u64)
    };
    if whole > limit || raw.ends_with('.') {
        return None;
    }
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        return Some((whole as f64, 1.));
    }
    if whole == limit {
        return None;
    }
    // Any decimal with at most 15 significant digits has an exact integer numerator.
    if whole.max(1).ilog10() + (fraction.len() as u32) < f64::DIGITS {
        let scale = 10_u64.pow(fraction.len() as u32);
        return Some(((whole * scale + digits(fraction)?) as f64, scale as f64));
    }
    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value = if raw.contains(':') {
        format!("{whole}.{fraction}").parse().ok()?
    } else {
        raw.parse().ok()?
    };
    Some((value, 1.))
}

#[cfg(test)]
mod tests {
    use super::parse_jump_timestamp;

    #[test]
    fn parses_seconds_mm_ss_h_mm_ss_and_fractional() {
        let dur = 7200.0;
        assert_eq!(parse_jump_timestamp("0", 0.0, dur), Some(0.0));
        assert_eq!(parse_jump_timestamp("45", 0.0, dur), Some(45.0));
        assert_eq!(parse_jump_timestamp(" 90.5 ", 0.0, dur), Some(90.5));
        assert_eq!(parse_jump_timestamp("01:30", 0.0, dur), Some(90.0));
        assert_eq!(parse_jump_timestamp("90:15", 0.0, dur), Some(5415.0));
        assert_eq!(parse_jump_timestamp("1:02:03", 0.0, dur), Some(3723.0));
        assert_eq!(parse_jump_timestamp("01:02:03.25", 0.0, dur), Some(3723.25));
        assert_eq!(parse_jump_timestamp("2:00:00", 0.0, dur), Some(7200.0));
        assert_eq!(parse_jump_timestamp("1:01.096", 0., 61.096), Some(61.096));
    }

    #[test]
    fn parses_percentages_and_relative_offsets_with_clamping() {
        assert_eq!(parse_jump_timestamp("29%", 0., 100.), Some(29.));
        assert_eq!(parse_jump_timestamp("1.15%", 0., 10000.), Some(115.));
        assert_eq!(
            parse_jump_timestamp("50%", 0., f64::MAX),
            Some(f64::MAX / 2.)
        );
        assert_eq!(parse_jump_timestamp("0%", 50.0, 200.0), Some(0.0));
        assert_eq!(parse_jump_timestamp("45%", 50.0, 200.0), Some(90.0));
        assert_eq!(parse_jump_timestamp("100%", 50.0, 200.0), Some(200.0));
        assert_eq!(parse_jump_timestamp("12.5%", 0.0, 400.0), Some(50.0));

        assert_eq!(parse_jump_timestamp("+30", 50.0, 200.0), Some(80.0));
        assert_eq!(parse_jump_timestamp("-15", 50.0, 200.0), Some(35.0));
        assert_eq!(parse_jump_timestamp("+1:30", 50.0, 200.0), Some(140.0));
        assert_eq!(parse_jump_timestamp("-0:45", 50.0, 200.0), Some(5.0));
        assert_eq!(parse_jump_timestamp("+0", 50.0, 200.0), Some(50.0));
        assert_eq!(parse_jump_timestamp("-0", 50.0, 200.0), Some(50.0));

        // Relative offsets clamp safely to [0, duration].
        assert_eq!(parse_jump_timestamp("+300", 50.0, 200.0), Some(200.0));
        assert_eq!(parse_jump_timestamp("-120", 50.0, 200.0), Some(0.0));
    }

    #[test]
    fn rejects_nan_inf_negative_overflow_and_malformed_inputs() {
        // Invalid duration / current_pos guards.
        assert_eq!(parse_jump_timestamp("10", 0.0, 0.0), None);
        assert_eq!(parse_jump_timestamp("10", 0.0, -10.0), None);
        assert_eq!(parse_jump_timestamp("10", 0.0, f64::NAN), None);
        assert_eq!(parse_jump_timestamp("10", 0.0, f64::INFINITY), None);
        assert_eq!(parse_jump_timestamp("+10", f64::NAN, 100.0), None);
        assert_eq!(parse_jump_timestamp("+10", f64::INFINITY, 100.0), None);
        assert_eq!(parse_jump_timestamp("+10", -1.0, 100.0), None);

        // Malformed / NaN / Inf / scientific / negative-sign / out-of-range inputs.
        for bad in [
            "",
            "   ",
            "NaN",
            "inf",
            "-inf",
            "+inf",
            "1e2",
            "1e309",
            "NaN%",
            "inf%",
            "-10%",
            "+10%",
            "100.1%",
            "100.000000000000000001%",
            "0:30%",
            "+1000000000.000000001",
            "150%",
            "%",
            ".5",
            "10.",
            "1:60",
            "1:00:60",
            "1:60:00",
            "1:2:3:4",
            ":30",
            "1:",
            "1::2",
            "1:-10",
            "--15",
            "+-15",
            "+ 30",
            "- 15",
            "999999999999999999999999",
            "+999999999999999999999999",
            "99999999999999999999:00:00",
            "201", // exceeds 200.0 duration
            "04:00",
            "abc",
            "10s",
        ] {
            assert_eq!(
                parse_jump_timestamp(bad, 50.0, 200.0),
                None,
                "expected None for input {bad:?}"
            );
        }
    }
}
