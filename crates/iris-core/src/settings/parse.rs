//! Parsing, validation, and sanitization helpers for `settings.conf`.

use std::path::Path;

use crate::fs_util;

use super::FIELDS;
use super::types::{ConfEnum, MAX_SUB_FONT_LEN, UiSize};

pub(super) const WINDOW_WIDTH: std::ops::RangeInclusive<f32> = 480. ..=7680.;
pub(super) const WINDOW_HEIGHT: std::ops::RangeInclusive<f32> = 300. ..=4320.;
pub(super) const WINDOW_POS: std::ops::RangeInclusive<f32> = -16384. ..=16384.;
/// Bound settings reads before allocating so a replaced or damaged file cannot
/// force an unbounded allocation during startup or a later save.
pub(crate) const MAX_SETTINGS_FILE_BYTES: usize = 2 << 20;

pub(super) fn validate_conf_text(text: &str) -> Result<(), String> {
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, _)) = line.split_once('=') else {
            return Err(format!("第 {} 行缺少 '=' 分隔符", idx + 1));
        };
        if k.trim().is_empty() {
            return Err(format!("第 {} 行缺少配置键名", idx + 1));
        }
    }
    Ok(())
}

fn is_valid_unknown_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub(super) fn read_conf(path: &Path) -> std::io::Result<String> {
    match fs_util::retry_sharing_violation(|| {
        fs_util::read_regular_utf8_bounded(path, MAX_SETTINGS_FILE_BYTES)
    }) {
        Ok(Some(text)) => Ok(text),
        Ok(None) => Ok(String::new()),
        Err(error) => Err(error),
    }
}

/// Spaces after '=' separate the key from the value. A trailing space can
/// belong to an actual filename, so let path validation see it.
pub(super) fn conf_value<'a>(key: &str, raw: &'a str) -> &'a str {
    if key == "screenshot_dir" {
        raw.trim_start()
    } else {
        raw.trim()
    }
}

/// Collect borrowed entries from syntactically validated text. Never silently
/// truncate future data when an older build saves an unrelated preference.
pub(super) fn preserved_unknown_entries(text: &str) -> Result<Vec<(&str, &str)>, &'static str> {
    const MAX_UNKNOWN_ENTRIES: usize = 256;
    const MAX_UNKNOWN_VALUE_BYTES: usize = 4096;
    let mut entries: Vec<(&str, &str)> = Vec::new();
    let mut ui_size = None;
    for line in text.lines() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_k, raw_v)) = line.split_once('=') else {
            continue;
        };
        let key = raw_k.trim();
        let value = conf_value(key, raw_v);
        if key == "screenshot_dir" && !super::Settings::valid_screenshot_dir(value) {
            return Err("cannot preserve an invalid screenshot directory");
        }
        if matches!(
            key,
            "privacy_mode" | "telemetry_enabled" | "telemetry_errors"
        ) && parse_bool(value).is_none()
        {
            // A malformed opt-out must never be silently replaced by the default.
            return Err("cannot preserve an invalid privacy preference");
        }
        if key == "ui_size" {
            ui_size = Some(value);
            continue;
        }
        if FIELDS.iter().any(|field| field.key == key) {
            continue;
        }
        if !is_valid_unknown_key(key) {
            return Err("cannot preserve an unsupported settings key");
        }
        if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| *k == key) {
            *slot = value;
        } else if entries.len() == MAX_UNKNOWN_ENTRIES {
            return Err("too many unknown settings to preserve");
        } else {
            entries.push((key, value));
        }
    }
    // Only the last value of a repeated key is effective, even at capacity.
    if ui_size.is_some_and(|v| UiSize::from_conf(v).is_none()) {
        return Err("cannot preserve an unsupported interface size");
    }
    for (_, value) in &entries {
        if value.len() > MAX_UNKNOWN_VALUE_BYTES {
            return Err("unknown setting exceeds the preservation limit");
        }
        if value.chars().any(char::is_control) {
            return Err("cannot preserve control characters in an unknown setting");
        }
    }
    Ok(entries)
}

pub(super) fn parse_finite<T: std::str::FromStr + Into<f64> + Copy>(v: &str) -> Option<T> {
    v.parse::<T>().ok().filter(|x| (*x).into().is_finite())
}

pub(super) fn list_id(id: &str) -> Option<&str> {
    if id.contains(',') || id.chars().any(char::is_control) {
        return None;
    }
    let id = id.trim();
    (!id.is_empty()).then_some(id)
}

pub(super) fn join_id_list(ids: &[String]) -> Option<String> {
    let ids: Vec<&str> = ids.iter().filter_map(|id| list_id(id)).collect();
    (!ids.is_empty()).then(|| ids.join(","))
}

pub(super) fn sanitize_line_value(v: &str) -> String {
    v.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// Strips control and Unicode bidi characters, trims outer whitespace, and truncates safely
/// on UTF-8 boundaries to `max_bytes` bytes (with trailing whitespace re-trimmed).
pub(crate) fn sanitize_bounded_text(raw: &str, max_bytes: usize) -> String {
    if raw.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        let trimmed = raw.trim();
        let end = trimmed.len().min(max_bytes);
        return trimmed[..end].trim_end().to_owned();
    }
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.chars() {
        if crate::text::is_control_or_bidi(ch) {
            continue;
        }
        if out.is_empty() && ch.is_whitespace() {
            continue;
        }
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    let trimmed_len = out.trim_end().len();
    out.truncate(trimmed_len);
    out
}

/// Sanitizes a subtitle font family name: strips control and Unicode bidi characters,
/// trims whitespace, and truncates safely on UTF-8 boundaries to `MAX_SUB_FONT_LEN` bytes.
pub fn sanitize_sub_font(raw: &str) -> String {
    sanitize_bounded_text(raw, MAX_SUB_FONT_LEN)
}

pub(super) fn parse_bool(v: &str) -> Option<bool> {
    match v {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}
