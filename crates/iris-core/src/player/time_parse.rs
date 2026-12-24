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

    if let Some(pct_raw) = s.strip_suffix('%') {
        let pct = parse_unsigned_decimal(pct_raw.trim_end())?;
        if pct > 100.0 {
            return None;
        }
        let target = (duration * (pct / 100.0)).min(duration);
        return (target.is_finite() && target >= 0.0).then_some(target);
    }

    let (sign, rest) = if let Some(r) = s.strip_prefix('+') {
        (Some(1.0_f64), r)
    } else if let Some(r) = s.strip_prefix('-') {
        (Some(-1.0_f64), r)
    } else {
        (None, s)
    };

    let span = parse_unsigned_clock(rest)?;
    if let Some(dir) = sign {
        let target = current_pos + dir * span;
        if !target.is_finite() {
            return None;
        }
        Some(target.clamp(0.0, duration))
    } else if span <= duration {
        Some(span)
    } else {
        None
    }
}

/// Parses an unsigned decimal (`digits` or `digits.digits`), rejecting signs, whitespace,
/// scientific notation, NaN/Inf, empty parts, and values exceeding [`MAX_JUMP_SECONDS`].
fn parse_unsigned_decimal(raw: &str) -> Option<f64> {
    if raw.is_empty() {
        return None;
    }
    let mut dot_seen = false;
    let mut digits_before = 0usize;
    let mut digits_after = 0usize;
    for b in raw.bytes() {
        match b {
            b'0'..=b'9' => {
                if dot_seen {
                    digits_after += 1;
                } else {
                    digits_before += 1;
                }
            }
            b'.' if !dot_seen => {
                dot_seen = true;
            }
            _ => return None,
        }
    }
    if digits_before == 0 || (dot_seen && digits_after == 0) {
        return None;
    }
    let val = raw.parse::<f64>().ok()?;
    (val.is_finite() && (0.0..=MAX_JUMP_SECONDS).contains(&val)).then_some(val)
}

/// Parses an unsigned integer (`digits` only) into `u64` with overflow check.
fn parse_unsigned_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok()
}

/// Parses `SS[.fff]`, `MM:SS[.fff]`, or `H:MM:SS[.fff]`.
fn parse_unsigned_clock(raw: &str) -> Option<f64> {
    if raw.is_empty() || !raw.as_bytes()[0].is_ascii_digit() {
        return None;
    }
    let parts: Vec<&str> = raw.split(':').collect();
    let total = match parts.as_slice() {
        [sec_str] => parse_unsigned_decimal(sec_str)?,
        [min_str, sec_str] => {
            let mins = parse_unsigned_u64(min_str)?;
            let secs = parse_unsigned_decimal(sec_str)?;
            if secs >= 60.0 {
                return None;
            }
            let min_secs = mins.checked_mul(60)?;
            (min_secs as f64) + secs
        }
        [hour_str, min_str, sec_str] => {
            let hours = parse_unsigned_u64(hour_str)?;
            let mins = parse_unsigned_u64(min_str)?;
            let secs = parse_unsigned_decimal(sec_str)?;
            if mins >= 60 || secs >= 60.0 {
                return None;
            }
            let total_whole = hours.checked_mul(3600)?.checked_add(mins * 60)?;
            (total_whole as f64) + secs
        }
        _ => return None,
    };
    (total.is_finite() && (0.0..=MAX_JUMP_SECONDS).contains(&total)).then_some(total)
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
    }

    #[test]
    fn parses_percentages_and_relative_offsets_with_clamping() {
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
