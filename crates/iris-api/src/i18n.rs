//! Packaged plugin localization catalogs, BCP-47 script-safe locale resolution, and bounded
//! non-recursive message formatting (Issue #269 / Plugin API 0.0.3).
//!
//! Normal dependency remains `serde`-only. No `#[serde(skip_serializing_if = ...)]` is used
//! anywhere so `iris-base::bounded_json::decode_exact` preserves round-trip key parity.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::is_valid_id;
use crate::manifest::{has_disallowed_text_char, is_safe_asset_path};

pub const MAX_LOCALE_FILES: usize = 32;
pub const MAX_LOCALE_MESSAGES: usize = 512;
pub const MAX_LOCALE_MESSAGE_BYTES: usize = 1024;
pub const MAX_FORMATTED_MESSAGE_BYTES: usize = 2048;

/// Manifest declaration of packaged localization catalogs (`Manifest.locales`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginLocalesSpec {
    pub default_locale: String,
    pub files: BTreeMap<String, String>,
}

impl PluginLocalesSpec {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !is_valid_locale_tag(&self.default_locale) {
            return Err("invalid default_locale tag");
        }
        if self.files.is_empty() || self.files.len() > MAX_LOCALE_FILES {
            return Err("invalid locales files count");
        }
        if !self.files.contains_key(&self.default_locale) {
            return Err("default_locale missing from locales.files");
        }
        let mut seen_lower = BTreeSet::new();
        for (tag, path) in &self.files {
            if !is_valid_locale_tag(tag)
                || !seen_lower.insert(tag.to_ascii_lowercase())
                || !is_safe_asset_path(path, ".json")
            {
                return Err("invalid locale file declaration");
            }
        }
        Ok(())
    }

    /// Resolves the best available locale tag declared in [`Self::files`].
    pub fn resolve_locale(
        &self,
        explicit_user_locale: Option<&str>,
        system_locales: &[&str],
    ) -> String {
        let available: Vec<&str> = self.files.keys().map(String::as_str).collect();
        resolve_locale_tag(
            explicit_user_locale,
            system_locales,
            &available,
            &self.default_locale,
        )
    }
}

/// Packaged locale message catalog loaded from `assets/*.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocaleCatalog {
    pub messages: BTreeMap<String, String>,
}

impl LocaleCatalog {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.messages.len() > MAX_LOCALE_MESSAGES {
            return Err("too many locale messages");
        }
        for (key, value) in &self.messages {
            if !is_valid_id(key)
                || value.len() > MAX_LOCALE_MESSAGE_BYTES
                || has_disallowed_text_char(value)
            {
                return Err("invalid locale message entry");
            }
        }
        Ok(())
    }

    /// Looks up `key` in `self`, falling back to the whole message in `default_catalog`
    /// if the key is absent from `self`.
    pub fn lookup<'a>(&'a self, default_catalog: &'a LocaleCatalog, key: &str) -> Option<&'a str> {
        self.messages
            .get(key)
            .or_else(|| default_catalog.messages.get(key))
            .map(String::as_str)
    }

    /// Looks up `key` (with whole-message fallback to `default_catalog`) and formats
    /// bounded `{name}` placeholders without nested expansion.
    pub fn render(
        &self,
        default_catalog: &LocaleCatalog,
        key: &str,
        params: &BTreeMap<String, String>,
    ) -> Option<String> {
        format_message_with_fallback(self, default_catalog, key, params)
    }

    pub fn key_set(&self) -> BTreeSet<String> {
        self.messages.keys().cloned().collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedLocale {
    normalized: String,
    language: String,
    script: Option<String>,
    region: Option<String>,
}

impl ParsedLocale {
    fn parse(raw: &str, allow_posix_syntax: bool) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 64 || !trimmed.is_ascii() {
            return None;
        }
        let cleaned = if allow_posix_syntax {
            let no_encoding = trimmed.split('.').next().unwrap_or(trimmed);
            no_encoding.split('@').next().unwrap_or(no_encoding)
        } else {
            if trimmed.contains(['_', '.', '@', ' ']) {
                return None;
            }
            trimmed
        };
        if cleaned.is_empty() || cleaned.len() > 32 {
            return None;
        }
        let parts: Vec<&str> = if allow_posix_syntax {
            cleaned.split(['-', '_']).collect()
        } else {
            cleaned.split('-').collect()
        };
        if parts.is_empty() || parts.len() > 5 || parts.iter().any(|p| p.is_empty()) {
            return None;
        }

        // 1. Primary language subtag: 2..=3 ASCII letters.
        let lang_raw = parts[0];
        if !(2..=3).contains(&lang_raw.len()) || !lang_raw.bytes().all(|b| b.is_ascii_alphabetic())
        {
            return None;
        }
        let language = lang_raw.to_ascii_lowercase();
        let mut idx = 1usize;

        // 2. Optional script subtag: 4 ASCII letters.
        let mut script = None;
        if idx < parts.len()
            && parts[idx].len() == 4
            && parts[idx].bytes().all(|b| b.is_ascii_alphabetic())
        {
            script = Some(titlecase_ascii(parts[idx]));
            idx += 1;
        }

        // 3. Optional region subtag: 2 ASCII letters or 3 ASCII digits.
        let mut region = None;
        if idx < parts.len() {
            let seg = parts[idx];
            let is_alpha_region = seg.len() == 2 && seg.bytes().all(|b| b.is_ascii_alphabetic());
            let is_num_region = seg.len() == 3 && seg.bytes().all(|b| b.is_ascii_digit());
            if is_alpha_region || is_num_region {
                region = Some(seg.to_ascii_uppercase());
                idx += 1;
            }
        }

        // 4. Optional variant subtags (BCP-47: 5..=8 alnum or digit + 3 alnum).
        let mut variants = Vec::new();
        while idx < parts.len() {
            let seg = parts[idx];
            let valid_variant = if seg.len() == 4 {
                seg.as_bytes()[0].is_ascii_digit() && seg.bytes().all(|b| b.is_ascii_alphanumeric())
            } else {
                (5..=8).contains(&seg.len()) && seg.bytes().all(|b| b.is_ascii_alphanumeric())
            };
            if !valid_variant {
                return None;
            }
            variants.push(seg.to_ascii_lowercase());
            idx += 1;
        }

        let mut normalized = language.clone();
        if let Some(s) = &script {
            normalized.push('-');
            normalized.push_str(s);
        }
        if let Some(r) = &region {
            normalized.push('-');
            normalized.push_str(r);
        }
        for v in variants {
            normalized.push('-');
            normalized.push_str(&v);
        }

        Some(Self {
            normalized,
            language,
            script,
            region,
        })
    }

    /// Infers CLDR likely script for script-sensitive languages so `zh-TW`/`zh-HK`/`zh-MO`
    /// resolve to `Hant`, `zh-CN`/`zh-SG`/`zh` resolve to `Hans`, and `zh-Hant` NEVER maps
    /// to `zh-Hans`.
    fn effective_script(&self) -> Option<&str> {
        if let Some(explicit) = self.script.as_deref() {
            return Some(explicit);
        }
        match self.language.as_str() {
            "zh" => match self.region.as_deref() {
                Some("TW" | "HK" | "MO") => Some("Hant"),
                _ => Some("Hans"),
            },
            "sr" => Some("Cyrl"),
            "uz" => match self.region.as_deref() {
                Some("AF") => Some("Arab"),
                _ => Some("Latn"),
            },
            "az" => match self.region.as_deref() {
                Some("IR") => Some("Arab"),
                _ => Some("Latn"),
            },
            "mn" => match self.region.as_deref() {
                Some("CN") => Some("Mong"),
                _ => Some("Cyrl"),
            },
            _ => None,
        }
    }
}

fn titlecase_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (i, b) in s.bytes().enumerate() {
        let ch = if i == 0 {
            b.to_ascii_uppercase()
        } else {
            b.to_ascii_lowercase()
        };
        out.push(ch as char);
    }
    out
}

/// Validates a canonical BCP-47 locale tag for `PluginLocalesSpec` declarations.
pub fn is_valid_locale_tag(tag: &str) -> bool {
    ParsedLocale::parse(tag, false).is_some()
}

fn match_single_locale<'a>(
    requested: &ParsedLocale,
    candidates: &[(&'a str, ParsedLocale)],
) -> Option<&'a str> {
    // Tier 1: Exact normalized tag match (e.g. `zh-Hant-TW` == `zh-Hant-TW`, `en-US` == `en-US`).
    if let Some((raw, _)) = candidates
        .iter()
        .find(|(_, cand)| cand.normalized.eq_ignore_ascii_case(&requested.normalized))
    {
        return Some(*raw);
    }

    let req_script = requested.effective_script();
    let script_compatible = |cand: &ParsedLocale| -> bool {
        if cand.language != requested.language {
            return false;
        }
        match (req_script, cand.effective_script()) {
            (Some(a), Some(b)) => a == b,
            (None, None) => true,
            _ => false,
        }
    };

    // Tier 2: Same (language, effective_script, region) — e.g. `zh-TW` <-> `zh-Hant-TW`.
    if requested.region.is_some()
        && let Some((raw, _)) = candidates
            .iter()
            .find(|(_, cand)| script_compatible(cand) && cand.region == requested.region)
    {
        return Some(*raw);
    }

    // Tier 3: Same (language, effective_script) with generic (region-less) catalog — e.g.
    // `zh-Hant-TW` -> `zh-Hant`, `zh-CN` -> `zh-Hans`, `en-GB` -> `en`.
    if let Some((raw, _)) = candidates
        .iter()
        .find(|(_, cand)| script_compatible(cand) && cand.region.is_none())
    {
        return Some(*raw);
    }

    // Tier 4: Same (language, effective_script) with another compatible region — e.g.
    // `zh-Hant-HK` -> `zh-Hant-TW`, `en-AU` -> `en-US`.
    candidates
        .iter()
        .find(|(_, cand)| script_compatible(cand))
        .map(|(raw, _)| *raw)
}

/// Resolves the active plugin locale tag using strict BCP-47 script-compatible matching:
/// 1. If `explicit_user_locale` is `Some` and non-empty, resolves against it only (never
///    silently overriding an explicit user preference with `system_locales`).
/// 2. Otherwise iterates `system_locales` in preference order until a compatible catalog matches.
/// 3. Never maps incompatible scripts across each other (e.g. `zh-Hant` NEVER maps to `zh-Hans`).
/// 4. Falls back to `default_tag` when no compatible catalog is available.
pub fn resolve_locale_tag(
    explicit_user_locale: Option<&str>,
    system_locales: &[&str],
    available_tags: &[&str],
    default_tag: &str,
) -> String {
    let parsed_available: Vec<(&str, ParsedLocale)> = available_tags
        .iter()
        .filter_map(|&tag| ParsedLocale::parse(tag, false).map(|p| (tag, p)))
        .collect();

    if let Some(explicit) = explicit_user_locale
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(req) = ParsedLocale::parse(explicit, true)
            && let Some(matched) = match_single_locale(&req, &parsed_available)
        {
            return matched.to_owned();
        }
        return fallback_default(available_tags, default_tag);
    }

    for &sys in system_locales {
        if let Some(req) = ParsedLocale::parse(sys, true)
            && let Some(matched) = match_single_locale(&req, &parsed_available)
        {
            return matched.to_owned();
        }
    }

    fallback_default(available_tags, default_tag)
}

fn fallback_default(available_tags: &[&str], default_tag: &str) -> String {
    available_tags
        .iter()
        .find(|tag| tag.eq_ignore_ascii_case(default_tag))
        .copied()
        .unwrap_or(default_tag)
        .to_owned()
}

fn push_bounded(out: &mut String, s: &str) {
    let remaining = MAX_FORMATTED_MESSAGE_BYTES.saturating_sub(out.len());
    if remaining == 0 || s.is_empty() {
        return;
    }
    if s.len() <= remaining {
        out.push_str(s);
        return;
    }
    let mut end = remaining;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    out.push_str(&s[..end]);
}

fn is_placeholder_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Formats bounded `{name}` placeholders strictly in a single linear pass, returning `None` if
/// the template contains unescaped unmatched `{` / `}` braces or an invalid placeholder name.
///
/// - `{{` and `}}` unescape to literal `{` and `}`.
/// - Parameter values are inserted literally without re-scanning (no nested expansion, no scripting).
/// - Unknown valid placeholders remain untouched as `{name}`.
/// - Output is strictly capped at [`MAX_FORMATTED_MESSAGE_BYTES`] on a valid UTF-8 boundary.
pub fn format_message_strict(template: &str, params: &BTreeMap<String, String>) -> Option<String> {
    let mut out = String::with_capacity(template.len().min(MAX_FORMATTED_MESSAGE_BYTES));
    let bytes = template.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                    push_bounded(&mut out, "{");
                    i += 2;
                    continue;
                }
                let rel_close = bytes[i + 1..].iter().position(|&b| b == b'}')?;
                let name = &template[i + 1..i + 1 + rel_close];
                if !is_placeholder_name(name) {
                    return None;
                }
                if let Some(val) = params.get(name) {
                    push_bounded(&mut out, val);
                } else {
                    push_bounded(&mut out, &template[i..=i + 1 + rel_close]);
                }
                i += rel_close + 2;
            }
            b'}' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'}' {
                    push_bounded(&mut out, "}");
                    i += 2;
                } else {
                    return None;
                }
            }
            _ => {
                let start = i;
                while i < bytes.len() && bytes[i] != b'{' && bytes[i] != b'}' {
                    i += 1;
                }
                push_bounded(&mut out, &template[start..i]);
            }
        }
    }

    Some(out)
}

/// Formats bounded `{name}` placeholders in a single linear pass:
/// - `{{` and `}}` unescape to literal `{` and `}`.
/// - Parameter values are inserted literally without re-scanning (no nested expansion, no scripting).
/// - Unknown placeholders remain untouched as `{name}`.
/// - Output is strictly capped at [`MAX_FORMATTED_MESSAGE_BYTES`] on a valid UTF-8 boundary.
pub fn format_message(template: &str, params: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len().min(MAX_FORMATTED_MESSAGE_BYTES));
    let bytes = template.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() && out.len() < MAX_FORMATTED_MESSAGE_BYTES {
        match bytes[i] {
            b'{' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                    push_bounded(&mut out, "{");
                    i += 2;
                    continue;
                }
                if let Some(rel_close) = bytes[i + 1..].iter().position(|&b| b == b'}') {
                    let name = &template[i + 1..i + 1 + rel_close];
                    if is_placeholder_name(name) {
                        if let Some(val) = params.get(name) {
                            push_bounded(&mut out, val);
                        } else {
                            push_bounded(&mut out, &template[i..=i + 1 + rel_close]);
                        }
                        i += rel_close + 2;
                        continue;
                    }
                }
                push_bounded(&mut out, "{");
                i += 1;
            }
            b'}' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'}' {
                    push_bounded(&mut out, "}");
                    i += 2;
                } else {
                    push_bounded(&mut out, "}");
                    i += 1;
                }
            }
            _ => {
                let start = i;
                while i < bytes.len() && bytes[i] != b'{' && bytes[i] != b'}' {
                    i += 1;
                }
                push_bounded(&mut out, &template[start..i]);
            }
        }
    }

    out
}

/// Looks up `key` in `active` with whole-message fallback to `default`, then formats via
/// [`format_message_strict`]. If `active`'s template is missing or contains malformed
/// placeholders, the entire message falls back cleanly to `default`.
pub fn format_message_with_fallback(
    active: &LocaleCatalog,
    default: &LocaleCatalog,
    key: &str,
    params: &BTreeMap<String, String>,
) -> Option<String> {
    if let Some(template) = active.messages.get(key)
        && let Some(rendered) = format_message_strict(template, params)
    {
        return Some(rendered);
    }
    let fallback = default.messages.get(key)?;
    Some(
        format_message_strict(fallback, params).unwrap_or_else(|| format_message(fallback, params)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales_spec_and_catalog_validate_strictly() {
        let spec: PluginLocalesSpec = serde_json::from_str(
            r#"{
                "default_locale": "en",
                "files": {
                    "en": "assets/locales/en.json",
                    "zh-Hans": "assets/locales/zh-Hans.json",
                    "zh-Hant": "assets/locales/zh-Hant.json"
                }
            }"#,
        )
        .unwrap();
        assert!(spec.validate().is_ok());

        // Missing default locale in files rejected.
        let mut missing_default = spec.clone();
        missing_default.default_locale = "ja".into();
        assert!(missing_default.validate().is_err());

        // Unsafe path rejected.
        let mut bad_path = spec.clone();
        bad_path
            .files
            .insert("ja".into(), "../outside/ja.json".into());
        assert!(bad_path.validate().is_err());

        // Case-insensitive duplicate tags rejected.
        let mut dup_case = spec.clone();
        dup_case
            .files
            .insert("EN".into(), "assets/locales/en2.json".into());
        assert!(dup_case.validate().is_err());

        // Unknown fields rejected.
        assert!(
            serde_json::from_str::<PluginLocalesSpec>(
                r#"{"default_locale":"en","files":{"en":"assets/en.json"},"extra":1}"#
            )
            .is_err()
        );

        let catalog: LocaleCatalog = serde_json::from_str(
            r#"{"messages":{"player.play":"Play","player.seek":"Seek to {time}"}}"#,
        )
        .unwrap();
        assert!(catalog.validate().is_ok());
        assert!(serde_json::from_str::<LocaleCatalog>(r#"{"messages":{},"extra":true}"#).is_err());
    }

    #[test]
    fn bcp47_resolver_preserves_script_boundary_for_zh_hant_vs_zh_hans() {
        let hans_only = &["en", "zh-Hans"];
        let both_zh = &["en", "zh-Hans", "zh-Hant"];

        // CRITICAL: zh-Hant / zh-TW / zh-HK / zh-MO MUST NEVER map to zh-Hans!
        for hant_tag in [
            "zh-Hant",
            "zh-Hant-TW",
            "zh-TW",
            "zh-HK",
            "zh-MO",
            "zh_TW.UTF-8",
        ] {
            assert_eq!(
                resolve_locale_tag(Some(hant_tag), &["zh-Hans"], hans_only, "en"),
                "en",
                "{hant_tag} must fall back to default, never zh-Hans"
            );
            assert_eq!(
                resolve_locale_tag(None, &[hant_tag], hans_only, "en"),
                "en",
                "system {hant_tag} must fall back to default, never zh-Hans"
            );
            assert_eq!(
                resolve_locale_tag(Some(hant_tag), &[], both_zh, "en"),
                "zh-Hant",
                "{hant_tag} should match zh-Hant when available"
            );
        }

        // Symmetrically: zh-Hans / zh-CN / zh-SG MUST NEVER map to zh-Hant!
        let hant_only = &["en", "zh-Hant"];
        for hans_tag in ["zh-Hans", "zh-Hans-CN", "zh-CN", "zh-SG", "zh_CN.UTF-8"] {
            assert_eq!(
                resolve_locale_tag(Some(hans_tag), &[], hant_only, "en"),
                "en",
                "{hans_tag} must never map to zh-Hant"
            );
            assert_eq!(
                resolve_locale_tag(Some(hans_tag), &[], both_zh, "en"),
                "zh-Hans",
                "{hans_tag} should match zh-Hans"
            );
        }

        // System fallback skips incompatible zh-Hant and picks next compatible system locale.
        assert_eq!(
            resolve_locale_tag(
                None,
                &["zh-Hant-TW", "ja-JP"],
                &["en", "zh-Hans", "ja"],
                "en"
            ),
            "ja"
        );

        // Exact match wins over generic language match.
        assert_eq!(
            resolve_locale_tag(Some("en-GB"), &[], &["en", "en-GB", "en-US"], "en"),
            "en-GB"
        );
        assert_eq!(
            resolve_locale_tag(Some("en-AU"), &[], &["en", "en-GB"], "zh-Hans"),
            "en"
        );
        assert_eq!(
            resolve_locale_tag(Some("en-AU"), &[], &["en-GB", "zh-Hans"], "zh-Hans"),
            "en-GB"
        );
    }

    #[test]
    fn format_message_is_bounded_non_recursive_and_falls_back_whole_message() {
        let params = BTreeMap::from([
            ("name".into(), "{secret}".into()),
            ("secret".into(), "LEAKED".into()),
            ("count".into(), "3".into()),
        ]);

        // Zero nested expansion: `{name}` expands to literal `"{secret}"`, NOT `"LEAKED"`.
        assert_eq!(
            format_message("Hello {name} ({count}) {{literal}} {missing}", &params),
            "Hello {secret} (3) {literal} {missing}"
        );

        // Output is bounded on UTF-8 boundaries.
        let huge = BTreeMap::from([("big".into(), "中".repeat(2000))]);
        let formatted = format_message("prefix:{big}", &huge);
        assert!(formatted.len() <= MAX_FORMATTED_MESSAGE_BYTES);
        assert!(formatted.starts_with("prefix:"));

        // Whole-message fallback to default catalog when key is missing in active locale.
        let zh = LocaleCatalog {
            messages: BTreeMap::from([
                ("stop".into(), "停止".into()),
                ("broken_open".into(), "损坏 {unclosed".into()),
                ("broken_close".into(), "多余 } 括号".into()),
                ("broken_name".into(), "非法 {bad name}".into()),
            ]),
        };
        let default = LocaleCatalog {
            messages: BTreeMap::from([
                ("play".into(), "Play {title}".into()),
                ("stop".into(), "Stop".into()),
                ("broken_open".into(), "Safe Open {title}".into()),
                ("broken_close".into(), "Safe Close {title}".into()),
                ("broken_name".into(), "Safe Name {title}".into()),
            ]),
        };
        let p = BTreeMap::from([("title".into(), "Iris".into())]);
        assert_eq!(
            zh.render(&default, "play", &p).as_deref(),
            Some("Play Iris")
        );
        assert_eq!(zh.render(&default, "stop", &p).as_deref(), Some("停止"));
        assert_eq!(
            zh.render(&default, "broken_open", &p).as_deref(),
            Some("Safe Open Iris")
        );
        assert_eq!(
            zh.render(&default, "broken_close", &p).as_deref(),
            Some("Safe Close Iris")
        );
        assert_eq!(
            zh.render(&default, "broken_name", &p).as_deref(),
            Some("Safe Name Iris")
        );
        assert_eq!(zh.render(&default, "unknown", &p), None);
        assert_eq!(
            format_message_strict("Ok {{braces}} {title}", &p).as_deref(),
            Some("Ok {braces} Iris")
        );
        assert_eq!(format_message_strict("Bad {unclosed", &p), None);
        assert_eq!(format_message_strict("Bad } stray", &p), None);
        assert_eq!(format_message_strict("Bad {}", &p), None);
    }
}
