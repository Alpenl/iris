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

/// Returns `true` if `c` is a Unicode bidirectional formatting/control character
/// (ALM, LRM, RLM, bidi embeddings/overrides/isolates, or BOM/ZWNBSP).
pub const fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

pub(crate) fn has_disallowed_single_line_char(s: &str) -> bool {
    if s.is_ascii() {
        return s.bytes().any(|b| b < 0x20 || b == 0x7f);
    }
    s.chars().any(|c| c.is_control() || is_bidi_control(c))
}

pub(crate) fn has_disallowed_text_char(s: &str) -> bool {
    if s.is_ascii() {
        return s
            .bytes()
            .any(|b| (b < 0x20 && b != b'\n' && b != b'\t') || b == 0x7f);
    }
    s.chars()
        .any(|c| (c.is_control() && c != '\n' && c != '\t') || is_bidi_control(c))
}

/// Validates multi-line text (`<= limit` UTF-8 bytes, rejecting control chars other than
/// `\n` and `\t`, DEL, and Unicode bidi override/isolate controls) matching host validation.
pub fn validate_text(value: &str, limit: usize) -> Result<(), &'static str> {
    if value.len() > limit {
        return Err("text exceeds byte limit");
    }
    if has_disallowed_text_char(value) {
        return Err("text contains disallowed control or bidi characters");
    }
    Ok(())
}

/// Validates single-line text (`<= limit` UTF-8 bytes, rejecting all control chars, DEL,
/// and Unicode bidi override/isolate controls) matching host validation.
pub fn validate_single_line(value: &str, limit: usize) -> Result<(), &'static str> {
    if value.len() > limit {
        return Err("single-line text exceeds byte limit");
    }
    if has_disallowed_single_line_char(value) {
        return Err("single-line text contains disallowed control or bidi characters");
    }
    Ok(())
}

/// Returns `true` if `id` belongs to the reserved official `iris.*` namespace (case-insensitive).
pub fn is_reserved_official_id(id: &str) -> bool {
    id.len() >= 5 && id.as_bytes()[..5].eq_ignore_ascii_case(b"iris.")
}

/// Validates a relative package archive/dev-dir entry path matching host `package::validate_path`:
/// non-empty ASCII (`<= 240` bytes), safe path segments (`[A-Za-z0-9._-]`, no `.`/`..`, no trailing
/// dot, no Windows reserved device stems `CON`/`PRN`/`AUX`/`NUL`/`COM0`..`LPT9`).
pub fn validate_package_path(name: &str) -> Result<(), &'static str> {
    if name.is_empty() || name.len() > 240 || !name.is_ascii() {
        return Err("invalid package path");
    }
    for part in name.strip_suffix('/').unwrap_or(name).split('/') {
        let stem = part.split('.').next().unwrap_or("");
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with('.')
            || !part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            || is_windows_reserved_stem(stem)
        {
            return Err("invalid package path segment");
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::{
        is_bidi_control, is_reserved_official_id, validate_package_path, validate_single_line,
        validate_text,
    };

    #[test]
    fn bidi_control_covers_canonical_codepoints() {
        let forbidden = [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{FEFF}',
        ];
        for ch in forbidden {
            assert!(
                is_bidi_control(ch),
                "expected bidi control U+{:04X}",
                ch as u32
            );
            let sample = format!("ok{ch}text");
            assert!(validate_single_line(&sample, 64).is_err());
            assert!(validate_text(&sample, 64).is_err());
        }
        for ok in ['a', ' ', '\n', '\t', '中', '\u{200D}'] {
            assert!(
                !is_bidi_control(ok),
                "unexpected bidi control U+{:04X}",
                ok as u32
            );
        }
    }

    #[test]
    fn package_path_and_official_namespace_match_host_rules() {
        assert!(is_reserved_official_id("iris.guides"));
        assert!(is_reserved_official_id("IRIS.Webdav"));
        assert!(!is_reserved_official_id("iris"));
        assert!(!is_reserved_official_id("vendor.iris"));

        for ok in [
            "plugin.json",
            "plugin.wasm",
            "assets/play.svg",
            "assets/locales/zh-Hans.json",
            "assets/",
        ] {
            assert!(validate_package_path(ok).is_ok(), "expected ok: {ok}");
        }
        for bad in [
            "",
            "assets/has space.svg",
            "assets/trailing.",
            "assets/CON.txt",
            "assets/nul.svg",
            "assets/COM1.json",
            "assets/lpt9",
            "assets/../escape.json",
            "assets/non_ascii_图标.svg",
            &format!("assets/{}.txt", "a".repeat(240)),
        ] {
            assert!(validate_package_path(bad).is_err(), "expected err: {bad}");
        }
    }
}
