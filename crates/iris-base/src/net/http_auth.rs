//! Controlled HTTP Basic (RFC 7617) and Digest (RFC 7616) authentication and
//! credential redaction helpers shared by `iris-app` and `iris-plugin-host`.

use super::http_client::is_tchar;
use crate::text::{
    find_ascii_ignore_case_raw, has_control_or_bidi, hex_encode, zeroize_bytes, zeroize_string,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use ring::{
    digest::{Context, SHA256},
    rand::{SecureRandom, SystemRandom},
};
use std::{borrow::Cow, collections::BTreeMap, fmt};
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
        f.write_str(match self {
            Self::InvalidCredentials => "invalid HTTP credentials",
            Self::UnsupportedScheme => "unsupported HTTP authentication scheme",
            Self::InsecureTransport => {
                "authenticated HTTP requires HTTPS or confirmed local destination"
            }
            Self::InvalidChallenge => "invalid HTTP authentication challenge",
            Self::UnsupportedAlgorithm => "unsupported HTTP Digest algorithm",
        })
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
        (raw.len() <= MAX_PASSWORD_BYTES && !has_ctl_line(&raw))
            .then_some(Self(raw))
            .ok_or(AuthError::InvalidCredentials)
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

fn validate_username(u: &str) -> Result<(), AuthError> {
    (!u.is_empty()
        && u.len() <= MAX_USERNAME_BYTES
        && !u.contains(':')
        && !has_ctl_line(u)
        && !has_control_or_bidi(u))
    .then_some(())
    .ok_or(AuthError::InvalidCredentials)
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

impl HttpAuth {
    fn from_creds(
        u: impl Into<String>,
        p: impl Into<String>,
        make: fn(String, SecretString) -> Self,
    ) -> Result<Self, AuthError> {
        let u = u.into();
        validate_username(&u)?;
        Ok(make(u, SecretString::new(p)?))
    }

    pub fn basic(u: impl Into<String>, p: impl Into<String>) -> Result<Self, AuthError> {
        Self::from_creds(u, p, |u, p| Self::Basic {
            username: u,
            password: p,
        })
    }
    pub fn digest(u: impl Into<String>, p: impl Into<String>) -> Result<Self, AuthError> {
        Self::from_creds(u, p, |u, p| Self::Digest {
            username: u,
            password: p,
        })
    }
    pub fn auto(u: impl Into<String>, p: impl Into<String>) -> Result<Self, AuthError> {
        Self::from_creds(u, p, |u, p| Self::Auto {
            username: u,
            password: p,
        })
    }
    pub fn is_authenticated(&self) -> bool {
        !matches!(self, Self::Anonymous)
    }

    /// Public hosts strictly require `"https"`. Cleartext `"http"` with credentials
    /// is permitted ONLY when the user explicitly confirmed a local destination.
    pub fn scheme_allowed(&self, scheme: &str, confirmed_local: bool) -> bool {
        match self {
            Self::Anonymous => matches!(scheme, "http" | "https"),
            _ => scheme == "https" || (confirmed_local && scheme == "http"),
        }
    }

    /// Preemptive `Authorization` header value, if applicable.
    pub fn preemptive_header(&self) -> Result<Option<String>, AuthError> {
        match self {
            Self::Basic { username, password } => {
                Ok(Some(encode_basic(username, password.expose())))
            }
            _ => Ok(None),
        }
    }

    /// Parse the strongest supported RFC 7616 `Digest` challenge from `WWW-Authenticate`.
    pub fn parse_digest_challenge(&self, www_auth: &str) -> Result<DigestChallenge, AuthError> {
        if !matches!(self, Self::Digest { .. } | Self::Auto { .. }) {
            return Err(AuthError::UnsupportedScheme);
        }
        select_best_digest(&parse_challenges(www_auth)?)
    }

    /// Compute an RFC 7616 `Authorization: Digest ...` header value for a previously
    /// parsed [`DigestChallenge`] using a fresh 128-bit cryptographic `cnonce`.
    pub fn authorize_digest(
        &self,
        challenge: &DigestChallenge,
        method: &str,
        uri: &str,
        nc: u32,
    ) -> Result<String, AuthError> {
        let mut raw = [0u8; 16];
        SystemRandom::new()
            .fill(&mut raw)
            .map_err(|_| AuthError::InvalidChallenge)?;
        self.authorize_digest_with_cnonce(challenge, method, uri, nc, &hex_encode(&raw))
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
        let (mut digest_in, qop_part) = if challenge.qop_auth {
            let nc_hex = format!("{nc:08x}");
            (
                format!("{ha1}:{}:{nc_hex}:{cnonce}:auth:{ha2}", challenge.nonce),
                format!(
                    r#", qop=auth, nc={nc_hex}, cnonce="{}""#,
                    escape_quoted(cnonce)
                ),
            )
        } else {
            (format!("{ha1}:{}:{ha2}", challenge.nonce), String::new())
        };
        let resp = alg.hash_hex(digest_in.as_bytes());
        zeroize_string(&mut digest_in);
        zeroize_string(&mut ha1);
        let opaque = challenge.opaque.as_deref().map_or(String::new(), |o| {
            format!(r#", opaque="{}""#, escape_quoted(o))
        });
        Ok(format!(
            r#"Digest username="{}", realm="{}", nonce="{}", uri="{}", algorithm={}, response="{resp}"{qop_part}{opaque}"#,
            escape_quoted(username),
            escape_quoted(&challenge.realm),
            escape_quoted(&challenge.nonce),
            escape_quoted(request_uri),
            alg.wire_name(),
        ))
    }

    /// Respond to a `401 WWW-Authenticate` header according to this auth mode.
    pub fn respond_to_challenge(
        &self,
        www_auth: &str,
        method: &str,
        uri: &str,
        nc: u32,
    ) -> Result<String, AuthError> {
        let parsed = parse_challenges(www_auth)?;
        let basic = |u, p: &SecretString| {
            parsed
                .iter()
                .any(|c| c.scheme.eq_ignore_ascii_case("basic"))
                .then(|| encode_basic(u, p.expose()))
                .ok_or(AuthError::UnsupportedScheme)
        };
        match self {
            Self::Anonymous => Err(AuthError::UnsupportedScheme),
            Self::Basic { username, password } => basic(username, password),
            Self::Digest { .. } => {
                self.authorize_digest(&select_best_digest(&parsed)?, method, uri, nc)
            }
            Self::Auto { username, password } => select_best_digest(&parsed)
                .and_then(|c| self.authorize_digest(&c, method, uri, nc))
                .or_else(|_| basic(username, password)),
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
        u64::from_be_bytes(ctx.finish().as_ref()[..8].try_into().unwrap()).max(1)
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
    const EXACT: &str = "authorization|proxy-authorization|cookie|set-cookie|www-authenticate|proxy-authenticate|authentication-info|proxy-authentication-info";
    const SUB: &[u8] = b"token|secret|api-key|apikey|password|credential";
    let nb = name.as_bytes();
    if EXACT.split('|').any(|s| name.eq_ignore_ascii_case(s))
        || SUB
            .split(|&b| b == b'|')
            .any(|p| find_ascii_ignore_case_raw(nb, p).is_some())
    {
        "[REDACTED]"
    } else {
        value
    }
}

#[inline]
fn is_sensitive_param_key(key: &str) -> bool {
    let kb = key.as_bytes();
    if kb.len() < 3 {
        return false;
    }
    if key.eq_ignore_ascii_case("code")
        || (kb.len() >= 5
            && matches!(kb[kb.len() - 5], b'_' | b'-')
            && kb[kb.len() - 4..].eq_ignore_ascii_case(b"code"))
    {
        return true;
    }
    let eq = |s: &[u8], p: &[u8]| s.len() >= p.len() && s[..p.len()].eq_ignore_ascii_case(p);
    (0..=kb.len() - 3).any(|i| {
        let r = &kb[i..];
        match r[0] | 0x20 {
            b't' => eq(r, b"token"),
            b's' => eq(r, b"sig") || eq(r, b"secret") || eq(r, b"session"),
            b'k' => eq(r, b"key"),
            b'a' => eq(r, b"auth"),
            b'p' => eq(r, b"pwd") || eq(r, b"pass"),
            b'c' => eq(r, b"cookie") || eq(r, b"credential"),
            b'b' => eq(r, b"bearer"),
            b'j' => eq(r, b"jwt"),
            _ => false,
        }
    })
}

#[inline]
fn decode_param_key(raw_key: &str) -> Cow<'_, str> {
    if !raw_key.as_bytes().iter().any(|&b| matches!(b, b'%' | b'+')) {
        return Cow::Borrowed(raw_key);
    }
    let s = if raw_key.contains('+') {
        Cow::Owned(raw_key.replace('+', " "))
    } else {
        Cow::Borrowed(raw_key)
    };
    Cow::Owned(
        percent_encoding::percent_decode_str(&s)
            .decode_utf8_lossy()
            .into_owned(),
    )
}

fn write_scrubbed_param(out: &mut String, part: &str) -> bool {
    match part.split_once('=') {
        Some((raw_k, _)) => {
            let decoded = decode_param_key(raw_k);
            if !is_sensitive_param_key(&decoded) {
                out.push_str(part);
                return false;
            }
            if decoded.contains(['=', '&', ';', '?', '#', '%']) {
                out.push_str("REDACTED");
            } else {
                out.push_str(raw_k);
                out.push_str("=REDACTED");
            }
            true
        }
        None => {
            if is_sensitive_param_key(&decode_param_key(part)) {
                out.push_str("REDACTED");
                true
            } else {
                out.push_str(part);
                false
            }
        }
    }
}

fn redact_matrix_path(path: &str) -> Option<String> {
    if !path.as_bytes().contains(&b';') {
        return None;
    }
    let (mut changed, mut out) = (false, String::with_capacity(path.len()));
    for (i, seg) in path.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        let mut parts = seg.split(';');
        out.push_str(parts.next().unwrap_or_default());
        for param in parts {
            out.push(';');
            changed |= write_scrubbed_param(&mut out, param);
        }
    }
    changed.then_some(out)
}

fn push_scrubbed_query(out: &mut String, raw_query: &str) {
    for (i, part) in raw_query
        .split(['&', ';'])
        .filter(|p| !p.is_empty())
        .enumerate()
    {
        out.push(if i == 0 { '?' } else { '&' });
        write_scrubbed_param(out, part);
    }
}

const CLEAN_HOST_LUT: [u8; 256] = {
    let (mut t, mut i) = ([0u8; 256], 0);
    while i < 256 {
        let b = i as u8;
        t[i] = (b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-')) as u8;
        i += 1;
    }
    t
};

#[inline]
fn is_clean_borrowed_http_url(raw: &str) -> bool {
    let rb = raw.as_bytes();
    let (scheme_len, def_port): (usize, &[u8]) = if rb.starts_with(b"https://") {
        (8, b"443")
    } else if rb.starts_with(b"http://") {
        (7, b"80")
    } else {
        return false;
    };
    let rest = &rb[scheme_len..];
    let (hp, q) =
        memchr::memchr(b'?', rest).map_or((rest, None), |i| (&rest[..i], Some(&rest[i + 1..])));
    let Some(slash) = memchr::memchr(b'/', hp) else {
        return false;
    };
    let (auth, path) = (&hp[..slash], &hp[slash..]);
    let (host, port) =
        memchr::memchr(b':', auth).map_or((auth, None), |c| (&auth[..c], Some(&auth[c + 1..])));
    if host.is_empty()
        || host[0] == b'.'
        || host[host.len() - 1] == b'.'
        || host.iter().any(|&b| CLEAN_HOST_LUT[b as usize] == 0)
        || host.windows(2).any(|w| w == b"..")
        || find_ascii_ignore_case_raw(host, b"xn--").is_some()
        || port.is_some_and(|p| {
            p.is_empty()
                || p[0] == b'0'
                || p == def_port
                || std::str::from_utf8(p)
                    .ok()
                    .and_then(|s| s.parse::<u16>().ok())
                    .is_none()
        })
    {
        return false;
    }
    let last_label = host.rsplit(|&b| b == b'.').next().unwrap_or_default();
    if last_label.iter().all(u8::is_ascii_digit) {
        let mut octs = host.split(|&b| b == b'.');
        let ok = (0..4).all(|_| {
            octs.next().is_some_and(|o| {
                (o == b"0" || !o.starts_with(b"0"))
                    && std::str::from_utf8(o)
                        .ok()
                        .and_then(|s| s.parse::<u8>().ok())
                        .is_some()
            })
        }) && octs.next().is_none();
        if !ok {
            return false;
        }
    }
    path.iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_'))
        && !path.windows(2).any(|w| w == b"/.")
        && q.is_none_or(|qb| {
            !qb.is_empty()
                && qb.iter().all(|&b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'&' | b'=' | b'.' | b'-' | b'_' | b'/' | b'~')
                })
                && qb.split(|&b| b == b'&').all(|p| {
                    !p.is_empty() && {
                        let k = memchr::memchr(b'=', p).map_or(p, |e| &p[..e]);
                        !is_sensitive_param_key(std::str::from_utf8(k).unwrap_or_default())
                    }
                })
        })
}

/// Strip embedded userinfo, fragments, matrix credentials, and sensitive query
/// parameter values from a URL, returning `Cow::Borrowed` with zero allocations
/// when `raw` is already a clean `http://` or `https://` URL.
pub fn redact_url_credentials_cow(raw: &str) -> Cow<'_, str> {
    if is_clean_borrowed_http_url(raw) {
        return Cow::Borrowed(raw);
    }
    let Ok(mut url) = Url::parse(raw) else {
        return Cow::Borrowed("[REDACTED_URL]");
    };
    if url.cannot_be_a_base()
        || ((!url.username().is_empty() || url.password().is_some())
            && (url.set_username("").is_err() || url.set_password(None).is_err()))
    {
        return Cow::Borrowed("[REDACTED_URL]");
    }
    url.set_fragment(None);
    if let Some(clean_path) = redact_matrix_path(url.path()) {
        url.set_path(&clean_path);
    }
    if let Some(raw_query) = url.query().filter(|q| !q.is_empty()).map(str::to_owned) {
        let mut scrubbed = String::with_capacity(raw_query.len() + 16);
        push_scrubbed_query(&mut scrubbed, &raw_query);
        url.set_query(scrubbed.strip_prefix('?'));
    }
    Cow::Owned(url.into())
}

/// Strip embedded userinfo, fragments, and sensitive query parameter values from a URL
/// before displaying or logging it.
pub fn redact_url_credentials(raw: &str) -> String {
    redact_url_credentials_cow(raw).into_owned()
}

pub(crate) fn encode_basic_bytes(username: &[u8], password: &[u8]) -> String {
    let mut combined = Vec::with_capacity(username.len() + 1 + password.len());
    combined.extend_from_slice(username);
    combined.push(b':');
    combined.extend_from_slice(password);
    let mut encoded = BASE64_STANDARD.encode(&combined);
    zeroize_bytes(&mut combined);
    let header = format!("Basic {encoded}");
    zeroize_string(&mut encoded);
    header
}

fn encode_basic(username: &str, password: &str) -> String {
    encode_basic_bytes(username.as_bytes(), password.as_bytes())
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
    let (mut bad_alg, mut best) = (false, None::<DigestChallenge>);
    for raw in challenges
        .iter()
        .filter(|r| r.scheme.eq_ignore_ascii_case("digest"))
    {
        let Some(algorithm) =
            DigestAlgorithm::parse(raw.params.get("algorithm").map(String::as_str))
        else {
            bad_alg = true;
            continue;
        };
        let (Some(realm), Some(nonce)) = (
            raw.params.get("realm"),
            raw.params.get("nonce").filter(|n| !n.is_empty()),
        ) else {
            return Err(AuthError::InvalidChallenge);
        };
        let qop_auth = match raw.params.get("qop") {
            None => false,
            Some(q) if q.split(',').any(|s| s.trim().eq_ignore_ascii_case("auth")) => true,
            Some(_) => continue,
        };
        let cand = DigestChallenge {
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
            .is_none_or(|b| (cand.algorithm, cand.qop_auth) > (b.algorithm, b.qop_auth))
        {
            best = Some(cand);
        }
    }
    best.ok_or(if bad_alg {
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
    let skip = |p: &mut usize, pred: fn(u8) -> bool| {
        while bytes.get(*p).is_some_and(|&b| pred(b)) {
            *p += 1;
        }
    };
    let skip_ows = |p: &mut usize| skip(p, |b| matches!(b, b' ' | b'\t'));
    let eat_comma = |p: &mut usize| {
        let hit = bytes.get(*p) == Some(&b',');
        *p += usize::from(hit);
        hit
    };
    let read_token = |p: &mut usize| {
        let start = *p;
        skip(p, is_tchar);
        (*p > start).then(|| header[start..*p].to_owned())
    };
    let try_token68 = |p: &mut usize, from: usize| {
        let mut q = from;
        while bytes
            .get(q)
            .is_some_and(|&b| is_token68_char(b) && b != b'=')
        {
            q += 1;
        }
        if q == from {
            return false;
        }
        while bytes.get(q) == Some(&b'=') {
            q += 1;
        }
        skip_ows(&mut q);
        matches!(bytes.get(q), None | Some(b',')) && {
            *p = q;
            eat_comma(p);
            true
        }
    };

    while pos < bytes.len() {
        skip(&mut pos, |b| matches!(b, b' ' | b'\t' | b','));
        if pos >= bytes.len() {
            break;
        }
        if out.len() >= MAX_CHALLENGES {
            return Err(AuthError::InvalidChallenge);
        }
        let mut cur = RawChallenge {
            scheme: read_token(&mut pos).ok_or(AuthError::InvalidChallenge)?,
            params: BTreeMap::new(),
        };
        skip_ows(&mut pos);
        if !eat_comma(&mut pos) {
            loop {
                skip_ows(&mut pos);
                if pos >= bytes.len() {
                    break;
                }
                if eat_comma(&mut pos) {
                    continue;
                }
                let saved = pos;
                let Some(ident) = read_token(&mut pos) else {
                    if !cur.params.is_empty() || !try_token68(&mut pos, saved) {
                        return Err(AuthError::InvalidChallenge);
                    }
                    break;
                };
                skip_ows(&mut pos);
                if bytes.get(pos) == Some(&b'=') {
                    if cur.params.is_empty() && try_token68(&mut pos, saved) {
                        break;
                    }
                    pos += 1;
                    skip_ows(&mut pos);
                    if cur.params.len() >= MAX_PARAMS_PER_CHALLENGE {
                        return Err(AuthError::InvalidChallenge);
                    }
                    let val = if bytes.get(pos) == Some(&b'"') {
                        parse_quoted_string(header, &mut pos)?
                    } else {
                        read_token(&mut pos).ok_or(AuthError::InvalidChallenge)?
                    };
                    if cur.params.insert(ident.to_ascii_lowercase(), val).is_some() {
                        return Err(AuthError::InvalidChallenge);
                    }
                    skip_ows(&mut pos);
                    if pos < bytes.len() && !eat_comma(&mut pos) {
                        return Err(AuthError::InvalidChallenge);
                    }
                } else if cur.params.is_empty() && try_token68(&mut pos, saved) {
                    break;
                } else {
                    pos = saved;
                    break;
                }
            }
        }
        out.push(cur);
    }
    (!out.is_empty())
        .then_some(out)
        .ok_or(AuthError::InvalidChallenge)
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
    msg.resize((msg.len() + 8).next_multiple_of(64) - 8, 0);
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let words: [u32; 16] = chunk.as_chunks::<4>().0[..16]
            .try_into()
            .map(|a: [[u8; 4]; 16]| a.map(u32::from_le_bytes))
            .unwrap();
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
        let auth = HttpAuth::digest("Mufasa", "Circle of Life").unwrap();
        let sign = |c: &DigestChallenge| {
            auth.authorize_digest_with_cnonce(
                c,
                "GET",
                "/dir/index.html",
                1,
                "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
            )
            .unwrap()
        };
        let www = r#"Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=SHA-256, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS", Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=MD5, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#;
        let sha_challenge = auth.parse_digest_challenge(www).unwrap();
        assert_eq!(sha_challenge.algorithm, DigestAlgorithm::Sha256);
        let sha_header = sign(&sha_challenge);
        for tok in [
            r#"response="753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1""#,
            "algorithm=SHA-256",
            "nc=00000001",
            r#"opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#,
        ] {
            assert!(sha_header.contains(tok), "got {sha_header}");
        }
        let md5_www = r#"Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=MD5, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#;
        let md5_header = sign(&auth.parse_digest_challenge(md5_www).unwrap());
        assert!(md5_header.contains(r#"response="8ca523f5e9506fed4657c9700eebdbec""#));
    }

    #[test]
    fn basic_auto_multi_challenge_and_transport_policy() {
        let basic = HttpAuth::basic("alice", "s3cr3t!").unwrap();
        assert_eq!(
            basic.preemptive_header().unwrap().as_deref(),
            Some("Basic YWxpY2U6czNjcjN0IQ==")
        );
        assert!(basic.scheme_allowed("https", false) && !basic.scheme_allowed("http", false));
        assert!(
            basic.scheme_allowed("http", true) && HttpAuth::Anonymous.scheme_allowed("http", false)
        );
        let dbg = format!("{basic:?}");
        assert!(!dbg.contains("alice") && !dbg.contains("s3cr3t!") && dbg.contains("[REDACTED]"));

        let auto = HttpAuth::auto("alice", "s3cr3t!").unwrap();
        assert_eq!(auto.preemptive_header().unwrap(), None);
        let both = r#"Basic realm="My, NAS", Digest realm="My, NAS", qop="auth", algorithm=SHA-256, nonce="n1""#;
        let resp = auto
            .respond_to_challenge(both, "PROPFIND", "/dav/", 1)
            .unwrap();
        assert!(resp.starts_with("Digest ") && resp.contains(r#"realm="My, NAS""#));
        let basic_only = r#"Basic realm="NAS""#;
        assert_eq!(
            auto.respond_to_challenge(basic_only, "PROPFIND", "/dav/", 1)
                .unwrap(),
            "Basic YWxpY2U6czNjcjN0IQ=="
        );
        let digest = HttpAuth::digest("alice", "s3cr3t!").unwrap();
        for (hdr, err) in [
            (basic_only, AuthError::UnsupportedScheme),
            (
                r#"Digest realm="r", nonce="n", qop="auth-int""#,
                AuthError::UnsupportedScheme,
            ),
            (
                r#"Digest realm="r", nonce="n", algorithm=SHA-512"#,
                AuthError::UnsupportedAlgorithm,
            ),
        ] {
            assert_eq!(digest.respond_to_challenge(hdr, "GET", "/a", 1), Err(err));
        }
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
        let a_other = HttpAuth::basic("alice", "p1")
            .unwrap()
            .account_fingerprint("https://other.invalid");
        assert!(a1 != 0 && a1 == a2 && a1 != b1 && a1 != a_other);

        assert_eq!(
            redact_header_for_log("Content-Type", "application/xml"),
            "application/xml"
        );
        let redacted = redact_url_credentials(
            "https://alice:topsecret@nas.invalid/dav/file.pdf?token=abc&page=3#frag",
        );
        for s in ["alice", "topsecret", "abc", "frag"] {
            assert!(!redacted.contains(s));
        }
        assert!(redacted.contains("page=3"));

        for clean in [
            "https://cdn.example.com/media/season01/episode_01.mp4",
            "http://127.0.0.1:18080/stream/seg0.ts?page=3&codec=avc1",
        ] {
            let cow = redact_url_credentials_cow(clean);
            assert!(matches!(cow, Cow::Borrowed(_)) && cow.as_ptr() == clean.as_ptr());
        }
        for opaque in "mailto:alice:topsecret@example.com|data:text/plain;base64,dG9wc2VjcmV0|urn:auth:alice:topsecret@nas.invalid".split('|') {
            assert_eq!(redact_url_credentials(opaque), "[REDACTED_URL]", "{opaque}");
        }
        let matrix_and_semi = redact_url_credentials(
            "https://nas.invalid/dav;jsessionid=topsecret1/file.pdf?page=2;token=topsecret2&%74oken=topsecret3&code=oauth_secret&pwd=pw4&jwt=j5&codec=avc1",
        );
        for leaked in "topsecret1|topsecret2|topsecret3|oauth_secret|pw4|j5".split('|') {
            assert!(!matrix_and_semi.contains(leaked), "{matrix_and_semi}");
        }
        assert!(matrix_and_semi.contains("page=2") && matrix_and_semi.contains("codec=avc1"));
        for (raw, expected) in [
            (
                "https://example.com/play?jwt_eyJhbGciOiJIUzI1NiJ9",
                "https://example.com/play?REDACTED",
            ),
            (
                "https://nas.invalid/cb?token%3Dtopsecret",
                "https://nas.invalid/cb?REDACTED",
            ),
            (
                "https://nas.invalid/cb?next%3Ftoken%3Dtopsecret=1",
                "https://nas.invalid/cb?REDACTED",
            ),
            (
                "https://nas.invalid/cb?api+key=topsecret",
                "https://nas.invalid/cb?api+key=REDACTED",
            ),
            (
                "https://nas.invalid/dav;token%3Dtopsecret=1/file.mp4",
                "https://nas.invalid/dav;REDACTED/file.mp4",
            ),
            (
                "https://nas.invalid/dav;token%3Dtopsecret",
                "https://nas.invalid/dav;REDACTED",
            ),
        ] {
            let scrubbed = redact_url_credentials(raw);
            assert_eq!(scrubbed, expected, "{raw}");
            assert!(!scrubbed.contains("topsecret") && !scrubbed.contains(' '));
        }
        for hdr in "Authorization|WWW-Authenticate|X-Api-Key|X-Auth-Token|X-Access-Token|Authentication-Info|Proxy-Authentication-Info|X-Client-Secret".split('|') {
            assert_eq!(redact_header_for_log(hdr, "topsecret"), "[REDACTED]", "{hdr}");
        }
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
