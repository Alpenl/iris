//! Controlled HTTP Basic (RFC 7617) and Digest (RFC 7616) authentication and
//! credential redaction helpers shared by `iris-app` and `iris-plugin-host`.
//!
//! Security invariants:
//! - `#![forbid(unsafe_code)]` (enforced via `#[forbid(unsafe_code)]` on module).
//! - `SecretString` zeroes its backing buffer on `Drop` and prints `"[REDACTED]"`
//!   in `Debug` (no `Display` or `Serialize`).
//! - `HttpAuth::Debug` never reveals usernames or passwords.
//! - Public hosts strictly require `https://`; local `http://` authentication is
//!   permitted only when explicitly confirmed (`confirmed_local == true`).
//! - Prefers `SHA-256` / `SHA-256-sess` over `MD5` / `MD5-sess`; rejects `qop=auth-int`,
//!   CRLF/NUL injection, and oversized challenge headers.

use super::http_client::is_tchar;
use crate::text::{has_control_or_bidi, hex_encode, zeroize_bytes, zeroize_string};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use ring::{
    digest::{Context, SHA256},
    rand::{SecureRandom, SystemRandom},
};
use std::{collections::BTreeMap, fmt};
use url::Url;

const MAX_USERNAME_BYTES: usize = 256;
const MAX_PASSWORD_BYTES: usize = 4096;
const MAX_CHALLENGE_HEADER_BYTES: usize = 4096;
const MAX_CHALLENGES: usize = 16;
const MAX_PARAMS_PER_CHALLENGE: usize = 32;

/// Structured failure from credential validation, transport policy, or challenge parsing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthError {
    InvalidCredentials,
    UnsupportedScheme,
    InsecureTransport,
    InvalidChallenge,
    UnsupportedAlgorithm,
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCredentials => f.write_str("invalid HTTP credentials"),
            Self::UnsupportedScheme => f.write_str("unsupported HTTP authentication scheme"),
            Self::InsecureTransport => {
                f.write_str("authenticated HTTP requires HTTPS or confirmed local destination")
            }
            Self::InvalidChallenge => f.write_str("invalid HTTP authentication challenge"),
            Self::UnsupportedAlgorithm => f.write_str("unsupported HTTP Digest algorithm"),
        }
    }
}

impl std::error::Error for AuthError {}

/// Memory-managed secret string that zeroes its backing buffer on drop and
/// never exposes plaintext via `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

fn has_ctl_line(s: &str) -> bool {
    s.bytes().any(|b| matches!(b, b'\0' | b'\r' | b'\n'))
}

impl SecretString {
    pub fn new(raw: impl Into<String>) -> Result<Self, AuthError> {
        let raw = raw.into();
        if raw.len() > MAX_PASSWORD_BYTES || has_ctl_line(&raw) {
            return Err(AuthError::InvalidCredentials);
        }
        Ok(Self(raw))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        zeroize_string(&mut self.0);
    }
}

fn validate_username(username: &str) -> Result<(), AuthError> {
    if username.is_empty()
        || username.len() > MAX_USERNAME_BYTES
        || username.contains(':')
        || has_ctl_line(username)
        || has_control_or_bidi(username)
    {
        return Err(AuthError::InvalidCredentials);
    }
    Ok(())
}

/// Host-owned HTTP authentication credentials for a single approved scope.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum HttpAuth {
    #[default]
    Anonymous,
    /// RFC 7617 Basic (`Authorization: Basic <base64(username:password)>`).
    Basic {
        username: String,
        password: SecretString,
    },
    /// RFC 7616 Digest challenge-response (`SHA-256` preferred, `MD5` fallback).
    /// Never sends credentials before receiving a `401 WWW-Authenticate` challenge.
    Digest {
        username: String,
        password: SecretString,
    },
    /// Sends anonymous first; on `401 WWW-Authenticate`, prefers Digest over Basic.
    Auto {
        username: String,
        password: SecretString,
    },
}

impl fmt::Debug for HttpAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Anonymous => return f.write_str("HttpAuth::Anonymous"),
            Self::Basic { .. } => "HttpAuth::Basic",
            Self::Digest { .. } => "HttpAuth::Digest",
            Self::Auto { .. } => "HttpAuth::Auto",
        };
        f.debug_struct(name)
            .field("username", &"[REDACTED]")
            .field("password", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum DigestAlgorithm {
    // Ordered weakest -> strongest so `max_by_key` picks SHA-256 first.
    Md5Sess,
    Md5,
    Sha256Sess,
    Sha256,
}

impl DigestAlgorithm {
    fn parse(raw: Option<&str>) -> Option<Self> {
        let name = raw.unwrap_or("MD5");
        [Self::Sha256, Self::Sha256Sess, Self::Md5, Self::Md5Sess]
            .into_iter()
            .find(|alg| name.eq_ignore_ascii_case(alg.wire_name()))
    }

    const fn wire_name(self) -> &'static str {
        match self {
            Self::Sha256 => "SHA-256",
            Self::Sha256Sess => "SHA-256-sess",
            Self::Md5 => "MD5",
            Self::Md5Sess => "MD5-sess",
        }
    }

    const fn is_sess(self) -> bool {
        matches!(self, Self::Sha256Sess | Self::Md5Sess)
    }

    fn hash_hex(self, data: &[u8]) -> String {
        match self {
            Self::Sha256 | Self::Sha256Sess => {
                hex_encode(ring::digest::digest(&SHA256, data).as_ref())
            }
            Self::Md5 | Self::Md5Sess => hex_encode(&md5(data)),
        }
    }
}

/// Parsed RFC 7616 Digest challenge retained across bounded range reads on the
/// exact same approved `NetworkScope`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigestChallenge {
    realm: String,
    nonce: String,
    opaque: Option<String>,
    algorithm: DigestAlgorithm,
    qop_auth: bool,
    stale: bool,
}

impl DigestChallenge {
    pub fn is_stale(&self) -> bool {
        self.stale
    }
}

fn validated_creds(
    username: impl Into<String>,
    password: impl Into<String>,
) -> Result<(String, SecretString), AuthError> {
    let username = username.into();
    validate_username(&username)?;
    Ok((username, SecretString::new(password)?))
}

impl HttpAuth {
    pub fn basic(u: impl Into<String>, p: impl Into<String>) -> Result<Self, AuthError> {
        let (username, password) = validated_creds(u, p)?;
        Ok(Self::Basic { username, password })
    }

    pub fn digest(u: impl Into<String>, p: impl Into<String>) -> Result<Self, AuthError> {
        let (username, password) = validated_creds(u, p)?;
        Ok(Self::Digest { username, password })
    }

    pub fn auto(u: impl Into<String>, p: impl Into<String>) -> Result<Self, AuthError> {
        let (username, password) = validated_creds(u, p)?;
        Ok(Self::Auto { username, password })
    }

    pub fn is_authenticated(&self) -> bool {
        !matches!(self, Self::Anonymous)
    }

    /// Public hosts strictly require `"https"`. Cleartext `"http"` with credentials
    /// is permitted ONLY when the user explicitly confirmed a local destination.
    pub fn scheme_allowed(&self, scheme: &str, confirmed_local: bool) -> bool {
        match self {
            Self::Anonymous => matches!(scheme, "http" | "https"),
            Self::Basic { .. } | Self::Digest { .. } | Self::Auto { .. } => {
                scheme == "https" || (confirmed_local && scheme == "http")
            }
        }
    }

    /// Preemptive `Authorization` header value, if applicable.
    /// Returns `Some("Basic ...")` for [`Self::Basic`]; `None` for all others.
    pub fn preemptive_header(&self) -> Result<Option<String>, AuthError> {
        match self {
            Self::Basic { username, password } => {
                Ok(Some(encode_basic(username, password.expose())))
            }
            Self::Anonymous | Self::Digest { .. } | Self::Auto { .. } => Ok(None),
        }
    }

    /// Parse the strongest supported RFC 7616 `Digest` challenge from `WWW-Authenticate`.
    pub fn parse_digest_challenge(
        &self,
        www_authenticate: &str,
    ) -> Result<DigestChallenge, AuthError> {
        if !matches!(self, Self::Digest { .. } | Self::Auto { .. }) {
            return Err(AuthError::UnsupportedScheme);
        }
        let parsed = parse_challenges(www_authenticate)?;
        select_best_digest(&parsed)
    }

    /// Compute an RFC 7616 `Authorization: Digest ...` header value for a previously
    /// parsed [`DigestChallenge`] using a fresh 128-bit cryptographic `cnonce`.
    pub fn authorize_digest(
        &self,
        challenge: &DigestChallenge,
        method: &str,
        request_uri: &str,
        nc: u32,
    ) -> Result<String, AuthError> {
        let mut raw_cnonce = [0u8; 16];
        SystemRandom::new()
            .fill(&mut raw_cnonce)
            .map_err(|_| AuthError::InvalidChallenge)?;
        let cnonce = hex_encode(&raw_cnonce);
        self.authorize_digest_with_cnonce(challenge, method, request_uri, nc, &cnonce)
    }

    fn authorize_digest_with_cnonce(
        &self,
        challenge: &DigestChallenge,
        method: &str,
        request_uri: &str,
        nc: u32,
        cnonce: &str,
    ) -> Result<String, AuthError> {
        let (username, password) = self.credentials().ok_or(AuthError::UnsupportedScheme)?;
        if method.is_empty()
            || !method.bytes().all(is_tchar)
            || request_uri.is_empty()
            || has_ctl_line(request_uri)
            || (challenge.qop_auth && nc == 0)
            || cnonce.is_empty()
            || has_ctl_line(cnonce)
        {
            return Err(AuthError::InvalidChallenge);
        }
        let alg = challenge.algorithm;
        let mut a1_base = format!("{username}:{}:{}", challenge.realm, password.expose());
        let mut ha1 = alg.hash_hex(a1_base.as_bytes());
        zeroize_string(&mut a1_base);
        if alg.is_sess() {
            let mut sess = format!("{ha1}:{}:{cnonce}", challenge.nonce);
            let h = alg.hash_hex(sess.as_bytes());
            zeroize_string(&mut sess);
            zeroize_string(&mut ha1);
            ha1 = h;
        }
        let ha2 = alg.hash_hex(format!("{method}:{request_uri}").as_bytes());
        let (mut digest_input, qop_part) = if challenge.qop_auth {
            let nc_hex = format!("{nc:08x}");
            (
                format!("{ha1}:{}:{nc_hex}:{cnonce}:auth:{ha2}", challenge.nonce),
                Some(format!(
                    r#", qop=auth, nc={nc_hex}, cnonce="{}""#,
                    escape_quoted(cnonce)
                )),
            )
        } else {
            (format!("{ha1}:{}:{ha2}", challenge.nonce), None)
        };
        let response = alg.hash_hex(digest_input.as_bytes());
        zeroize_string(&mut digest_input);
        zeroize_string(&mut ha1);
        let mut header = format!(
            r#"Digest username="{}", realm="{}", nonce="{}", uri="{}", algorithm={}, response="{}""#,
            escape_quoted(username),
            escape_quoted(&challenge.realm),
            escape_quoted(&challenge.nonce),
            escape_quoted(request_uri),
            alg.wire_name(),
            response
        );
        if let Some(qop) = qop_part {
            header.push_str(&qop);
        }
        if let Some(opaque) = &challenge.opaque {
            use std::fmt::Write;
            let _ = write!(header, r#", opaque="{}""#, escape_quoted(opaque));
        }
        Ok(header)
    }

    /// Respond to a `401 WWW-Authenticate` header according to this auth mode.
    pub fn respond_to_challenge(
        &self,
        www_authenticate: &str,
        method: &str,
        request_uri: &str,
        nc: u32,
    ) -> Result<String, AuthError> {
        let parsed = parse_challenges(www_authenticate)?;
        let try_basic = |u, p: &SecretString| {
            parsed
                .iter()
                .any(|c| c.scheme.eq_ignore_ascii_case("basic"))
                .then(|| encode_basic(u, p.expose()))
                .ok_or(AuthError::UnsupportedScheme)
        };
        match self {
            Self::Anonymous => Err(AuthError::UnsupportedScheme),
            Self::Basic { username, password } => try_basic(username, password),
            Self::Digest { .. } => {
                self.authorize_digest(&select_best_digest(&parsed)?, method, request_uri, nc)
            }
            Self::Auto { username, password } => select_best_digest(&parsed)
                .and_then(|c| self.authorize_digest(&c, method, request_uri, nc))
                .or_else(|_| try_basic(username, password)),
        }
    }

    /// Deterministic nonzero `u64` account identifier bound to `(origin, username)`
    /// for `ResourceId.account`, or `0` for [`Self::Anonymous`].
    pub fn account_fingerprint(&self, origin: &str) -> u64 {
        let Some((username, _)) = self.credentials() else {
            return 0;
        };
        let mut ctx = Context::new(&SHA256);
        for part in [
            b"iris-http-auth-account-v1".as_slice(),
            origin.as_bytes(),
            username.as_bytes(),
        ] {
            ctx.update(&(part.len() as u64).to_le_bytes());
            ctx.update(part);
        }
        let digest = ctx.finish();
        let bytes: [u8; 8] = digest.as_ref()[..8].try_into().expect("SHA-256 prefix");
        let raw = u64::from_be_bytes(bytes);
        if raw == 0 { 1 } else { raw }
    }

    fn credentials(&self) -> Option<(&str, &SecretString)> {
        match self {
            Self::Anonymous => None,
            Self::Basic { username, password }
            | Self::Digest { username, password }
            | Self::Auto { username, password } => Some((username.as_str(), password)),
        }
    }
}

/// Redact sensitive HTTP headers before writing to structured logs or diagnostics.
pub fn redact_header_for_log<'a>(name: &str, value: &'a str) -> &'a str {
    if [
        "authorization",
        "proxy-authorization",
        "cookie",
        "set-cookie",
        "www-authenticate",
        "proxy-authenticate",
    ]
    .iter()
    .any(|sensitive| name.eq_ignore_ascii_case(sensitive))
    {
        "[REDACTED]"
    } else {
        value
    }
}

/// Strip embedded userinfo, fragments, and sensitive query parameter values from a URL
/// before displaying or logging it.
pub fn redact_url_credentials(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else {
        return "[REDACTED_URL]".to_owned();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    if url.query().is_some() {
        const SENSITIVE: [&str; 8] = [
            "token",
            "sig",
            "key",
            "auth",
            "pass",
            "secret",
            "credential",
            "session",
        ];
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| {
                let lower = k.to_ascii_lowercase();
                let val = if SENSITIVE.iter().any(|n| lower.contains(n)) {
                    "REDACTED".to_owned()
                } else {
                    v.into_owned()
                };
                (k.into_owned(), val)
            })
            .collect();
        url.query_pairs_mut().clear().extend_pairs(pairs);
    }
    url.into()
}

fn encode_basic(username: &str, password: &str) -> String {
    let mut combined = format!("{username}:{password}");
    let mut encoded = BASE64_STANDARD.encode(combined.as_bytes());
    zeroize_string(&mut combined);
    let header = format!("Basic {encoded}");
    zeroize_string(&mut encoded);
    header
}

fn escape_quoted(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '"' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn is_token68_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b)
}

struct RawChallenge {
    scheme: String,
    params: BTreeMap<String, String>,
}

fn select_best_digest(challenges: &[RawChallenge]) -> Result<DigestChallenge, AuthError> {
    let mut saw_unsupported_alg = false;
    let mut best: Option<DigestChallenge> = None;

    for raw in challenges {
        if !raw.scheme.eq_ignore_ascii_case("digest") {
            continue;
        }
        let Some(algorithm) =
            DigestAlgorithm::parse(raw.params.get("algorithm").map(String::as_str))
        else {
            saw_unsupported_alg = true;
            continue;
        };
        let Some(realm) = raw.params.get("realm") else {
            return Err(AuthError::InvalidChallenge);
        };
        let Some(nonce) = raw.params.get("nonce").filter(|n| !n.is_empty()) else {
            return Err(AuthError::InvalidChallenge);
        };
        let qop_auth = match raw.params.get("qop") {
            None => false,
            Some(q) if q.split(',').any(|s| s.trim().eq_ignore_ascii_case("auth")) => true,
            Some(_) => continue,
        };
        let candidate = DigestChallenge {
            realm: realm.clone(),
            nonce: nonce.clone(),
            opaque: raw.params.get("opaque").cloned(),
            algorithm,
            qop_auth,
            stale: raw
                .params
                .get("stale")
                .is_some_and(|v| v.eq_ignore_ascii_case("true")),
        };
        if best
            .as_ref()
            .is_none_or(|b| (candidate.algorithm, candidate.qop_auth) > (b.algorithm, b.qop_auth))
        {
            best = Some(candidate);
        }
    }

    best.ok_or(if saw_unsupported_alg {
        AuthError::UnsupportedAlgorithm
    } else {
        AuthError::UnsupportedScheme
    })
}

/// Parse one or more comma-separated HTTP `WWW-Authenticate` challenges per RFC 9110 §11.6.1.
fn parse_challenges(header: &str) -> Result<Vec<RawChallenge>, AuthError> {
    if header.len() > MAX_CHALLENGE_HEADER_BYTES
        || has_ctl_line(header)
        || header.as_bytes().contains(&0x7f)
    {
        return Err(AuthError::InvalidChallenge);
    }
    let bytes = header.as_bytes();
    let (mut pos, mut out) = (0, Vec::new());
    let skip_while = |p: &mut usize, pred: fn(u8) -> bool| {
        while bytes.get(*p).is_some_and(|&b| pred(b)) {
            *p += 1;
        }
    };
    let skip_ows = |p: &mut usize| skip_while(p, |b| matches!(b, b' ' | b'\t'));
    let eat_comma = |p: &mut usize| {
        let hit = bytes.get(*p) == Some(&b',');
        *p += usize::from(hit);
        hit
    };
    let read_token = |p: &mut usize| -> Option<String> {
        let start = *p;
        skip_while(p, is_tchar);
        (*p > start).then(|| header[start..*p].to_owned())
    };

    while pos < bytes.len() {
        skip_while(&mut pos, |b| matches!(b, b' ' | b'\t' | b','));
        if pos >= bytes.len() {
            break;
        }
        if out.len() >= MAX_CHALLENGES {
            return Err(AuthError::InvalidChallenge);
        }
        let mut current = RawChallenge {
            scheme: read_token(&mut pos).ok_or(AuthError::InvalidChallenge)?,
            params: BTreeMap::new(),
        };
        skip_ows(&mut pos);
        if eat_comma(&mut pos) {
            out.push(current);
            continue;
        }

        loop {
            skip_ows(&mut pos);
            if pos >= bytes.len() {
                break;
            }
            if eat_comma(&mut pos) {
                continue;
            }
            // Distinguish `key=value`, `NextScheme ...`, or opaque `token68` (e.g. Negotiate/NTLM).
            let saved = pos;
            let Some(ident) = read_token(&mut pos) else {
                if !current.params.is_empty() {
                    return Err(AuthError::InvalidChallenge);
                }
                skip_while(&mut pos, is_token68_char);
                skip_ows(&mut pos);
                eat_comma(&mut pos);
                break;
            };
            skip_ows(&mut pos);
            if bytes.get(pos) == Some(&b'=') {
                // Bare `token68==` padding (immediately followed by `=`, `,`, or EOF) when no params exist.
                if current.params.is_empty()
                    && ident.bytes().all(is_token68_char)
                    && matches!(bytes.get(pos + 1), None | Some(b'=' | b','))
                {
                    skip_while(&mut pos, |b| b == b'=');
                    skip_ows(&mut pos);
                    eat_comma(&mut pos);
                    break;
                }
                pos += 1;
                skip_ows(&mut pos);
                if current.params.len() >= MAX_PARAMS_PER_CHALLENGE {
                    return Err(AuthError::InvalidChallenge);
                }
                let value = if bytes.get(pos) == Some(&b'"') {
                    parse_quoted_string(header, &mut pos)?
                } else {
                    read_token(&mut pos).ok_or(AuthError::InvalidChallenge)?
                };
                if current
                    .params
                    .insert(ident.to_ascii_lowercase(), value)
                    .is_some()
                {
                    return Err(AuthError::InvalidChallenge);
                }
                skip_ows(&mut pos);
                if pos < bytes.len() && !eat_comma(&mut pos) {
                    return Err(AuthError::InvalidChallenge);
                }
            } else if current.params.is_empty()
                && matches!(bytes.get(pos), None | Some(b','))
                && ident.bytes().all(is_token68_char)
            {
                eat_comma(&mut pos);
                break;
            } else {
                pos = saved;
                break;
            }
        }
        out.push(current);
    }

    if out.is_empty() {
        return Err(AuthError::InvalidChallenge);
    }
    Ok(out)
}

fn parse_quoted_string(header: &str, pos: &mut usize) -> Result<String, AuthError> {
    let bytes = header.as_bytes();
    if bytes.get(*pos) != Some(&b'"') {
        return Err(AuthError::InvalidChallenge);
    }
    *pos += 1;
    let mut out = String::new();
    while let Some(&b) = bytes.get(*pos) {
        if b == b'"' {
            *pos += 1;
            return Ok(out);
        }
        if b == b'\\' {
            *pos += 1;
        }
        let ch = header[*pos..]
            .chars()
            .next()
            .ok_or(AuthError::InvalidChallenge)?;
        if ch.is_control() && ch != '\t' {
            return Err(AuthError::InvalidChallenge);
        }
        out.push(ch);
        *pos += ch.len_utf8();
    }
    Err(AuthError::InvalidChallenge)
}

/// Pure-Rust RFC 1321 MD5 implementation (zero unsafe code, zero extra deps)
/// used strictly for interop with HTTP Digest servers offering MD5-only challenges.
fn md5(input: &[u8]) -> [u8; 16] {
    const SHIFT: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity((input.len() + 9).next_multiple_of(64));
    msg.extend_from_slice(input);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut words = [0u32; 16];
        for (i, &w) in chunk.as_chunks::<4>().0.iter().enumerate() {
            words[i] = u32::from_le_bytes(w);
        }
        let [mut a, mut b, mut c, mut d] = state;
        for (i, &k) in K.iter().enumerate() {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let sum = a.wrapping_add(f).wrapping_add(k).wrapping_add(words[g]);
            (a, b, c, d) = (
                d,
                b.wrapping_add(sum.rotate_left(SHIFT[i / 16][i % 4])),
                b,
                c,
            );
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    zeroize_bytes(&mut msg);
    let mut out = [0u8; 16];
    for (slot, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *slot = word.to_le_bytes();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc1321_md5_test_vectors() {
        for (input, expected) in [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("a", "0cc175b9c0f1b6a831c399e269772661"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            (
                "abcdefghijklmnopqrstuvwxyz",
                "c3fcd3d76192e4007dfb496cca67e13b",
            ),
            (
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                "d174ab98d277d9f5a5611c2c9f419d9f",
            ),
            (
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
                "57edf4a22be3c955ac49da2e2107b67a",
            ),
        ] {
            assert_eq!(hex_encode(&md5(input.as_bytes())), expected, "{input}");
        }
    }

    #[test]
    fn rfc7616_section_3_9_1_digest_md5_and_sha256_vectors() {
        // RFC 7616 §3.9.1 official example vectors.
        let auth = HttpAuth::digest("Mufasa", "Circle of Life").unwrap();
        let www = r#"Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=SHA-256, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS", Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=MD5, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#;
        // Prefers SHA-256 over MD5 when both are offered.
        let sha_challenge = auth.parse_digest_challenge(www).unwrap();
        assert_eq!(sha_challenge.algorithm, DigestAlgorithm::Sha256);
        let sha_header = auth
            .authorize_digest_with_cnonce(
                &sha_challenge,
                "GET",
                "/dir/index.html",
                1,
                "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
            )
            .unwrap();
        assert!(
            sha_header.contains(
                r#"response="753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1""#
            ),
            "got {sha_header}"
        );
        assert!(sha_header.contains("algorithm=SHA-256"));
        assert!(sha_header.contains("nc=00000001"));
        assert!(sha_header.contains(r#"opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#));

        // MD5-only challenge matches RFC 7616 §3.9.1 MD5 response bit-for-bit.
        let md5_www = r#"Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=MD5, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#;
        let md5_challenge = auth.parse_digest_challenge(md5_www).unwrap();
        let md5_header = auth
            .authorize_digest_with_cnonce(
                &md5_challenge,
                "GET",
                "/dir/index.html",
                1,
                "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
            )
            .unwrap();
        assert!(
            md5_header.contains(r#"response="8ca523f5e9506fed4657c9700eebdbec""#),
            "got {md5_header}"
        );
    }

    #[test]
    fn basic_auto_multi_challenge_and_transport_policy() {
        let basic = HttpAuth::basic("alice", "s3cr3t!").unwrap();
        assert_eq!(
            basic.preemptive_header().unwrap().as_deref(),
            Some("Basic YWxpY2U6czNjcjN0IQ==")
        );
        assert!(basic.scheme_allowed("https", false));
        assert!(!basic.scheme_allowed("http", false));
        assert!(basic.scheme_allowed("http", true));
        assert!(HttpAuth::Anonymous.scheme_allowed("http", false));

        // Debug redacts username and password completely.
        let dbg = format!("{basic:?}");
        assert!(!dbg.contains("alice") && !dbg.contains("s3cr3t!"));
        assert!(dbg.contains("[REDACTED]"));

        // Auto waits for challenge, prefers Digest over Basic, falls back to Basic if only Basic offered.
        let auto = HttpAuth::auto("alice", "s3cr3t!").unwrap();
        assert_eq!(auto.preemptive_header().unwrap(), None);
        let both = r#"Basic realm="My, NAS", Digest realm="My, NAS", qop="auth", algorithm=SHA-256, nonce="n1""#;
        let resp = auto
            .respond_to_challenge(both, "PROPFIND", "/dav/", 1)
            .unwrap();
        assert!(resp.starts_with("Digest "));
        assert!(resp.contains(r#"realm="My, NAS""#));

        let basic_only = r#"Basic realm="NAS""#;
        assert_eq!(
            auto.respond_to_challenge(basic_only, "PROPFIND", "/dav/", 1)
                .unwrap(),
            "Basic YWxpY2U6czNjcjN0IQ=="
        );

        // Digest mode refuses Basic-only challenge.
        let digest = HttpAuth::digest("alice", "s3cr3t!").unwrap();
        assert_eq!(
            digest.respond_to_challenge(basic_only, "GET", "/a", 1),
            Err(AuthError::UnsupportedScheme)
        );
        // Rejects auth-int-only and unsupported algorithm.
        assert_eq!(
            digest.respond_to_challenge(
                r#"Digest realm="r", nonce="n", qop="auth-int""#,
                "GET",
                "/a",
                1
            ),
            Err(AuthError::UnsupportedScheme)
        );
        assert_eq!(
            digest.respond_to_challenge(
                r#"Digest realm="r", nonce="n", algorithm=SHA-512"#,
                "GET",
                "/a",
                1
            ),
            Err(AuthError::UnsupportedAlgorithm)
        );
    }

    #[test]
    fn credential_validation_account_fingerprints_and_log_redaction() {
        for bad_user in ["", "a:b", "a\r\nb", "a\u{202E}b"] {
            assert_eq!(
                HttpAuth::basic(bad_user, "pw"),
                Err(AuthError::InvalidCredentials)
            );
        }
        assert_eq!(
            HttpAuth::basic("alice", "bad\npass"),
            Err(AuthError::InvalidCredentials)
        );

        assert_eq!(
            HttpAuth::Anonymous.account_fingerprint("https://nas.invalid"),
            0
        );
        let a1 = HttpAuth::basic("alice", "p1")
            .unwrap()
            .account_fingerprint("https://nas.invalid");
        let a2 = HttpAuth::digest("alice", "p2")
            .unwrap()
            .account_fingerprint("https://nas.invalid");
        let b1 = HttpAuth::basic("bob", "p1")
            .unwrap()
            .account_fingerprint("https://nas.invalid");
        let a_other_origin = HttpAuth::basic("alice", "p1")
            .unwrap()
            .account_fingerprint("https://other.invalid");
        assert_ne!(a1, 0);
        assert_eq!(a1, a2);
        assert_ne!(a1, b1);
        assert_ne!(a1, a_other_origin);

        assert_eq!(
            redact_header_for_log("Authorization", "Basic xyz"),
            "[REDACTED]"
        );
        assert_eq!(
            redact_header_for_log("WWW-Authenticate", "Digest nonce=1"),
            "[REDACTED]"
        );
        assert_eq!(
            redact_header_for_log("Content-Type", "application/xml"),
            "application/xml"
        );

        let redacted = redact_url_credentials(
            "https://alice:topsecret@nas.invalid/dav/file.pdf?token=abc&page=3#frag",
        );
        assert!(!redacted.contains("alice"));
        assert!(!redacted.contains("topsecret"));
        assert!(!redacted.contains("abc"));
        assert!(!redacted.contains("frag"));
        assert!(redacted.contains("page=3"));
    }

    #[test]
    fn quoted_pair_rejects_escaped_control_characters() {
        let digest = HttpAuth::digest("alice", "pw").unwrap();
        for bad in [
            "Digest realm=\"a\\\x01b\", nonce=\"n1\"",
            "Digest realm=\"a\\\x07b\", nonce=\"n1\"",
            "Digest realm=\"r\", nonce=\"n\\\u{0085}1\"",
        ] {
            assert_eq!(
                digest.parse_digest_challenge(bad),
                Err(AuthError::InvalidChallenge)
            );
        }
        // RFC 9110 §5.6.4 still permits escaped HTAB and printable quotes/backslashes.
        let ok = digest
            .parse_digest_challenge(r#"Digest realm="a\"\\	b", nonce="n1""#)
            .unwrap();
        assert_eq!(ok.realm, "a\"\\\tb");
    }
}
