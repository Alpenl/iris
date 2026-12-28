//! Parsing, validation, and sanitization helpers for `settings.conf`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use crate::fs_util;

use super::types::{ConfEnum, MAX_FONT_NAME_BYTES, UiSize};
use super::{FIELDS, Field, Settings};

pub(super) const WINDOW_WIDTH: std::ops::RangeInclusive<f32> = 480. ..=7680.;
pub(super) const WINDOW_HEIGHT: std::ops::RangeInclusive<f32> = 300. ..=4320.;
pub(super) const WINDOW_POS: std::ops::RangeInclusive<f32> = -16384. ..=16384.;
/// Bound settings reads before allocating so a replaced or damaged file cannot
/// force an unbounded allocation during startup or a later save.
pub(crate) const MAX_SETTINGS_FILE_BYTES: usize = 2 << 20;

fn is_valid_unknown_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub(super) fn read_conf(path: &Path) -> std::io::Result<(String, Option<fs_util::FileStamp>)> {
    let (text, original) = fs_util::retry_sharing_violation(|| {
        fs_util::read_stamped_utf8_bounded(path, MAX_SETTINGS_FILE_BYTES)
    })?
    .unzip();
    Ok((text.unwrap_or_default(), original))
}

/// Spaces after '=' separate the key from the value. A trailing space can
/// belong to an actual filename, so let path validation see it.
fn conf_value<'a>(key: &str, raw: &'a str) -> &'a str {
    if key == "screenshot_dir" {
        raw.trim_start()
    } else {
        raw.trim()
    }
}

/// Syntax errors reject the whole document. Lossy rewrites are blocked separately
/// so that readable settings, including privacy options after a bad key, stay active.
pub(super) struct Document<'a> {
    pub settings: Option<Settings>,
    pub unknown: Result<Vec<(&'a str, &'a str)>, &'static str>,
}

pub(super) fn document(text: &str) -> Result<Document<'_>, String> {
    static INDEX: LazyLock<HashMap<&str, &Field>> =
        LazyLock::new(|| FIELDS.iter().map(|field| (field.key, field)).collect());
    const MAX_UNKNOWN_ENTRIES: usize = 256;
    let mut settings = None;
    let mut slots = HashMap::new();
    let mut entries: Vec<(&str, &str)> = Vec::new();
    let mut ui_size = None;
    let mut blocked = None;
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, raw_value)) = line.split_once('=') else {
            return Err(format!("第 {} 行缺少 '=' 分隔符", idx + 1));
        };
        let key = key.trim_end();
        if key.is_empty() {
            return Err(format!("第 {} 行缺少配置键名", idx + 1));
        }
        let value = conf_value(key, raw_value);
        if let Some(field) = INDEX.get(key) {
            (field.load)(settings.get_or_insert_with(Settings::default), value);
            match key {
                "screenshot_dir" if !Settings::valid_screenshot_dir(value) => {
                    blocked.get_or_insert("cannot preserve an invalid screenshot directory");
                }
                "privacy_mode" | "telemetry_enabled" | "telemetry_errors"
                    if parse_bool(value).is_none() =>
                {
                    blocked.get_or_insert("cannot preserve an invalid privacy preference");
                }
                "ui_size" => ui_size = Some(value),
                _ => {}
            }
        } else if blocked.is_none() {
            if !is_valid_unknown_key(key) {
                blocked = Some("cannot preserve an unsupported settings key");
            } else if let Some(&i) = slots.get(key) {
                entries[i] = (key, value);
            } else if entries.len() == MAX_UNKNOWN_ENTRIES {
                blocked = Some("too many unknown settings to preserve");
            } else {
                slots.insert(key, entries.len());
                entries.push((key, value));
            }
        }
    }
    let unknown = match blocked {
        Some(error) => Err(error),
        None => preserved_entries(entries, ui_size),
    };
    Ok(Document { settings, unknown })
}

fn preserved_entries<'a>(
    entries: Vec<(&'a str, &'a str)>,
    ui_size: Option<&str>,
) -> Result<Vec<(&'a str, &'a str)>, &'static str> {
    const MAX_UNKNOWN_VALUE_BYTES: usize = 4096;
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

/// Remove controls and bidi marks, trim whitespace and truncate at a UTF-8 boundary.
/// Applies to edited font names and all subtitle font preferences.
pub fn sanitize_font_name(raw: &str) -> String {
    sanitize_bounded_text(raw, MAX_FONT_NAME_BYTES)
}

/// Ignore oversized UI and monospace names in settings.conf. Check the complete
/// cleaned value so a truncated family cannot silently select another typeface.
pub(super) fn checked_font_name(raw: &str) -> Option<String> {
    let clean = sanitize_bounded_text(raw, raw.len());
    (clean.len() <= MAX_FONT_NAME_BYTES).then_some(clean)
}

pub(super) fn parse_bool(v: &str) -> Option<bool> {
    match v {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}
