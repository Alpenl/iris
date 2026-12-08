//! Parsing, validation, sanitization, and forward-compatible unknown-key preservation
//! helpers for `settings.conf`.

use std::path::Path;

use crate::fs_util;

use super::types::MAX_SUB_FONT_LEN;

pub(super) const WINDOW_WIDTH: std::ops::RangeInclusive<f32> = 480. ..=7680.;
pub(super) const WINDOW_HEIGHT: std::ops::RangeInclusive<f32> = 300. ..=4320.;
pub(super) const WINDOW_POS: std::ops::RangeInclusive<f32> = -16384. ..=16384.;

const RETIRED_KEYS: &[&str] = &[
    "proxy_mode",
    "proxy_url",
    "fake_ip_doh_fallback",
    "doh_resolvers",
    "hidden_dock_buttons",
    "floating_dock",
    "hide_titlebar",
    "show_titlebar_meta",
    "compact_controls",
    "layout_template",
];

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

pub(super) fn preserved_unknown_entries(
    path: &Path,
    is_known_key: impl Fn(&str) -> bool,
) -> std::io::Result<Vec<(String, String)>> {
    const MAX_UNKNOWN_ENTRIES: usize = 256;
    const MAX_UNKNOWN_VALUE_BYTES: usize = 4096;
    let existing = match fs_util::retry_sharing_violation(|| std::fs::read_to_string(path)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    if let Err(reason) = validate_conf_text(&existing) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("refusing to overwrite corrupt settings.conf: {reason}"),
        ));
    }
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in existing.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_k, raw_v)) = line.split_once('=') else {
            continue;
        };
        let key = raw_k.trim();
        if !is_valid_unknown_key(key) || is_known_key(key) || RETIRED_KEYS.contains(&key) {
            continue;
        }
        let value = sanitize_line_value(raw_v);
        if value.len() > MAX_UNKNOWN_VALUE_BYTES {
            continue;
        }
        if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k == key) {
            *slot = value;
        } else if entries.len() < MAX_UNKNOWN_ENTRIES {
            entries.push((key.to_owned(), value));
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

pub(super) fn is_bidi_or_control(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}' | '\u{200E}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
        )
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
        if is_bidi_or_control(ch) {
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
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}
