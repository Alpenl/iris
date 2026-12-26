//! Privacy-first PII, path, and credential redaction for logs and structured telemetry events.

use std::borrow::Cow;
use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use serde_json::Value;
use url::Url;

const REDACTED: &str = "<redacted>";
const MAX_DYNAMIC_KEYS: usize = 1024;
const MAX_TRACKED_SECRETS: usize = 256;
const MIN_TRACKED_SECRET_LEN: usize = 8;

static HAS_DYNAMIC_KEYS: AtomicBool = AtomicBool::new(false);
static HAS_TRACKED_SECRETS: AtomicBool = AtomicBool::new(false);
static TRACKED_FIRST_BLOOM: AtomicU64 = AtomicU64::new(0);

struct TrackedSecretEntry {
    bloom: u64,
    value: Box<str>,
}

#[derive(Default)]
struct TrackedSecretsSnapshot {
    first_bloom: u64,
    last_bloom: u64,
    min_len: usize,
    /// Pre-sorted by descending byte length so longest secrets are replaced first on read.
    entries: Box<[TrackedSecretEntry]>,
}

#[derive(Default)]
struct RedactionRegistry {
    keys: BTreeSet<String>,
    secrets: VecDeque<String>,
}

fn registry() -> &'static Mutex<RedactionRegistry> {
    static REGISTRY: OnceLock<Mutex<RedactionRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(RedactionRegistry::default()))
}

fn dynamic_keys_snapshot() -> &'static RwLock<Arc<BTreeSet<String>>> {
    static SNAPSHOT: OnceLock<RwLock<Arc<BTreeSet<String>>>> = OnceLock::new();
    SNAPSHOT.get_or_init(|| RwLock::new(Arc::new(BTreeSet::new())))
}

fn tracked_secrets_snapshot() -> &'static RwLock<Arc<TrackedSecretsSnapshot>> {
    static SNAPSHOT: OnceLock<RwLock<Arc<TrackedSecretsSnapshot>>> = OnceLock::new();
    SNAPSHOT.get_or_init(|| RwLock::new(Arc::new(TrackedSecretsSnapshot::default())))
}

#[inline]
const fn fourgram_bit(w: [u8; 4]) -> u64 {
    let v = u32::from_le_bytes(w);
    let h = v.wrapping_mul(0x9E37_79B1);
    1u64 << (h >> 26)
}

#[inline]
fn text_fourgram_bloom(bytes: &[u8]) -> u64 {
    let mut mask = 0u64;
    let mut i = 0;
    while i + 4 <= bytes.len() {
        mask |= fourgram_bit([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        i += 1;
    }
    mask
}

fn build_tracked_secrets_snapshot(secrets: &VecDeque<String>) -> TrackedSecretsSnapshot {
    let mut first_bloom = 0u64;
    let mut last_bloom = 0u64;
    let mut min_len = usize::MAX;
    let mut entries: Vec<TrackedSecretEntry> = secrets
        .iter()
        .map(|s| {
            let b = s.as_bytes();
            let n = b.len();
            min_len = min_len.min(n);
            first_bloom |= fourgram_bit([b[0], b[1], b[2], b[3]]);
            last_bloom |= fourgram_bit([b[n - 4], b[n - 3], b[n - 2], b[n - 1]]);
            TrackedSecretEntry {
                bloom: text_fourgram_bloom(b),
                value: s.as_str().into(),
            }
        })
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.value.len()));
    TrackedSecretsSnapshot {
        first_bloom,
        last_bloom,
        min_len: if entries.is_empty() { 0 } else { min_len },
        entries: entries.into_boxed_slice(),
    }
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

/// Registers plugin-declared sensitive field/cookie/parameter names for log redaction.
pub fn register_sensitive_keys<I, S>(keys: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut added = false;
    let snap = {
        let mut reg = registry().lock().unwrap_or_else(PoisonError::into_inner);
        for raw in keys {
            let lower = raw.as_ref().trim().to_ascii_lowercase();
            let trimmed = lower.trim_matches(['_', '-', '.']);
            if trimmed.len() < 3 || lower.len() > 128 || !lower.bytes().all(is_key_char) {
                continue;
            }
            if reg.keys.len() < MAX_DYNAMIC_KEYS {
                added |= reg.keys.insert(lower.clone());
            }
            if trimmed != lower && reg.keys.len() < MAX_DYNAMIC_KEYS {
                added |= reg.keys.insert(trimmed.to_owned());
            }
        }
        added.then(|| Arc::new(reg.keys.clone()))
    };
    if let Some(snap) = snap {
        *dynamic_keys_snapshot()
            .write()
            .unwrap_or_else(PoisonError::into_inner) = snap;
        HAS_DYNAMIC_KEYS.store(true, Ordering::Release);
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
    let tb = trimmed.as_bytes();
    let first_bit = fourgram_bit([tb[0], tb[1], tb[2], tb[3]]);
    let snap = {
        let mut reg = registry().lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pos) = reg.secrets.iter().position(|s| s == trimmed) {
            reg.secrets.remove(pos);
        } else if reg.secrets.len() >= MAX_TRACKED_SECRETS {
            reg.secrets.pop_front();
        }
        reg.secrets.push_back(trimmed.to_owned());
        Arc::new(build_tracked_secrets_snapshot(&reg.secrets))
    };
    *tracked_secrets_snapshot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = snap;
    TRACKED_FIRST_BLOOM.fetch_or(first_bit, Ordering::Release);
    HAS_TRACKED_SECRETS.store(true, Ordering::Release);
}

const fn letter_mask(s: &[u8]) -> u32 {
    let mut mask = 0u32;
    let mut i = 0;
    while i < s.len() {
        let b = s[i];
        if b >= b'a' && b <= b'z' {
            mask |= 1u32 << (b - b'a');
        }
        i += 1;
    }
    mask
}

const MASK_COOKIE: u32 = letter_mask(b"cookie");
const MASK_TOKEN: u32 = letter_mask(b"token");
const MASK_CSRF: u32 = letter_mask(b"csrf");
const MASK_XSRF: u32 = letter_mask(b"xsrf");
const MASK_SESSID: u32 = letter_mask(b"sessid");
const MASK_SECRET: u32 = letter_mask(b"secret");
const MASK_PASSWD: u32 = letter_mask(b"passwd");
const MASK_PASSWORD: u32 = letter_mask(b"password");
const MASK_APIKEY: u32 = letter_mask(b"apikey");
const MASK_AUTHORIZATION: u32 = letter_mask(b"authorization");
const MASK_SIGNATURE: u32 = letter_mask(b"signature");
const MASK_AUTHKEY: u32 = letter_mask(b"authkey");
const MASK_ACCESSKEY: u32 = letter_mask(b"accesskey");

fn is_sensitive_key_lower(lower: &str, mask: u32) -> bool {
    let trimmed = lower.trim_matches(['_', '-', '.']);
    if trimmed.is_empty() {
        return false;
    }
    if ((mask & MASK_COOKIE) == MASK_COOKIE && trimmed.contains("cookie"))
        || ((mask & MASK_TOKEN) == MASK_TOKEN && trimmed.contains("token"))
        || ((mask & MASK_CSRF) == MASK_CSRF && trimmed.contains("csrf"))
        || ((mask & MASK_XSRF) == MASK_XSRF && trimmed.contains("xsrf"))
        || ((mask & MASK_SESSID) == MASK_SESSID
            && (trimmed.contains("sessionid") || trimmed.contains("sessid")))
        || ((mask & MASK_SECRET) == MASK_SECRET && trimmed.contains("secret"))
        || ((mask & MASK_PASSWORD) == MASK_PASSWORD && trimmed.contains("password"))
        || ((mask & MASK_PASSWD) == MASK_PASSWD && trimmed.contains("passwd"))
        || ((mask & MASK_APIKEY) == MASK_APIKEY
            && (trimmed.contains("apikey")
                || trimmed.contains("api_key")
                || trimmed.contains("api-key")))
        || ((mask & MASK_AUTHORIZATION) == MASK_AUTHORIZATION && trimmed.contains("authorization"))
        || ((mask & MASK_SIGNATURE) == MASK_SIGNATURE && trimmed.contains("signature"))
        || ((mask & MASK_AUTHKEY) == MASK_AUTHKEY
            && (trimmed.contains("auth_key")
                || trimmed.contains("auth-key")
                || trimmed.contains("authkey")))
        || ((mask & MASK_ACCESSKEY) == MASK_ACCESSKEY
            && (trimmed.contains("access_key")
                || trimmed.contains("access-key")
                || trimmed.contains("accesskey")))
    {
        return true;
    }
    if !HAS_DYNAMIC_KEYS.load(Ordering::Acquire) {
        return false;
    }
    let keys = Arc::clone(
        &dynamic_keys_snapshot()
            .read()
            .unwrap_or_else(PoisonError::into_inner),
    );
    keys.contains(lower)
        || keys.contains(trimmed)
        || trimmed
            .rsplit_once('.')
            .is_some_and(|(_, tail)| keys.contains(tail.trim_matches(['_', '-'])))
}

fn is_sensitive_key_ci(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if bytes.len() <= 128 {
        let mut buf = [0u8; 128];
        let mut mask = 0u32;
        for (dst, &b) in buf.iter_mut().zip(bytes) {
            let lb = b.to_ascii_lowercase();
            *dst = lb;
            if lb.is_ascii_lowercase() {
                mask |= 1u32 << (lb - b'a');
            }
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..bytes.len()]) {
            return is_sensitive_key_lower(lower, mask);
        }
    }
    let lower = raw.to_ascii_lowercase();
    let mut mask = 0u32;
    for b in lower.bytes() {
        if b.is_ascii_lowercase() {
            mask |= 1u32 << (b - b'a');
        }
    }
    is_sensitive_key_lower(&lower, mask)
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

struct TextScan {
    has_ctrl_or_non_ascii: bool,
    has_url_scheme: bool,
    has_slash: bool,
    has_assign_or_auth: bool,
}

#[inline]
fn classify_raw_text(bytes: &[u8]) -> TextScan {
    let mut scan = TextScan {
        has_ctrl_or_non_ascii: false,
        has_url_scheme: false,
        has_slash: false,
        has_assign_or_auth: false,
    };
    for (i, &b) in bytes.iter().enumerate() {
        if (b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t')) || b >= 0x7F {
            scan.has_ctrl_or_non_ascii = true;
        } else if b == b'/' || b == b'\\' {
            scan.has_slash = true;
        } else if b == b'=' {
            scan.has_assign_or_auth = true;
        } else if b == b':' {
            scan.has_assign_or_auth = true;
            if bytes.get(i + 1) == Some(&b'/') && bytes.get(i + 2) == Some(&b'/') {
                scan.has_url_scheme = true;
                scan.has_slash = true;
            }
        } else if (b | 0x20) == b'b'
            && (i == 0 || !is_key_start_char(bytes[i - 1]))
            && match_auth_scheme_ci(bytes, i).is_some()
        {
            scan.has_assign_or_auth = true;
        }
    }
    scan
}

pub(super) fn redact_text_cow(raw: &str) -> Cow<'_, str> {
    let scan = classify_raw_text(raw.as_bytes());
    if !scan.has_ctrl_or_non_ascii && !scan.has_slash && !scan.has_assign_or_auth {
        return redact_tracked_secrets_cow(Cow::Borrowed(raw));
    }
    // Filtering after secret detection could reconstruct a previously split
    // URL, field name, or credential in the resulting diagnostic.
    let mut text = if scan.has_ctrl_or_non_ascii {
        strip_log_controls(raw)
    } else {
        Cow::Borrowed(raw)
    };
    let stripped_controls = matches!(text, Cow::Owned(_));
    if (stripped_controls || scan.has_url_scheme)
        && let Cow::Owned(redacted) = redact_embedded_urls_cow(&text)
    {
        text = Cow::Owned(redacted);
    }
    if (stripped_controls || scan.has_slash)
        && let Cow::Owned(redacted) = redact_home_paths_cow(&text)
    {
        text = Cow::Owned(redacted);
    }
    if (stripped_controls || scan.has_assign_or_auth)
        && let Cow::Owned(redacted) = redact_secret_assignments_cow(&text)
    {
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
    if !HAS_TRACKED_SECRETS.load(Ordering::Acquire) || text.len() < MIN_TRACKED_SECRET_LEN {
        return text;
    }
    let text_bloom = text_fourgram_bloom(text.as_bytes());
    if (text_bloom & TRACKED_FIRST_BLOOM.load(Ordering::Acquire)) == 0 {
        return text;
    }
    let snap = Arc::clone(
        &tracked_secrets_snapshot()
            .read()
            .unwrap_or_else(PoisonError::into_inner),
    );
    if text.len() < snap.min_len
        || (text_bloom & snap.first_bloom) == 0
        || (text_bloom & snap.last_bloom) == 0
    {
        return text;
    }
    let mut owned: Option<String> = None;
    for entry in &snap.entries {
        if entry.value.len() <= text.len() && (text_bloom & entry.bloom) == entry.bloom {
            let pat: &str = entry.value.as_ref();
            let current = owned.as_deref().unwrap_or(&text);
            if current.contains(pat) {
                owned = Some(current.replace(pat, REDACTED));
            }
        }
    }
    match owned {
        Some(replaced) => Cow::Owned(replaced),
        None => text,
    }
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

        // 6. Lock-free bloom-filtered TrackedSecretsSnapshot replaces longest secret first.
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
