use serde::{Deserialize, Serialize};

fn is_windows_reserved_stem(stem: &str) -> bool {
    let b = stem.as_bytes();
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || (b.len() == 4
        && b[3].is_ascii_digit()
        && (b[..3].eq_ignore_ascii_case(b"COM") || b[..3].eq_ignore_ascii_case(b"LPT")))
}

pub fn is_valid_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && !s.contains("..")
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        && !s.split('.').any(is_windows_reserved_stem)
}

pub(crate) fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

pub(crate) fn has_disallowed_single_line_char(s: &str) -> bool {
    s.chars().any(|c| c.is_control() || is_bidi_control(c))
}

pub(crate) fn has_disallowed_text_char(s: &str) -> bool {
    s.chars()
        .any(|c| (c.is_control() && c != '\n' && c != '\t') || is_bidi_control(c))
}

/// Validates a packaged plugin asset path under `assets/` with the expected lowercase extension
/// (e.g. `".json"` or `".svg"`), rejecting traversal, backslashes, control characters, and
/// Windows-reserved filenames.
pub fn is_safe_asset_path(path: &str, ext: &str) -> bool {
    if ext.len() < 2 || !ext.starts_with('.') || path.len() > 128 || !path.is_ascii() {
        return false;
    }
    let Some(rel) = path.strip_prefix("assets/") else {
        return false;
    };
    if rel.is_empty() || rel.ends_with('/') || rel.contains("..") || rel.contains('\\') {
        return false;
    }
    let mut seg_count = 0usize;
    let mut last_seg = "";
    for seg in rel.split('/') {
        seg_count += 1;
        if seg_count > 8 || !is_valid_id(seg) {
            return false;
        }
        last_seg = seg;
    }
    let Some(stem) = last_seg.strip_suffix(ext) else {
        return false;
    };
    !stem.is_empty() && !stem.ends_with('.')
}

/// Command contributed to the host Command Palette (`⌘P` / `Ctrl+P`) and Keymap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub shortcut_hint: Option<String>,
    /// Also show this command in the current viewport's context menu. This
    /// grants no additional state, selection or filesystem access.
    #[serde(default)]
    pub context_menu: bool,
}

/// Declares that a `MediaSource` plugin can dynamically create user-configured
/// connection instances (e.g. multiple WebDAV servers, S3 buckets, or NAS shares).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceProviderSpec {
    pub label: String,
    /// Optional concise display name for compact surfaces (e.g. `"WebDAV"`), at most 64 bytes.
    #[serde(default)]
    pub short_name: Option<String>,
    pub add_command_id: String,
}

impl SourceProviderSpec {
    /// Returns the concise display name for compact surfaces, falling back to the trimmed [`Self::label`].
    pub fn display_short_name(&self) -> &str {
        self.short_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.label.trim())
    }
}
