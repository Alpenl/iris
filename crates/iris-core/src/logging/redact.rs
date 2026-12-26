//! Privacy-first PII, path, and credential redaction for logs and structured telemetry events.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::sync::{OnceLock, PoisonError, RwLock};

use serde_json::Value;
use url::Url;

const REDACTED: &str = "<redacted>";
const MAX_DYNAMIC_KEYS: usize = 1024;
const MAX_TRACKED_SECRETS: usize = 256;
const MIN_TRACKED_SECRET_LEN: usize = 8;

#[derive(Default)]
struct RedactionRegistry {
    dynamic_keys: Vec<String>,
    /// Pre-sorted by descending byte length so longest secrets are replaced first on read.
    secrets: Vec<String>,
}

fn registry() -> &'static RwLock<RedactionRegistry> {
    static REGISTRY: OnceLock<RwLock<RedactionRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(RedactionRegistry::default()))
}

#[cfg(test)]
const SENSITIVE_KEYS: &[&str] = &[
    "proxy-authorization",
    "authorization",
    "x-api-key",
    "set-cookie",
    "cookie",
    "access_token",
    "refresh_token",
    "id_token",
    "csrf_token",
    "oauth_token",
    "oauth_signature",
    "client_secret",
    "access_key",
    "access-key",
    "auth_key",
    "auth-key",
    "token",
    "password",
    "passwd",
    "secret",
    "signature",
    "api_key",
    "api-key",
    "apikey",
];

const SENSITIVE_PATTERNS: &[&str] = &[
    "cookie",
    "token",
    "csrf",
    "xsrf",
    "sessionid",
    "sessid",
    "secret",
    "password",
    "passwd",
    "apikey",
    "api_key",
    "api-key",
    "authorization",
    "signature",
    "auth_key",
    "auth-key",
    "authkey",
    "access_key",
    "access-key",
    "accesskey",
];

/// Registers plugin-declared sensitive field/cookie/parameter names for log redaction.
pub fn register_sensitive_keys<I, S>(keys: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut reg = registry().write().unwrap_or_else(PoisonError::into_inner);
    for raw in keys {
        let lower = raw.as_ref().trim().to_ascii_lowercase();
        let trimmed = lower.trim_matches(['_', '-', '.']);
        if trimmed.len() < 3 || lower.len() > 128 || !lower.bytes().all(is_key_char) {
            continue;
        }
        for candidate in [lower.as_str(), trimmed] {
            if reg.dynamic_keys.len() < MAX_DYNAMIC_KEYS
                && !reg.dynamic_keys.iter().any(|k| k == candidate)
            {
                reg.dynamic_keys.push(candidate.to_owned());
            }
        }
    }
}

/// Tracks an active credential value observed by `CredentialVault` so bare occurrences
/// without a recognizable key name are still scrubbed from logs and structured events.
pub(crate) fn record_secret_value(secret: &str) {
    let secret = strip_log_controls(secret);
    let trimmed = secret.trim();
    if trimmed.len() < MIN_TRACKED_SECRET_LEN
        || trimmed.len() > 2048
        || trimmed.contains(REDACTED)
        || trimmed.contains("<USER_HOME>")
    {
        return;
    }
    let mut reg = registry().write().unwrap_or_else(PoisonError::into_inner);
    if !reg.secrets.iter().any(|s| s == trimmed) {
        if reg.secrets.len() >= MAX_TRACKED_SECRETS {
            reg.secrets.pop();
        }
        reg.secrets.push(trimmed.to_owned());
        reg.secrets.sort_by_key(|s| Reverse(s.len()));
    }
}

fn is_sensitive_key_ci(raw: &str) -> bool {
    if raw.trim_matches(['_', '-', '.']).is_empty() {
        return false;
    }
    let lower = raw.to_ascii_lowercase();
    let trimmed = lower.trim_matches(['_', '-', '.']);
    if SENSITIVE_PATTERNS.iter().any(|pat| trimmed.contains(pat)) {
        return true;
    }
    let reg = registry().read().unwrap_or_else(PoisonError::into_inner);
    if reg.dynamic_keys.is_empty() {
        return false;
    }
    let tail = trimmed
        .rsplit_once('.')
        .map(|(_, t)| t.trim_matches(['_', '-']));
    reg.dynamic_keys
        .iter()
        .any(|k| k == &lower || k == trimmed || tail == Some(k.as_str()))
}

/// Extracts only `host` (and non-default port if present) from a URL, never exposing
/// userinfo, paths, or query parameters.
pub fn url_host(raw: &str) -> String {
    match Url::parse(raw.trim()) {
        Ok(url) => match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_owned(),
            _ => "<unknown-host>".to_owned(),
        },
        Err(_) => "<invalid-url>".to_owned(),
    }
}

/// Redacts credentials, paths beyond origin, query strings, and fragments from a URL.
pub(super) fn redact_url(raw: &str) -> String {
    match Url::parse(raw.trim()) {
        Ok(url) => {
            let scheme = url.scheme();
            // mpv's pseudo-URLs carry opaque user/media data in the authority
            // slot.  Treat that slot as payload instead of exposing its first
            // token as a host in diagnostics.
            if matches!(scheme, "iris-plugin" | "lavfi" | "memory") {
                return format!("{scheme}://{REDACTED}");
            }
            match (url.host_str(), url.port()) {
                (Some(host), Some(port)) => format!("{scheme}://{host}:{port}/{REDACTED}"),
                (Some(host), None) => format!("{scheme}://{host}/{REDACTED}"),
                _ => format!("{scheme}://{REDACTED}"),
            }
        }
        Err(_) => REDACTED.to_owned(),
    }
}

fn is_clean_plain_ascii(bytes: &[u8]) -> bool {
    for (i, &b) in bytes.iter().enumerate() {
        if (b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t'))
            || b >= 0x7F
            || matches!(b, b':' | b'=' | b'/' | b'\\' | b'@')
            || ((b | 0x20) == b'b'
                && (i == 0 || !is_key_start_char(bytes[i - 1]))
                && match_auth_scheme_ci(bytes, i).is_some())
        {
            return false;
        }
    }
    true
}

pub(super) fn redact_text_cow(raw: &str) -> Cow<'_, str> {
    if is_clean_plain_ascii(raw.as_bytes()) {
        return redact_tracked_secrets_cow(Cow::Borrowed(raw));
    }
    // Filtering after secret detection could reconstruct a previously split
    // URL, field name, or credential in the resulting diagnostic.
    let mut text = strip_log_controls(raw);
    if let Cow::Owned(redacted) = redact_embedded_urls_cow(&text) {
        text = Cow::Owned(redacted);
    }
    if let Cow::Owned(redacted) = redact_home_paths_cow(&text) {
        text = Cow::Owned(redacted);
    }
    if let Cow::Owned(redacted) = redact_secret_assignments_cow(&text) {
        text = Cow::Owned(redacted);
    }
    redact_tracked_secrets_cow(text)
}

/// Sanitizes arbitrary diagnostic text by removing user home directory names,
/// embedded URL credentials/queries, secret key-value pairs, and vault secret values.
pub fn redact_text(raw: &str) -> String {
    redact_text_cow(raw).into_owned()
}

fn redact_tracked_secrets_cow(text: Cow<'_, str>) -> Cow<'_, str> {
    if text.len() < MIN_TRACKED_SECRET_LEN {
        return text;
    }
    let reg = registry().read().unwrap_or_else(PoisonError::into_inner);
    if reg.secrets.is_empty() {
        return text;
    }
    let mut owned: Option<String> = None;
    for secret in &reg.secrets {
        if secret.len() <= text.len() {
            let current = owned.as_deref().unwrap_or(&text);
            if current.contains(secret.as_str()) {
                owned = Some(current.replace(secret.as_str(), REDACTED));
            }
        }
    }
    owned.map_or(text, Cow::Owned)
}

fn strip_log_controls(text: &str) -> Cow<'_, str> {
    if crate::text::has_disallowed_multiline_char(text) {
        Cow::Owned(
            text.chars()
                .filter(|&c| !crate::text::is_disallowed_multiline_char(c))
                .collect(),
        )
    } else {
        Cow::Borrowed(text)
    }
}

fn redact_owned(text: String) -> String {
    match redact_text_cow(&text) {
        Cow::Borrowed(_) => text,
        Cow::Owned(redacted) => redacted,
    }
}

/// Recursively sanitizes all strings and sensitive field keys inside structured JSON payloads.
pub fn redact_json(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_owned(s)),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_json).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    // Decide whether to hide the value before masking the key itself.
                    let sensitive = is_sensitive_key_ci(&strip_log_controls(&k));
                    let k = redact_owned(k);
                    if sensitive {
                        (k, Value::String(REDACTED.to_owned()))
                    } else {
                        (k, redact_json(v))
                    }
                })
                .collect(),
        ),
        other => other,
    }
}

fn redact_home_paths_cow(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    if !bytes.iter().any(|&b| b == b'/' || b == b'\\') {
        return Cow::Borrowed(input);
    }
    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        // Match Windows drive user profiles: `C:\Users\<name>\` or `C:/Users/<name>/`
        if matches!(b, b'\\' | b'/')
            && i >= 2
            && i - 2 >= copied
            && bytes[i - 1] == b':'
            && bytes[i - 2].is_ascii_alphabetic()
            && i + 7 < bytes.len()
            && bytes[i + 1..i + 6].eq_ignore_ascii_case(b"users")
            && matches!(bytes[i + 6], b'\\' | b'/')
        {
            let match_start = i - 2;
            let name_start = i + 7;
            // Scan up to the next path separator first so Windows profile names containing
            // spaces (`C:\Users\John Doe\...` or mixed-separator `C:\Users\John Doe/AppData/...`)
            // are fully redacted without eating unrelated prose when no trailing separator exists.
            let mut end = {
                let mut scan = name_start;
                let mut found_sep = None;
                while scan < bytes.len() && scan - name_start <= 128 {
                    let c = bytes[scan];
                    if matches!(c, b'\\' | b'/') {
                        if scan > name_start && bytes[scan - 1] != b' ' {
                            found_sep = Some(scan);
                        }
                        break;
                    }
                    if matches!(
                        c,
                        b'\r'
                            | b'\n'
                            | b'\t'
                            | b'"'
                            | b'\''
                            | b')'
                            | b']'
                            | b','
                            | b':'
                            | b'*'
                            | b'?'
                            | b'<'
                            | b'>'
                            | b'|'
                    ) {
                        break;
                    }
                    scan += 1;
                }
                found_sep.unwrap_or_else(|| {
                    let mut token_end = name_start;
                    while token_end < bytes.len()
                        && bytes[token_end] != b'\\'
                        && bytes[token_end] != b'/'
                        && !bytes[token_end].is_ascii_whitespace()
                        && !matches!(bytes[token_end], b'"' | b'\'' | b')' | b']' | b',')
                    {
                        token_end += 1;
                    }
                    token_end
                })
            };
            if end > name_start {
                let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                buf.push_str(&input[copied..match_start]);
                buf.push_str("<USER_HOME>");
                if end < bytes.len() && matches!(bytes[end], b'\\' | b'/') {
                    buf.push(bytes[end] as char);
                    end += 1;
                }
                copied = end;
                i = end;
                continue;
            }
        }
        // Match Unix home profiles: `/Users/<name>/` or `/home/<name>/`
        if b == b'/' && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let prefix_len = if bytes[i..].starts_with(b"/Users/") {
                Some(7usize)
            } else if bytes[i..].starts_with(b"/home/") {
                Some(6usize)
            } else {
                None
            };
            if let Some(plen) = prefix_len {
                let mut end = i + plen;
                while end < bytes.len()
                    && bytes[end] != b'/'
                    && !bytes[end].is_ascii_whitespace()
                    && !matches!(bytes[end], b'"' | b'\'' | b')' | b']' | b',')
                {
                    end += 1;
                }
                if end > i + plen {
                    let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                    buf.push_str(&input[copied..i]);
                    buf.push_str("<USER_HOME>");
                    if end < bytes.len() && bytes[end] == b'/' {
                        buf.push('/');
                        end += 1;
                    }
                    copied = end;
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

fn update_unclosed_delimiters(
    segment: &str,
    parens: &mut usize,
    brackets: &mut usize,
    braces: &mut usize,
) {
    for b in segment.bytes() {
        match b {
            b'(' => *parens += 1,
            b')' => *parens = parens.saturating_sub(1),
            b'[' => *brackets += 1,
            b']' => *brackets = brackets.saturating_sub(1),
            b'{' => *braces += 1,
            b'}' => *braces = braces.saturating_sub(1),
            _ => {}
        }
    }
}

fn url_token_end(
    candidate: &str,
    outer_parens: &mut usize,
    outer_brackets: &mut usize,
    outer_braces: &mut usize,
    mut enclosed_single_quote: bool,
) -> usize {
    let mut end = candidate
        .find(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '"' | '<' | '>' | '\\'))
        .unwrap_or(candidate.len());
    let (mut p_open, mut p_close) = (0usize, 0usize);
    let (mut b_open, mut b_close) = (0usize, 0usize);
    let (mut c_open, mut c_close) = (0usize, 0usize);
    for byte in candidate[..end].bytes() {
        match byte {
            b'(' => p_open += 1,
            b')' => p_close += 1,
            b'[' => b_open += 1,
            b']' => b_close += 1,
            b'{' => c_open += 1,
            b'}' => c_close += 1,
            _ => {}
        }
    }
    let bytes = candidate.as_bytes();
    while end > 0 {
        match bytes[end - 1] {
            b')' if p_close > p_open && *outer_parens > 0 => {
                p_close -= 1;
                *outer_parens -= 1;
                end -= 1;
            }
            b']' if b_close > b_open && *outer_brackets > 0 => {
                b_close -= 1;
                *outer_brackets -= 1;
                end -= 1;
            }
            b'}' if c_close > c_open && *outer_braces > 0 => {
                c_close -= 1;
                *outer_braces -= 1;
                end -= 1;
            }
            b'\'' if enclosed_single_quote => {
                enclosed_single_quote = false;
                end -= 1;
            }
            _ => break,
        }
    }
    end
}

fn redact_embedded_urls_cow(input: &str) -> Cow<'_, str> {
    let Some(first_pos) = find_url_scheme(input) else {
        return Cow::Borrowed(input);
    };
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let (mut parens, mut brackets, mut braces) = (0usize, 0usize, 0usize);
    let mut next_pos = Some(first_pos);
    while let Some(pos) = next_pos {
        let before = &rest[..pos];
        update_unclosed_delimiters(before, &mut parens, &mut brackets, &mut braces);
        let enclosed_single_quote = before.as_bytes().last() == Some(&b'\'');
        out.push_str(before);
        let candidate = &rest[pos..];
        let end = url_token_end(
            candidate,
            &mut parens,
            &mut brackets,
            &mut braces,
            enclosed_single_quote,
        );
        let raw_url = &candidate[..end];
        out.push_str(&redact_url(raw_url));
        rest = &candidate[end..];
        next_pos = find_url_scheme(rest);
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn find_url_scheme(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    while i + 3 <= b.len() {
        if b[i] == b':' && b[i + 1] == b'/' && b[i + 2] == b'/' {
            // URI schemes are ASCII and begin with a letter, followed by
            // letters, digits, `+`, `-`, or `.`.  Keep this syntactic check
            // generic so plugin and mpv-private schemes cannot bypass the
            // single URL redaction path merely because they are new.
            let mut start = i;
            while start > 0
                && (b[start - 1].is_ascii_alphanumeric()
                    || matches!(b[start - 1], b'+' | b'-' | b'.'))
            {
                start -= 1;
            }
            if start < i && b[start].is_ascii_alphabetic() {
                return Some(start);
            }
        }
        i += 1;
    }
    None
}

enum RedactMode {
    Token,
    Quoted { quote: u8, slashes: usize },
    FullLine,
}

fn is_key_start_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn is_key_char(b: u8) -> bool {
    is_key_start_char(b) || b == b'.'
}

fn skip_hspace(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    pos
}

#[inline]
fn match_auth_scheme_ci(bytes: &[u8], pos: usize) -> Option<usize> {
    let rest = bytes.get(pos..)?;
    if rest.len() >= 7
        && rest[..6].eq_ignore_ascii_case(b"bearer")
        && matches!(rest[6], b' ' | b'\t')
    {
        return Some(skip_hspace(bytes, pos + 7));
    }
    if rest.len() >= 6
        && rest[..5].eq_ignore_ascii_case(b"basic")
        && matches!(rest[5], b' ' | b'\t')
    {
        return Some(skip_hspace(bytes, pos + 6));
    }
    None
}

fn preceding_quote(bytes: &[u8], pos: usize) -> Option<(u8, usize)> {
    let &q @ (b'"' | b'\'') = bytes.get(pos.checked_sub(1)?)? else {
        return None;
    };
    let mut slashes = 0;
    while pos >= 2 + slashes && bytes[pos - 2 - slashes] == b'\\' {
        slashes += 1;
    }
    (slashes + 1).is_power_of_two().then_some((q, slashes))
}

fn consume_matching_quote(bytes: &[u8], pos: usize, quote: u8, slashes: usize) -> Option<usize> {
    if pos + slashes >= bytes.len() {
        return None;
    }
    if bytes[pos..pos + slashes].iter().all(|&b| b == b'\\') && bytes[pos + slashes] == quote {
        Some(pos + slashes + 1)
    } else {
        None
    }
}

fn consume_any_open_quote(bytes: &[u8], pos: usize) -> Option<(usize, u8, usize)> {
    let mut slashes = 0;
    while bytes.get(pos + slashes) == Some(&b'\\') {
        slashes += 1;
    }
    let &q @ (b'"' | b'\'') = bytes.get(pos + slashes)? else {
        return None;
    };
    (slashes + 1)
        .is_power_of_two()
        .then_some((pos + slashes + 1, q, slashes))
}

fn scan_quoted_value(bytes: &[u8], mut pos: usize, quote: u8, slashes: usize) -> (usize, usize) {
    let step = slashes + 1;
    while pos < bytes.len() {
        if matches!(bytes[pos], b'\r' | b'\n') {
            return (pos, pos);
        }
        if bytes[pos] == b'\\' {
            let run_start = pos;
            while pos < bytes.len() && bytes[pos] == b'\\' {
                pos += 1;
            }
            if pos < bytes.len() && bytes[pos] == quote {
                let run = pos - run_start;
                if run < slashes {
                    let delim_start = pos - run;
                    return (delim_start, delim_start);
                }
                let inner_slashes = run - slashes;
                if (inner_slashes / step).is_multiple_of(2) {
                    let delim_start = pos - slashes;
                    return (delim_start, pos + 1);
                }
                pos += 1;
            }
            continue;
        }
        if bytes[pos] == quote {
            if slashes == 0 {
                return (pos, pos + 1);
            }
            return (pos, pos);
        }
        pos += 1;
    }
    (pos, pos)
}

#[inline]
fn contains_ascii_ci_word(haystack: &str, needle_lower: &[u8]) -> bool {
    let hb = haystack.as_bytes();
    let n = needle_lower.len();
    n <= hb.len() && hb.windows(n).any(|w| w.eq_ignore_ascii_case(needle_lower))
}

#[inline]
fn is_full_line_header_ci(key: &str) -> bool {
    contains_ascii_ci_word(key, b"cookie") || contains_ascii_ci_word(key, b"authorization")
}

fn redact_secret_assignments_cow(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if !is_key_start_char(bytes[i]) {
            i += 1;
            continue;
        }
        // We only land here at a word boundary because every non-matching word skips to `key_end`.
        let open_quote = preceding_quote(bytes, i);
        let mut key_end = i + 1;
        while key_end < bytes.len() && is_key_char(bytes[key_end]) {
            key_end += 1;
        }
        let mut matched: Option<(usize, RedactMode)> = None;
        let word_len = key_end - i;
        if (word_len == 6 || word_len == 5)
            && matches!(bytes.get(key_end), Some(b' ' | b'\t'))
            && let Some(val_start) = match_auth_scheme_ci(bytes, i)
        {
            let (val_start, mode) = match consume_any_open_quote(bytes, val_start) {
                Some((after_q, quote, slashes)) => (after_q, RedactMode::Quoted { quote, slashes }),
                None => (val_start, RedactMode::Token),
            };
            matched = Some((val_start, mode));
        }
        if matched.is_none() {
            let mut pos = key_end;
            let key_quoted = if let Some((q, slashes)) = open_quote
                && let Some(after_q) = consume_matching_quote(bytes, pos, q, slashes)
            {
                pos = after_q;
                true
            } else {
                false
            };
            if open_quote.is_none() || key_quoted {
                let after_ws = skip_hspace(bytes, pos);
                if matches!(bytes.get(after_ws), Some(b'=' | b':')) {
                    let raw_key = &input[i..key_end];
                    if is_sensitive_key_ci(raw_key) {
                        let mut val_start = skip_hspace(bytes, after_ws + 1);
                        let mode = if let Some((after_q, quote, slashes)) =
                            consume_any_open_quote(bytes, val_start)
                        {
                            val_start = after_q;
                            RedactMode::Quoted { quote, slashes }
                        } else if !key_quoted && is_full_line_header_ci(raw_key) {
                            RedactMode::FullLine
                        } else {
                            if let Some(after_scheme) = match_auth_scheme_ci(bytes, val_start) {
                                val_start = after_scheme;
                            }
                            if let Some((after_q, quote, slashes)) =
                                consume_any_open_quote(bytes, val_start)
                            {
                                val_start = after_q;
                                RedactMode::Quoted { quote, slashes }
                            } else {
                                RedactMode::Token
                            }
                        };
                        matched = Some((val_start, mode));
                    }
                }
            }
        }
        if let Some((val_start, mode)) = matched {
            let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
            buf.push_str(&input[copied..val_start]);
            buf.push_str(REDACTED);
            match mode {
                RedactMode::Quoted { quote, slashes } => {
                    let (val_end, close_end) = scan_quoted_value(bytes, val_start, quote, slashes);
                    buf.push_str(&input[val_end..close_end]);
                    i = close_end;
                }
                RedactMode::FullLine => {
                    let mut end = val_start;
                    while end < bytes.len() && !matches!(bytes[end], b'\r' | b'\n') {
                        end += 1;
                    }
                    i = end;
                }
                RedactMode::Token => {
                    let mut end = val_start;
                    while end < bytes.len()
                        && !matches!(
                            bytes[end],
                            b'&' | b';'
                                | b','
                                | b'\r'
                                | b'\n'
                                | b'"'
                                | b'\''
                                | b'\\'
                                | b' '
                                | b'\t'
                                | b')'
                                | b']'
                                | b'}'
                        )
                    {
                        end += 1;
                    }
                    i = end;
                }
            }
            copied = i;
        } else if let Some(dot_pos) = bytes[i..key_end].iter().position(|&b| b == b'.') {
            i += dot_pos + 1;
        } else {
            i = key_end;
        }
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

#[cfg(test)]
mod tests {
    use super::{SENSITIVE_KEYS, is_sensitive_key_ci};

    #[test]
    fn sensitive_key_bitmask_matches_all_canonical_keys_and_rejects_clean_keys() {
        for &key in SENSITIVE_KEYS {
            assert!(is_sensitive_key_ci(key), "missed key {key}");
            assert!(
                is_sensitive_key_ci(&key.to_ascii_uppercase()),
                "missed upper {key}"
            );
            assert!(
                is_sensitive_key_ci(&format!("_{key}-")),
                "missed trimmed {key}"
            );
        }
        for clean in [
            "width",
            "height",
            "fps",
            "hwdec",
            "codec",
            "subtitle",
            "duration",
            "buffering",
            "path",
            "host",
        ] {
            assert!(!is_sensitive_key_ci(clean), "false positive on {clean}");
        }
    }

    #[test]
    fn redaction_covers_media_proxy_file_schemes_and_windows_spaced_usernames() {
        use super::redact_text;

        assert_eq!(
            redact_text("open rtsp://admin:secret@cam.local:554/live?token=1"),
            "open rtsp://cam.local:554/<redacted>"
        );
        assert_eq!(
            redact_text("mirror ftp://user:pw@files.example/pub/a.mp4"),
            "mirror ftp://files.example/<redacted>"
        );
        assert_eq!(
            redact_text("proxy socks5://u:p@127.0.0.1:1080/route"),
            "proxy socks5://127.0.0.1:1080/<redacted>"
        );
        assert_eq!(
            redact_text("dav webdav://u:p@nas.local:8443/Movies/ep1.mkv?sig=1"),
            "dav webdav://nas.local:8443/<redacted>"
        );
        assert_eq!(
            redact_text("dav davs://u:p@nas.local/Movies/ep1.mkv"),
            "dav davs://nas.local/<redacted>"
        );
        assert_eq!(
            redact_text("local file:///Users/alice/Videos/secret.mp4"),
            "local file://<redacted>"
        );
        assert_eq!(
            redact_text("local file:///C:/Users/John%20Doe/Videos/secret.mp4"),
            "local file://<redacted>"
        );

        let win_spaced =
            redact_text(r"Cannot open C:\Users\John Doe\AppData\Local\Iris\iris.log: denied");
        assert!(!win_spaced.contains("John"), "{win_spaced}");
        assert!(!win_spaced.contains("Doe"), "{win_spaced}");
        assert_eq!(
            win_spaced,
            r"Cannot open <USER_HOME>\AppData\Local\Iris\iris.log: denied"
        );

        let win_slash_spaced = redact_text("read C:/Users/Jane Mary Smith/Videos/clip.mp4 ok");
        assert_eq!(win_slash_spaced, "read <USER_HOME>/Videos/clip.mp4 ok");

        // Without trailing separator, prose after username is not swallowed.
        assert_eq!(
            redact_text(r"Failed opening C:\Users\alice from D:\media\a.mp4"),
            r"Failed opening <USER_HOME> from D:\media\a.mp4"
        );
    }

    #[test]
    fn redaction_covers_project_private_and_unknown_uri_schemes() {
        use super::redact_text;

        // Plugin source identities can contain private paths or query tokens.
        assert_eq!(
            redact_text("open iris-plugin://provider/private/source?token=secret"),
            "open iris-plugin://<redacted>"
        );
        // mpv pseudo-URLs put their payload in what URL parsers call the host.
        assert_eq!(
            redact_text("subtitle memory://WEBVTT-secret-content"),
            "subtitle memory://<redacted>"
        );
        assert_eq!(
            redact_text("filter lavfi://movie=private-filter"),
            "filter lavfi://<redacted>"
        );
        // A newly introduced or plugin-defined scheme must use the same path.
        assert_eq!(
            redact_text("fetch x://user:password@private.example/path?token=secret"),
            "fetch x://private.example/<redacted>"
        );
    }

    #[test]
    fn redaction_removes_terminal_and_bidirectional_controls() {
        use super::redact_text;

        let clean = redact_text("before\x1b[2J\x00middle\u{202E}rtl\u{2066}after\tline\nnext");
        assert_eq!(clean, "before[2Jmiddlertlafter\tline\nnext");
        assert_eq!(
            redact_text("to\x00ken=hidden ht\u{2066}tps://cdn.test/a?ticket=private"),
            "token=<redacted> https://cdn.test/<redacted>"
        );
        let fields = super::redact_json(serde_json::json!({
            "pass\u{202E}word": "hidden",
            "https://cdn.test/a?ticket=private": "safe"
        }));
        assert_eq!(fields["password"], "<redacted>");
        assert_eq!(fields["https://cdn.test/<redacted>"], "safe");
        assert!(!clean.chars().any(|c| {
            (c.is_control() && !matches!(c, '\r' | '\n' | '\t')) || crate::text::is_bidi_format(c)
        }));
    }

    #[test]
    fn redacts_mixed_separators_dotted_keys_prefixed_headers_and_eq_multi_token_credentials() {
        use super::{record_secret_value, redact_json, redact_text, redact_text_cow};
        use std::borrow::Cow;

        // 1. Clean ASCII fast-path returns Cow::Borrowed without allocation.
        assert!(matches!(
            redact_text_cow("playback started at frame 120"),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            redact_text_cow("seek completed: pos=42.50s speed=1.25x"),
            Cow::Borrowed(_)
        ));

        // 2. Mixed-separator Windows spaced usernames preserve actual matched separator.
        assert_eq!(
            redact_text(r"open C:\Users\John Doe/AppData/Local/Iris/iris.log failed"),
            "open <USER_HOME>/AppData/Local/Iris/iris.log failed"
        );
        assert_eq!(
            redact_text(r"open C:/Users/John Doe\AppData\Local\Iris\iris.log failed"),
            r"open <USER_HOME>\AppData\Local\Iris\iris.log failed"
        );

        // 3. Quoted and unquoted dotted/namespaced sensitive keys.
        assert_eq!(
            redact_text(
                r#"{"auth.token": "sec_tok", "oauth.client_secret": "sec_cli", "ok.host": "cdn"}"#
            ),
            r#"{"auth.token": "<redacted>", "oauth.client_secret": "<redacted>", "ok.host": "cdn"}"#
        );
        assert_eq!(
            redact_text("auth.token=sec_tok&oauth.client_secret=sec_cli&ui.scale=1"),
            "auth.token=<redacted>&oauth.client_secret=<redacted>&ui.scale=1"
        );

        // 4. `=`-assigned multi-token Authorization schemes, tab whitespace, and `cookie=`.
        assert_eq!(
            redact_text("Authorization=Token ghp_secret_pat_999"),
            "Authorization=<redacted>"
        );
        assert_eq!(
            redact_text(r#"Authorization=Digest username="alice", response="deadbeef""#),
            "Authorization=<redacted>"
        );
        assert_eq!(
            redact_text("Authorization=OAuth oauth_token=sec_1, oauth_signature=sec_2"),
            "Authorization=<redacted>"
        );
        assert_eq!(
            redact_text("Authorization=Bearer\teyJ_tab_jwt_secret"),
            "Authorization=<redacted>"
        );
        assert_eq!(
            redact_text("sent Bearer\teyJ_standalone_tab_jwt ok"),
            "sent Bearer\t<redacted> ok"
        );
        assert_eq!(
            redact_text("cookie=a=1; SESS=top_secret_cookie; theme=dark\nnext=ok"),
            "cookie=<redacted>\nnext=ok"
        );

        // 5. Prefixed/underscored authorization, auth_key, access_key, signature.
        for key in [
            "proxy_authorization",
            "x-authorization",
            "x-auth-key",
            "x_auth_key",
            "aws_access_key",
            "aws-access-key",
            "x-signature",
            "hmac_signature",
        ] {
            assert!(is_sensitive_key_ci(key), "expected sensitive: {key}");
        }
        assert_eq!(
            redact_text(
                "proxy_authorization=Basic dXNlcjpwYXNz\nx-auth-key=ak_1&aws_access_key=AKIA_2&x-signature=sig_3"
            ),
            "proxy_authorization=<redacted>\nx-auth-key=<redacted>&aws_access_key=<redacted>&x-signature=<redacted>"
        );
        let obj = redact_json(serde_json::json!({
            "proxy_authorization": "Basic abc",
            "x-authorization": "Token ghp_1",
            "x-auth-key": "k1",
            "aws_access_key": "AKIA123",
            "x-signature": "hmac123",
            "auth.token": "dotted_tok",
        }));
        for k in [
            "proxy_authorization",
            "x-authorization",
            "x-auth-key",
            "aws_access_key",
            "x-signature",
            "auth.token",
        ] {
            assert_eq!(obj[k], "<redacted>", "key {k}");
        }

        // 6. Tracked secrets replace longest secret first; dot-preceded Bearer/Basic schemes redact.
        assert_eq!(
            redact_text("auth failed.Bearer ghp_secret123"),
            "auth failed.Bearer <redacted>"
        );
        assert_eq!(
            redact_text("err.Basic dXNlcjpwYXNz"),
            "err.Basic <redacted>"
        );
        assert_eq!(
            redact_text(r#"{"auth.token":"xyz12345"}"#),
            r#"{"auth.token":"<redacted>"}"#
        );
        record_secret_value("vault-prefix-secret");
        record_secret_value("vault-prefix-secret-extended");
        assert_eq!(
            redact_text("leaked vault-prefix-secret-extended here"),
            "leaked <redacted> here"
        );
        assert!(matches!(
            redact_text_cow("completely unrelated clean diagnostic message"),
            Cow::Borrowed(_)
        ));
    }
}
