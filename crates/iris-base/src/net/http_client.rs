//! Minimal synchronous HTTP/1.1 + HTTPS (`rustls`) client for bounded requests,
//! remote photo header probing, stream URL validation, and redirect SSRF protection.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
pub mod address;
mod connection;

pub use address::{
    AddressKind, address_kind, is_public_or_tun_domain_ip, is_tun_or_nat64_domain_ip,
};
pub use connection::proxy;
use connection::remaining_timeout;
pub use connection::{
    ConnectionPolicy, HttpCancel, HttpClientError, HttpProxyMode, NetworkScope, SocketRegistration,
    Transport, connect_http_transport, connect_transport, contains_forbidden_url_char,
    has_malformed_percent_escape, http_request_target, validate_parsed_stream_url,
    validate_stream_url,
};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use url::{Host, Url};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REDIRECTS: usize = 5;
const MAX_RESPONSE_HEADER_BYTES: usize = 64 * 1024;
const MAX_CHUNK_LINE_BYTES: usize = 4 * 1024;

/// Stable, URL-free context for reporting which part of an HTTP exchange failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpPhase {
    Request,
    DnsLookup,
    ProxyConnect,
    TlsHandshake,
    ResponseHeaders,
    ResponseBody,
}

impl std::fmt::Display for HttpPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Request => "HTTP request",
            Self::DnsLookup => "system DNS lookup",
            Self::ProxyConnect => "system proxy connection",
            Self::TlsHandshake => "TLS handshake",
            Self::ResponseHeaders => "HTTP response headers",
            Self::ResponseBody => "HTTP response body",
        })
    }
}

pub fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// Cleans a header value received from a server before it is stored:
/// strips NUL, C0 controls (except HTAB), and DEL (`0x7F`), then trims HTTP OWS (`SP` / `HTAB`).
pub fn sanitize_header_value(value: &str) -> String {
    let trimmed = value.trim_matches([' ', '\t']);
    if !trimmed
        .bytes()
        .any(|b| (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return trimmed.to_owned();
    }
    let filtered: String = trimmed
        .chars()
        .filter(|&c| c == '\t' || ((c as u32) >= 0x20 && c != '\x7f'))
        .collect();
    let retrimmed = filtered.trim_matches([' ', '\t']);
    if retrimmed.len() == filtered.len() {
        filtered
    } else {
        retrimmed.to_owned()
    }
}

#[inline]
fn is_forbidden_request_header(name: &str) -> bool {
    match name.len() {
        2 => name.eq_ignore_ascii_case("te"),
        4 => name.eq_ignore_ascii_case("host"),
        6 => name.eq_ignore_ascii_case("expect"),
        7 => name.eq_ignore_ascii_case("upgrade") || name.eq_ignore_ascii_case("trailer"),
        10 => name.eq_ignore_ascii_case("connection"),
        14 => name.eq_ignore_ascii_case("content-length"),
        16 => name.eq_ignore_ascii_case("proxy-connection"),
        17 => name.eq_ignore_ascii_case("transfer-encoding"),
        19 => name.eq_ignore_ascii_case("proxy-authorization"),
        _ => false,
    }
}

#[inline]
fn is_managed_wire_header(name: &str) -> bool {
    match name.len() {
        4 => name.eq_ignore_ascii_case("host"),
        10 => name.eq_ignore_ascii_case("connection"),
        14 => name.eq_ignore_ascii_case("content-length"),
        15 => name.eq_ignore_ascii_case("accept-encoding"),
        16 => name.eq_ignore_ascii_case("proxy-connection"),
        17 => name.eq_ignore_ascii_case("transfer-encoding"),
        19 => name.eq_ignore_ascii_case("proxy-authorization"),
        _ => false,
    }
}

fn host_header(url: &Url) -> String {
    match url.host() {
        Some(Host::Ipv6(address)) => format!("[{address}]"),
        _ => url.host_str().unwrap_or("localhost").to_owned(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderValidationError {
    QuotaExceeded,
    InvalidName,
    InvalidValue,
    ForbiddenHeader,
}

/// Single request-header policy shared by host HTTP clients and plugin `RawRequest`/socket APIs.
/// Enforces count (`<= 128`), wire budget (`<= 64 KiB`), RFC 9110 `tchar` names, Latin-1
/// non-control values, and forbidden hop-by-hop / framing header names.
pub fn validate_header_pairs<'a, I>(
    headers: I,
) -> std::result::Result<(), (&'a str, HeaderValidationError)>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut count = 0usize;
    let mut total = 0usize;
    for (name, value) in headers {
        count += 1;
        if count > 128 {
            return Err((name, HeaderValidationError::QuotaExceeded));
        }
        total = total.saturating_add(name.len() + value.len() + 4);
        if name.is_empty() || !name.bytes().all(is_tchar) {
            return Err((name, HeaderValidationError::InvalidName));
        }
        let mut non_ascii = false;
        for b in value.bytes() {
            if b == 0x7f || (b < 0x20 && b != b'\t') {
                return Err((name, HeaderValidationError::InvalidValue));
            }
            if b >= 0x80 {
                non_ascii = true;
            }
        }
        if non_ascii && value.chars().any(|c| u32::from(c) > 255) {
            return Err((name, HeaderValidationError::InvalidValue));
        }
        if is_forbidden_request_header(name) {
            return Err((name, HeaderValidationError::ForbiddenHeader));
        }
        if total > 65536 {
            return Err((name, HeaderValidationError::QuotaExceeded));
        }
    }
    Ok(())
}

/// Validates caller-supplied request headers. Invalid names and control bytes
/// are rejected instead of rewritten: truncating `X-A\r\nHost: b` or dropping
/// characters would silently send something other than what the caller asked
/// for. Only optional whitespace around a value is trimmed (RFC 9110 5.5).
pub fn validate_request_headers(
    headers: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>> {
    validate_header_pairs(headers.iter().map(|(k, v)| (k.as_str(), v.as_str()))).map_err(
        |(name, kind)| match kind {
            HeaderValidationError::QuotaExceeded => {
                anyhow::anyhow!("HTTP request headers exceed quota")
            }
            HeaderValidationError::InvalidName => {
                anyhow::anyhow!("invalid HTTP request header name")
            }
            HeaderValidationError::InvalidValue => {
                // The value itself may be a credential; name the header only.
                anyhow::anyhow!("invalid HTTP request header value for {name}")
            }
            HeaderValidationError::ForbiddenHeader => {
                anyhow::anyhow!("forbidden hop-by-hop or framing HTTP header: {name}")
            }
        },
    )?;
    Ok(headers
        .iter()
        .map(|(name, value)| (name.clone(), value.trim_matches([' ', '\t']).to_owned()))
        .collect())
}

fn attach_origin_basic_auth(url: &Url, clean: &mut BTreeMap<String, String>) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use percent_encoding::percent_decode_str;
    if (!url.username().is_empty() || url.password().is_some())
        && header_ci(clean, "authorization").is_none()
    {
        let mut credentials: Vec<u8> = percent_decode_str(url.username()).collect();
        credentials.push(b':');
        credentials.extend(percent_decode_str(url.password().unwrap_or_default()));
        clean.insert(
            "Authorization".into(),
            format!("Basic {}", STANDARD.encode(credentials)),
        );
    }
}

pub fn origin_headers(
    url: &Url,
    headers: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>> {
    let mut clean = validate_request_headers(headers)?;
    attach_origin_basic_auth(url, &mut clean);
    Ok(clean)
}

fn header_ci<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

pub fn parse_decimal_u64(raw: &str) -> Option<u64> {
    super::range::parse_decimal_u64(raw).ok()
}

fn ensure_identity_headers(headers: &BTreeMap<String, String>) -> Result<()> {
    if headers
        .get("content-encoding")
        .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
    {
        bail!("unsupported HTTP content encoding");
    }
    Ok(())
}

pub type ResponseReader = io::Chain<Cursor<Vec<u8>>, connection::Transport>;

const CHUNKED_BUF_CAP: usize = 64 * 1024;

pub struct ChunkedReader<R = ResponseReader> {
    inner: BufReader<R>,
    line_buf: Vec<u8>,
    remaining: u64,
    need_crlf: bool,
    eof: bool,
}

impl<R: Read> ChunkedReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner: BufReader::with_capacity(CHUNKED_BUF_CAP, inner),
            line_buf: Vec::with_capacity(64),
            remaining: 0,
            need_crlf: false,
            eof: false,
        }
    }

    fn read_line_capped(&mut self) -> io::Result<&[u8]> {
        self.line_buf.clear();
        loop {
            let buf = self.inner.fill_buf()?;
            if buf.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated chunk framing",
                ));
            }
            let take = buf
                .iter()
                .position(|&b| b == b'\n')
                .map_or(buf.len(), |i| i + 1);
            if self.line_buf.len() + take > MAX_CHUNK_LINE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "chunk line too long",
                ));
            }
            self.line_buf.extend_from_slice(&buf[..take]);
            self.inner.consume(take);
            if self.line_buf.ends_with(b"\n") {
                break;
            }
        }
        if !self.line_buf.ends_with(b"\r\n") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing chunk line CRLF",
            ));
        }
        self.line_buf.truncate(self.line_buf.len() - 2);
        Ok(&self.line_buf)
    }
}

impl ChunkedReader<ResponseReader> {
    pub fn transport_mut(&mut self) -> &mut connection::Transport {
        self.inner.get_mut().get_mut().1
    }

    pub fn is_eof(&self) -> bool {
        self.eof
    }

    /// Recovers the underlying transport only when chunk framing reached clean
    /// EOF with zero unconsumed buffered bytes in either `BufReader` or prefix.
    pub fn into_reusable_transport(self) -> Option<connection::Transport> {
        if !self.eof || !self.inner.buffer().is_empty() {
            return None;
        }
        let (cursor, transport) = self.inner.into_inner().into_inner();
        if (cursor.position() as usize) != cursor.get_ref().len() {
            return None;
        }
        Some(transport)
    }
}

impl<R: Read> Read for ChunkedReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.eof {
            return Ok(0);
        }
        while self.remaining == 0 {
            if self.need_crlf {
                let mut end = [0; 2];
                self.inner.read_exact(&mut end)?;
                if end != *b"\r\n" {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "missing chunk CRLF",
                    ));
                }
            }
            self.need_crlf = false;
            let line = self.read_line_capped()?;
            let mut hex = line.split(|&b| b == b';').next().unwrap_or_default();
            // RFC 9112 §7.1.1 allows BWS (SP / HTAB) after chunk-size before `;` or CRLF.
            while let Some(&last) = hex.last() {
                if last == b' ' || last == b'\t' {
                    hex = &hex[..hex.len() - 1];
                } else {
                    break;
                }
            }
            let hex = std::str::from_utf8(hex)
                .ok()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
            let size = u64::from_str_radix(hex, 16)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
            if size == 0 {
                for _ in 0..64 {
                    if self.read_line_capped()?.is_empty() {
                        self.eof = true;
                        return Ok(0);
                    }
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "too many chunk trailers",
                ));
            }
            self.remaining = size;
        }
        let cap = (out.len() as u64).min(self.remaining) as usize;
        let n = self.inner.read(&mut out[..cap])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated chunk",
            ));
        }
        self.remaining -= n as u64;
        self.need_crlf = self.remaining == 0;
        Ok(n)
    }
}

pub enum HttpBody {
    Empty,
    Chunked(Box<ChunkedReader>),
    Fixed(ResponseReader, u64),
    CloseDelimited(ResponseReader),
}

impl HttpBody {
    pub fn is_eof(&self) -> bool {
        match self {
            Self::Empty => true,
            Self::Chunked(body) => body.is_eof(),
            Self::Fixed(_, left) => *left == 0,
            Self::CloseDelimited(_) => false,
        }
    }

    /// Extracts the underlying keep-alive transport when a self-delimited body
    /// has been completely drained with no trailing buffered bytes, replacing
    /// `self` with `HttpBody::Empty`.
    pub fn try_into_reusable_transport(&mut self) -> Option<connection::Transport> {
        let reusable = match self {
            Self::Fixed(reader, 0) => {
                let cursor = &reader.get_ref().0;
                (cursor.position() as usize) == cursor.get_ref().len()
            }
            Self::Chunked(body) => {
                body.is_eof()
                    && body.inner.buffer().is_empty()
                    && (body.inner.get_ref().get_ref().0.position() as usize)
                        == body.inner.get_ref().get_ref().0.get_ref().len()
            }
            Self::Empty | Self::Fixed(_, _) | Self::CloseDelimited(_) => false,
        };
        if !reusable {
            return None;
        }
        match std::mem::replace(self, Self::Empty) {
            Self::Fixed(reader, 0) => Some(reader.into_inner().1),
            Self::Chunked(body) => body.into_reusable_transport(),
            _ => None,
        }
    }

    pub fn set_body_deadline(&mut self, deadline: Option<Instant>) -> io::Result<()> {
        let transport = match self {
            Self::Empty => return Ok(()),
            Self::Chunked(body) => body.transport_mut(),
            Self::Fixed(body, _) | Self::CloseDelimited(body) => body.get_mut().1,
        };
        transport.set_body_deadline(deadline)
    }
}

impl Read for HttpBody {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Empty => Ok(0),
            Self::Chunked(body) => body.read(out),
            Self::CloseDelimited(body) => body.read(out),
            Self::Fixed(body, left) => {
                let cap = (*left).min(out.len() as u64) as usize;
                if cap == 0 {
                    return Ok(0);
                }
                let n = body.read(&mut out[..cap])?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated HTTP body",
                    ));
                }
                *left -= n as u64;
                Ok(n)
            }
        }
    }
}

pub struct HttpStream {
    pub status: u16,
    pub url: Url,
    pub headers: BTreeMap<String, String>,
    pub set_cookies: Vec<String>,
    body: HttpBody,
    _socket: SocketRegistration,
}

impl HttpStream {
    pub fn body(&mut self) -> &mut impl Read {
        &mut self.body
    }
}

pub struct Request<'a> {
    pub method: &'a str,
    pub url: Url,
    pub headers: &'a BTreeMap<String, String>,
    pub body: Option<&'a [u8]>,
    /// Generated by Iris or validated as a single numeric byte range at the relay.
    pub range: Option<&'a str>,
}

pub fn open_stream(
    req: Request<'_>,
    scope: &NetworkScope,
    cancel: &HttpCancel,
    deadline: Option<Instant>,
) -> Result<HttpStream> {
    open_stream_with_credentials(req, scope.source(), scope, cancel, deadline)
}
/// A user-approved transfer must not follow even a same-origin redirect.
pub fn open_stream_once(
    req: Request<'_>,
    scope: &NetworkScope,
    cancel: &HttpCancel,
    deadline: Instant,
) -> Result<HttpStream> {
    open_stream_once_checked(req, scope, cancel, deadline, None)
}

/// Like `open_stream_once`, but returns `3xx` redirect responses directly to
/// the caller so host code can inspect `Location`, re-validate each hop with
/// `http_scope`, strip cross-origin credentials, and ask for user approval.
pub fn open_stream_hop(
    req: Request<'_>,
    scope: &NetworkScope,
    cancel: &HttpCancel,
    deadline: Instant,
) -> Result<HttpStream> {
    open_stream_inner(
        req,
        scope.source(),
        scope,
        cancel,
        Some(deadline),
        None,
        None,
    )
}

/// Like open_stream_once, with one earlier check on a shared response.
/// Once that time is reached the remaining reader must still be active.
/// The request token still handles immediate withdrawal of all readers.
pub fn open_stream_once_checked(
    req: Request<'_>,
    scope: &NetworkScope,
    cancel: &HttpCancel,
    deadline: Instant,
    recheck: Option<(Instant, &HttpCancel)>,
) -> Result<HttpStream> {
    open_stream_inner(
        req,
        scope.source(),
        scope,
        cancel,
        Some(deadline),
        Some(0),
        recheck,
    )
}

#[derive(Debug, PartialEq, Eq)]
pub struct ParsedResponseHead {
    pub status: u16,
    pub header_end: usize,
    pub headers: BTreeMap<String, String>,
    pub set_cookies: Vec<String>,
}

#[derive(Default)]
struct ResponseHeadCursor {
    header_start: usize,
    scan_offset: usize,
    interim_count: usize,
}

/// Parses buffered HTTP response blocks, skipping up to 8 informational `1xx` (`101` rejected).
pub fn parse_response_head(raw: &[u8]) -> Result<Option<ParsedResponseHead>> {
    parse_response_head_from(raw, &mut ResponseHeadCursor::default())
}

fn parse_response_head_from(
    raw: &[u8],
    cursor: &mut ResponseHeadCursor,
) -> Result<Option<ParsedResponseHead>> {
    if raw.len() > MAX_RESPONSE_HEADER_BYTES {
        bail!("HTTP response headers exceed limit");
    }
    loop {
        let search_from = cursor.scan_offset.max(cursor.header_start);
        let Some(i) = raw[search_from..].windows(4).position(|w| w == b"\r\n\r\n") else {
            cursor.scan_offset = raw.len().saturating_sub(3).max(cursor.header_start);
            return Ok(None);
        };
        let end = search_from + i + 4;
        let mut slots = [httparse::EMPTY_HEADER; 128];
        let mut parsed = httparse::Response::new(&mut slots);
        if !parsed.parse(&raw[cursor.header_start..end])?.is_complete() {
            bail!("incomplete HTTP response headers");
        }
        let version = parsed.version.context("missing HTTP version")?;
        let status = parsed.code.context("missing HTTP status")?;
        if (100..200).contains(&status) {
            cursor.interim_count += 1;
            if status == 101
                || cursor.interim_count > 8
                || version == 0
                || parsed
                    .headers
                    .iter()
                    .any(|h| h.name.eq_ignore_ascii_case("transfer-encoding"))
            {
                bail!("unsupported HTTP informational response");
            }
            cursor.header_start = end;
            cursor.scan_offset = end;
            continue;
        }
        let mut values = BTreeMap::<String, String>::new();
        let mut set_cookies = Vec::new();
        for h in parsed.headers {
            let val = sanitize_header_value(&String::from_utf8_lossy(h.value));
            let name = h.name.to_ascii_lowercase();
            // RFC 9110 §5.3: `Set-Cookie` must never be folded with `", "`.
            if name == "set-cookie" {
                set_cookies.push(val);
                continue;
            }
            if let Some(prev) = values.get_mut(&name) {
                match name.as_str() {
                    "content-length" | "content-range" | "content-type" | "location" => {
                        bail!("duplicate HTTP {name} header");
                    }
                    _ => {
                        prev.push_str(", ");
                        prev.push_str(&val);
                    }
                }
            } else {
                values.insert(name, val);
            }
        }
        if version == 0 && values.contains_key("transfer-encoding") {
            bail!("HTTP/1.0 response must not include Transfer-Encoding");
        }
        if values.contains_key("transfer-encoding") && values.contains_key("content-length") {
            bail!("HTTP response must not include both Transfer-Encoding and Content-Length");
        }
        return Ok(Some(ParsedResponseHead {
            status,
            header_end: end,
            headers: values,
            set_cookies,
        }));
    }
}

fn open_stream_with_credentials(
    req: Request<'_>,
    credential_origin: &Url,
    scope: &NetworkScope,
    cancel: &HttpCancel,
    deadline: Option<Instant>,
) -> Result<HttpStream> {
    open_stream_inner(
        req,
        credential_origin,
        scope,
        cancel,
        deadline,
        Some(MAX_REDIRECTS),
        None,
    )
}

fn open_stream_inner(
    req: Request<'_>,
    credential_origin: &Url,
    scope: &NetworkScope,
    cancel: &HttpCancel,
    deadline: Option<Instant>,
    redirect_limit: Option<usize>,
    recheck: Option<(Instant, &HttpCancel)>,
) -> Result<HttpStream> {
    let Request {
        method,
        url,
        headers,
        body,
        range,
    } = req;
    let mut cur_method = method.trim().to_ascii_uppercase();
    if cur_method.is_empty() || !cur_method.bytes().all(is_tchar) {
        bail!("invalid HTTP method");
    }
    // Validate caller headers unconditionally even when cross-origin stripping drops them.
    let validated = validate_request_headers(headers)?;
    let mut cur_headers = if url.origin() == credential_origin.origin() {
        let mut clean = validated;
        attach_origin_basic_auth(credential_origin, &mut clean);
        clean
    } else {
        BTreeMap::new()
    };
    if range.is_some() {
        cur_headers.retain(|k, _| !k.eq_ignore_ascii_case("range"));
    }
    let (mut cur_url, mut cur_body) = (url, body);
    let header_deadline = deadline.unwrap_or_else(|| Instant::now() + CONNECT_TIMEOUT + IO_TIMEOUT);

    for redirect in 0..=redirect_limit.unwrap_or(0) {
        let (mut transport, registration, proxy_mode) =
            connect_http_transport(&cur_url, scope, cancel, Some(header_deadline))?;
        if let Some((at, remaining)) = recheck {
            transport.recheck_read_at(at, remaining)?;
        }
        let target = http_request_target(&cur_url, &proxy_mode);
        let host = host_header(&cur_url);
        let mut wire = String::with_capacity(256 + target.len());
        let _ = write!(wire, "{cur_method} {target} HTTP/1.1\r\nHost: {host}");
        match (cur_url.scheme(), cur_url.port()) {
            ("http", Some(80)) | ("https", Some(443)) | (_, None) => wire.push_str("\r\n"),
            (_, Some(p)) => {
                let _ = write!(wire, ":{p}\r\n");
            }
        }
        if let HttpProxyMode::ForwardProxy { proxy_auth } = &proxy_mode {
            wire.push_str("Proxy-Connection: close\r\n");
            if let Some(auth) = proxy_auth {
                let _ = write!(wire, "Proxy-Authorization: {auth}\r\n");
            }
        }
        if header_ci(&cur_headers, "User-Agent").is_none() {
            wire.push_str(concat!(
                "User-Agent: Iris/",
                env!("CARGO_PKG_VERSION"),
                "\r\n"
            ));
        }
        if let Some(range) = range {
            let _ = write!(wire, "Range: {range}\r\n");
        }
        wire.push_str("Accept-Encoding: identity\r\n");
        for (k, v) in &cur_headers {
            if !is_managed_wire_header(k) {
                let _ = write!(wire, "{k}: {v}\r\n");
            }
        }
        if let Some(payload) = cur_body {
            let _ = write!(wire, "Content-Length: {}\r\n", payload.len());
        }
        wire.push_str("Connection: close\r\n\r\n");
        let mut wire_bytes = wire.into_bytes();
        if let Some(payload) = cur_body.filter(|b| !b.is_empty()) {
            if payload.len() <= 16 * 1024 {
                wire_bytes.extend_from_slice(payload);
                transport.write_all(&wire_bytes)?;
            } else {
                transport.write_all(&wire_bytes)?;
                transport.write_all(payload)?;
            }
        } else {
            transport.write_all(&wire_bytes)?;
        }
        transport.flush()?;

        let (mut raw, mut tmp) = (Vec::with_capacity(2048), [0u8; 4096]);
        let mut head_cursor = ResponseHeadCursor::default();
        let ParsedResponseHead {
            status,
            header_end,
            headers: resp_headers,
            set_cookies,
        } = loop {
            remaining_timeout(cancel, Some(header_deadline), IO_TIMEOUT)?;
            if raw.len() >= MAX_RESPONSE_HEADER_BYTES {
                bail!("HTTP response headers exceed limit");
            }
            let n = transport
                .read(&mut tmp[..(MAX_RESPONSE_HEADER_BYTES - raw.len()).min(4096)])
                .context(HttpPhase::ResponseHeaders)?;
            if n == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof))
                    .context(HttpPhase::ResponseHeaders);
            }
            raw.extend_from_slice(&tmp[..n]);
            if let Some(parsed) = parse_response_head_from(&raw, &mut head_cursor)? {
                break parsed;
            }
        };

        if let Some(limit) = redirect_limit
            && matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some(loc) = resp_headers.get("location").filter(|s| !s.is_empty())
        {
            if redirect == limit {
                bail!("exceeded maximum HTTP redirects ({limit})");
            }
            let next_url = validate_parsed_stream_url(cur_url.join(loc)?)?;
            if cur_url.scheme() == "https" && next_url.scheme() != "https" {
                bail!("refusing an HTTPS redirect to an insecure transport");
            }
            let changed_origin = cur_url.origin() != next_url.origin();
            if changed_origin {
                cur_headers.clear();
            }
            if (status == 303 && !matches!(cur_method.as_str(), "GET" | "HEAD"))
                || (matches!(status, 301 | 302) && cur_method == "POST")
            {
                cur_method = "GET".into();
                cur_body = None;
                cur_headers.retain(|k, _| !k.eq_ignore_ascii_case("content-type"));
            }
            if changed_origin && cur_body.is_some_and(|b| !b.is_empty()) {
                bail!("refusing to forward a request body across HTTP origins");
            }
            cur_url = next_url;
            continue;
        }

        transport.set_body_deadline(deadline)?;
        let content_len = resp_headers
            .get("content-length")
            .map(|s| parse_decimal_u64(s).context("invalid HTTP Content-Length"))
            .transpose()?;
        let mut prefix = Cursor::new(raw);
        prefix.set_position(header_end as u64);
        let chained = prefix.chain(transport);
        let is_chunked = match resp_headers.get("transfer-encoding").map(String::as_str) {
            Some(te) if te.eq_ignore_ascii_case("chunked") => true,
            Some(_) => bail!("unsupported HTTP Transfer-Encoding"),
            None => false,
        };
        let body = if cur_method == "HEAD" || matches!(status, 204 | 304) {
            HttpBody::Empty
        } else if is_chunked {
            HttpBody::Chunked(Box::new(ChunkedReader::new(chained)))
        } else if let Some(len) = content_len {
            HttpBody::Fixed(chained, len)
        } else {
            HttpBody::CloseDelimited(chained)
        };
        return Ok(HttpStream {
            status,
            url: cur_url,
            headers: resp_headers,
            set_cookies,
            body,
            _socket: registration,
        });
    }
    bail!("HTTP redirect loop")
}

/// Reads at most `max` remaining bytes from an open [`HttpStream`] under `cancel` and `deadline`.
/// Enforces `Content-Encoding: identity` (or absent) and relies on [`HttpBody`] for framing.
/// When `truncate` is `false`, fails if the remaining body exceeds `max`.
pub fn read_bounded(
    stream: &mut HttpStream,
    max: usize,
    truncate: bool,
    cancel: &HttpCancel,
    deadline: Instant,
) -> Result<Vec<u8>> {
    ensure_identity_headers(&stream.headers)?;
    // Framing is determined once in open_stream. Content-Length on HEAD/304
    // describes a representation, and a caller may have consumed a prefix.
    let remaining_len = match &stream.body {
        HttpBody::Fixed(_, remaining) => Some(*remaining),
        _ => None,
    };
    if !truncate && remaining_len.is_some_and(|n| n > max as u64) {
        bail!("HTTP body exceeds byte limit");
    }
    let limit = if truncate { max } else { max.saturating_add(1) };
    let initial_cap = remaining_len
        .and_then(|n| usize::try_from(n).ok())
        .map_or(0, |n| n.min(limit).min(256 * 1024));
    let mut out = Vec::with_capacity(initial_cap);
    let mut buf = [0u8; 64 * 1024];
    while out.len() < limit {
        remaining_timeout(cancel, Some(deadline), IO_TIMEOUT)?;
        let cap = (limit - out.len()).min(buf.len());
        let n = stream.body.read(&mut buf[..cap])?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    if out.len() > max {
        bail!("HTTP body exceeds byte limit");
    }
    Ok(out)
}

pub fn fetch_subtitle_bytes(
    url: Url,
    headers: &BTreeMap<String, String>,
    credential_origin: &Url,
    scope: &NetworkScope,
    cancel: &HttpCancel,
) -> Result<Vec<u8>> {
    let deadline = Instant::now() + CONNECT_TIMEOUT + IO_TIMEOUT;
    let mut response = open_stream_with_credentials(
        Request {
            method: "GET",
            url,
            headers,
            body: None,
            range: None,
        },
        credential_origin,
        scope,
        cancel,
        Some(deadline),
    )?;
    if response.status != 200 {
        bail!("subtitle HTTP fetch failed with status {}", response.status);
    }
    read_bounded(&mut response, 8 * 1024 * 1024, false, cancel, deadline)
}

pub fn fetch_range(
    url: &str,
    headers: &BTreeMap<String, String>,
    start: u64,
    len: usize,
    cancel: &HttpCancel,
) -> Result<(Vec<u8>, Option<u64>)> {
    let end = start
        .checked_add(len.checked_sub(1).context("empty byte range")? as u64)
        .context("byte range overflow")?;
    let range = format!("bytes={start}-{end}");
    let url = validate_stream_url(url)?;
    let scope = NetworkScope::new(url.clone());
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut response = open_stream(
        Request {
            method: "GET",
            url,
            headers,
            body: None,
            range: Some(&range),
        },
        &scope,
        cancel,
        Some(deadline),
    )?;
    ensure_identity_headers(&response.headers)?;
    if response.status == 200 && start == 0 {
        return Ok((
            read_bounded(&mut response, len, true, cancel, deadline)?,
            None,
        ));
    }
    if response.status != 206 {
        bail!("range request returned HTTP {}", response.status);
    }
    let content_range = response
        .headers
        .get("content-range")
        .context("missing Content-Range")?;
    let (bounds, total) = content_range
        .strip_prefix("bytes ")
        .and_then(|v| v.split_once('/'))
        .context("invalid Content-Range")?;
    let (first, last) = bounds.split_once('-').context("invalid Content-Range")?;
    let (first, last, total) = (
        parse_decimal_u64(first).context("invalid Content-Range")?,
        parse_decimal_u64(last).context("invalid Content-Range")?,
        parse_decimal_u64(total).context("invalid Content-Range")?,
    );
    if first != start || last < first || last > end || last >= total {
        bail!("unexpected Content-Range");
    }
    let size = (last - first + 1) as usize;
    let data = read_bounded(&mut response, size, false, cancel, deadline)?;
    if data.len() != size {
        bail!("truncated byte range");
    }
    Ok((data, Some(total)))
}

#[cfg(test)]
mod tests {
    mod url_check;

    use super::{
        CONNECT_TIMEOUT, HttpCancel, IO_TIMEOUT, NetworkScope, Request, fetch_range, host_header,
        open_stream, origin_headers, read_bounded, validate_parsed_stream_url,
        validate_request_headers, validate_stream_url,
    };
    use anyhow::{Result, bail};
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Instant;
    use url::Url;

    #[test]
    fn host_header_brackets_ipv6_literals() {
        assert_eq!(
            host_header(&Url::parse("http://[::1]:9010/video").unwrap()),
            "[::1]"
        );
        assert_eq!(
            host_header(&Url::parse("https://media.example/video").unwrap()),
            "media.example"
        );
    }

    #[test]
    fn stream_urls_reject_literal_and_percent_encoded_controls_and_bidi() {
        for raw in [
            "https://example.com/clip\u{202e}.mp4",
            "https://example.com/clip%E2%80%AE.mp4",
            "https://example.com/clip%0a.mp4",
            "https://example.com/clip%ZZ.mp4",
            "https://example.com/clip%0.mp4",
        ] {
            assert!(
                validate_stream_url(raw).is_err(),
                "accepted forbidden URL: {raw:?}"
            );
        }

        let encoded = Url::parse("https://example.com/clip%E2%80%AE.mp4").unwrap();
        assert!(validate_parsed_stream_url(encoded).is_err());
    }

    #[test]
    fn request_headers_are_rejected_instead_of_rewritten() {
        let one = |name: &str, value: &str| BTreeMap::from([(name.to_owned(), value.to_owned())]);
        let clean = validate_request_headers(&one("Referer", "  https://a.example/\t")).unwrap();
        assert_eq!(clean["Referer"], "https://a.example/");
        assert_eq!(
            validate_request_headers(&one("X-Tab", "a\tb")).unwrap()["X-Tab"],
            "a\tb"
        );
        for (name, value) in [
            ("X-A\r\nHost", "evil.example"),
            ("X A", "v"),
            ("", "v"),
            ("Cookie", "SESSDATA=secret\r\nX-Injected: 1"),
            ("Cookie", "secret\0tail"),
            ("Cookie", "secret\u{7f}"),
            ("Cookie", "secret\u{0100}"),
            ("Host", "evil.example"),
            ("Transfer-Encoding", "chunked"),
            ("Proxy-Authorization", "Basic secret"),
            ("Upgrade", "websocket"),
        ] {
            let error = validate_request_headers(&one(name, value)).unwrap_err();
            assert!(!error.to_string().contains("secret"), "{error}");
        }
        let too_many: BTreeMap<String, String> = (0..129)
            .map(|i| (format!("X-Hdr-{i}"), "ok".to_owned()))
            .collect();
        assert!(validate_request_headers(&too_many).is_err());
        let url = validate_stream_url("https://user:pass@a.example/v.mp4").unwrap();
        let other_origin = validate_stream_url("https://b.example/sub.vtt").unwrap();
        assert!(origin_headers(&url, &one("Cookie", "a\nb")).is_err());
        assert!(
            super::open_stream_with_credentials(
                Request {
                    method: "GET",
                    url: other_origin.clone(),
                    headers: &one("Cookie", "secret\r\nEvil: 1"),
                    body: None,
                    range: None,
                },
                &url,
                &NetworkScope::new(other_origin),
                &HttpCancel::default(),
                None,
            )
            .is_err(),
            "cross-origin credential calls must still validate caller headers before connecting"
        );
        let with_basic = origin_headers(&url, &BTreeMap::new()).unwrap();
        assert!(with_basic["Authorization"].starts_with("Basic "));
    }

    fn test_fetch_head(
        url: &str,
        headers: &BTreeMap<String, String>,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        if max_bytes == 0 {
            validate_stream_url(url)?;
            return Ok(Vec::new());
        }
        let range = format!("bytes=0-{}", max_bytes - 1);
        let url = validate_stream_url(url)?;
        let scope = NetworkScope::new(url.clone());
        let deadline = Instant::now() + CONNECT_TIMEOUT + IO_TIMEOUT;
        let cancel = HttpCancel::default();
        let mut resp = open_stream(
            Request {
                method: "GET",
                url,
                headers,
                body: None,
                range: Some(&range),
            },
            &scope,
            &cancel,
            Some(deadline),
        )?;
        match resp.status {
            200 | 206 => read_bounded(&mut resp, max_bytes, true, &cancel, deadline),
            416 => Ok(Vec::new()),
            s => bail!("upstream HTTP status {s}"),
        }
    }

    fn bounded_response(method: &str, reply: &[u8], keep_open: bool) -> Result<Vec<u8>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = Url::parse(&format!("http://{}/latest.json", listener.local_addr()?))?;
        let cancel = HttpCancel::default();
        let deadline = Instant::now() + IO_TIMEOUT;
        thread::scope(|scope| {
            let server = scope.spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
                let mut reader = BufReader::new(&socket);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut request).unwrap(), 0);
                }
                socket.write_all(reply).unwrap();
                keep_open.then_some(socket)
            });
            let mut stream = open_stream(
                Request {
                    method,
                    url: url.clone(),
                    headers: &BTreeMap::new(),
                    body: None,
                    range: None,
                },
                &NetworkScope::new(url),
                &cancel,
                Some(deadline),
            )?;
            let _peer = server.join().unwrap();
            read_bounded(&mut stream, 8, false, &cancel, deadline)
        })
    }

    #[test]
    fn bounded_reader_finishes_framed_responses_without_transport_eof() {
        for reply in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nmanifest"[..],
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nmanifest\r\n0\r\n\r\n",
        ] {
            assert_eq!(bounded_response("GET", reply, true).unwrap(), b"manifest");
        }
    }

    #[test]
    fn bounded_reader_rejects_premature_eof_in_headers_and_body() {
        for reply in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n"[..],
            b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nshort",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nmanifest\r\n",
        ] {
            let error = bounded_response("GET", reply, false).unwrap_err();
            assert_eq!(
                error.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
        }
    }

    #[test]
    fn bounded_reader_rejects_oversized_fixed_and_streaming_bodies() {
        for reply in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n"[..],
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n9\r\nmanifest!\r\n0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\n\r\nmanifest!",
        ] {
            let error = bounded_response("GET", reply, true).unwrap_err();
            assert_eq!(error.to_string(), "HTTP body exceeds byte limit");
        }
    }

    #[test]
    fn bounded_reader_uses_message_framing_for_bodyless_responses() {
        for (method, reply) in [
            (
                "HEAD",
                &b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n"[..],
            ),
            (
                "GET",
                b"HTTP/1.1 304 Not Modified\r\nContent-Length: 12\r\n\r\n",
            ),
        ] {
            assert!(bounded_response(method, reply, true).unwrap().is_empty());
        }
    }

    fn read_range(reply: &'static [u8], start: u64, len: usize) -> Result<(Vec<u8>, Option<u64>)> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        let url = format!("http://{}/photo", listener.local_addr()?);
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut line = String::new();
            let mut reader = BufReader::new(&socket);
            while reader.read_line(&mut line).unwrap() > 0 && !line.ends_with("\r\n\r\n") {}
            assert!(line.contains(&format!(
                "Range: bytes={start}-{}\r\n",
                start + len as u64 - 1
            )));
            socket.write_all(reply).unwrap();
        });
        let result = fetch_range(&url, &BTreeMap::new(), start, len, &HttpCancel::default());
        server.join().unwrap();
        result
    }

    #[test]
    fn sparse_ranges_require_matching_offsets_size_and_identity_encoding() {
        assert_eq!(
            read_range(
                b"HTTP/1.1 206 OK\r\nContent-Range: bytes 4-5/6\r\nContent-Length: 2\r\n\r\nab",
                4,
                8
            )
            .unwrap(),
            (b"ab".to_vec(), Some(6))
        );
        assert_eq!(
            read_range(
                b"HTTP/1.1 206 OK\r\nContent-Range: bytes 4-5/10\r\nContent-Length: 2\r\n\r\nab",
                4,
                6
            )
            .unwrap(),
            (b"ab".to_vec(), Some(10))
        );
        assert_eq!(
            read_range(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd", 0, 2).unwrap(),
            (b"ab".to_vec(), None)
        );
        for invalid in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nab"[..],
            b"HTTP/1.1 206 OK\r\nContent-Range: bytes 3-4/6\r\n\r\nab",
            b"HTTP/1.1 206 OK\r\nContent-Range: bytes 4-5/6\r\n\r\na",
            b"HTTP/1.1 206 OK\r\nContent-Range: bytes 4-5/6\r\n\r\nabc",
            b"HTTP/1.1 206 OK\r\nContent-Range: bytes 4-5/6\r\nContent-Encoding: gzip\r\n\r\nab",
            b"HTTP/1.1 206 OK\r\nContent-Range: bytes 4-5/6\r\nContent-Length: +2\r\n\r\nab",
            b"HTTP/1.1 206 OK\r\nContent-Range: bytes +4-5/6\r\nContent-Length: 2\r\n\r\nab",
        ] {
            assert!(read_range(invalid, 4, 2).is_err());
        }
    }

    #[test]
    fn crlf_injection_is_rejected_before_connecting_and_head_bytes_are_bounded() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/photo.jpg", listener.local_addr().unwrap());
        for (name, value) in [
            ("Authorization", "Bearer secret\r\nX-Injected: evil"),
            ("X-Bad\r\nEvil: 1", "value"),
            ("X-Nul", "val\0ue-secret"),
        ] {
            let headers = BTreeMap::from([(name.to_owned(), value.to_owned())]);
            let error = test_fetch_head(&url, &headers, 64).unwrap_err().to_string();
            assert!(!error.contains("secret"), "{error}");
        }
        // Rejection happens before connecting, so nothing reached the listener.
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().map(|_| ()).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        listener.set_nonblocking(false).unwrap();

        let captured = Arc::new(Mutex::new(String::new()));
        let captured_srv = Arc::clone(&captured);
        let srv = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).unwrap();
            *captured_srv.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = vec![b'Z'; 1000];
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(head.as_bytes());
            let _ = sock.write_all(&body);
        });

        let headers = BTreeMap::from([("Authorization".into(), " Bearer good\t".into())]);
        let head = test_fetch_head(&url, &headers, 64).unwrap();
        assert_eq!(head.len(), 64);
        assert!(head.iter().all(|&b| b == b'Z'));
        srv.join().unwrap();

        let raw_req = captured.lock().unwrap().clone();
        assert!(
            raw_req.contains("\r\nAuthorization: Bearer good\r\n"),
            "valid headers are sent trimmed: {raw_req}"
        );
    }

    #[test]
    fn informational_headers_and_chunked_decoding_survive_same_origin_redirect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            let _ = first.read(&mut [0; 2048]).unwrap();
            first
                .write_all(b"HTTP/1.1 302 Found\r\nLocation: /audio\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
            let (mut final_response, _) = listener.accept().unwrap();
            let mut buf = [0; 2048];
            let n = final_response.read(&mut buf).unwrap();
            let forwarded = std::str::from_utf8(&buf[..n]).unwrap();
            assert!(forwarded.contains("Authorization: Bearer fixture\r\n"));
            assert!(forwarded.contains("Range: bytes=0-63\r\n"));
            final_response
                .write_all(
                    concat!(
                        "HTTP/1.1 103 Early Hints\r\nLink: </audio>; rel=preload\r\n\r\n",
                        "HTTP/1.1 100 Continue\r\n\r\n",
                        "HTTP/1.1 206 Partial Content\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                        "5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: done\r\n\r\n",
                    )
                    .as_bytes(),
                )
                .unwrap();
        });
        let headers = BTreeMap::from([("Authorization".into(), "Bearer fixture".into())]);
        assert_eq!(
            test_fetch_head(&format!("http://{addr}/start"), &headers, 64).unwrap(),
            b"hello world"
        );
        server.join().unwrap();
    }

    #[test]
    fn redirects_revalidate_schemes_and_private_hosts_before_connecting() {
        let second = TcpListener::bind("127.0.0.1:0").unwrap();
        let other_host = format!(
            "http://localhost:{}/other",
            second.local_addr().unwrap().port()
        );
        let other_port = format!("http://{}/other", second.local_addr().unwrap());
        second.set_nonblocking(true).unwrap();
        for location in ["ftp://localhost/unsupported", &other_host, &other_port] {
            let origin = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/media", origin.local_addr().unwrap());
            thread::scope(|scope| {
                scope.spawn(|| {
                    let (mut socket, _) = origin.accept().unwrap();
                    let _ = socket.read(&mut [0; 2048]);
                    write!(
                        socket,
                        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n"
                    )
                    .unwrap();
                });
                assert!(test_fetch_head(&url, &BTreeMap::new(), 32).is_err());
            });
            assert!(
                matches!(second.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
            );
        }
    }

    #[test]
    fn malformed_chunk_and_duplicate_content_length_headers_fail_closed() {
        for response in [
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ndata"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ndata\r\n0\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length: 3\r\n\r\ndata"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length: 4\r\n\r\ndata"[..],
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            thread::scope(|scope| {
                scope.spawn(move || {
                    let (mut socket, _) = listener.accept().unwrap();
                    let _ = socket.read(&mut [0; 2048]).unwrap();
                    socket.write_all(response).unwrap();
                });
                assert!(
                    test_fetch_head(&format!("http://{addr}/audio"), &BTreeMap::new(), 64).is_err()
                );
            });
        }
    }

    #[test]
    fn parse_response_head_preserves_distinct_set_cookies_and_chunked_accepts_bws() {
        let raw = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Set-Cookie: a=1; Expires=Wed, 21 Oct 2026 07:28:00 GMT; Path=/\r\n",
            "Set-Cookie: b=2; HttpOnly\r\n",
            "Content-Length: 0\r\n\r\n",
        );
        let head = super::parse_response_head(raw.as_bytes()).unwrap().unwrap();
        assert_eq!(head.status, 200);
        assert!(!head.headers.contains_key("set-cookie"));
        assert_eq!(
            head.set_cookies,
            vec![
                "a=1; Expires=Wed, 21 Oct 2026 07:28:00 GMT; Path=/",
                "b=2; HttpOnly",
            ]
        );

        let chunked = b"5 \t;ext=1\r\nhello\r\n6 \r\n world\r\n0 \r\n\r\n";
        let mut decoded = Vec::new();
        super::ChunkedReader::new(std::io::Cursor::new(chunked.as_slice()))
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, b"hello world");

        // Leading whitespace before chunk-size remains rejected.
        let mut bad = Vec::new();
        assert!(
            super::ChunkedReader::new(std::io::Cursor::new(&b" 5\r\nhello\r\n0\r\n\r\n"[..]))
                .read_to_end(&mut bad)
                .is_err()
        );
    }

    #[test]
    fn rejects_http10_transfer_encoding_te_plus_cl_smuggling_and_sanitizes_del_and_ows() {
        assert_eq!(
            super::sanitize_header_value(" \tval\x7fue\x00\x07\t "),
            "value"
        );
        assert_eq!(
            super::sanitize_header_value("\x7f  inner\ttab \x7f"),
            "inner\ttab"
        );
        // Non-ASCII UTF-8 whitespace (U+00A0 NBSP) is not HTTP OWS and must not be trimmed.
        assert_eq!(
            super::sanitize_header_value(" \u{00a0}v\u{00a0}\t"),
            "\u{00a0}v\u{00a0}"
        );

        for smuggled in [
            &b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n"[..],
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 2\r\n\r\n2\r\nok\r\n0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            b"HTTP/1.1 100 Continue\r\nTransfer-Encoding: chunked\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
            b"HTTP/1.0 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
        ] {
            assert!(super::parse_response_head(smuggled).is_err());
            assert!(bounded_response("GET", smuggled, false).is_err());
        }
    }

    #[test]
    fn incremental_header_cursor_scans_fragmented_64kib_headers_and_skips_1xx_linearly() {
        let mut wire = Vec::with_capacity(super::MAX_RESPONSE_HEADER_BYTES);
        wire.extend_from_slice(b"HTTP/1.1 103 Early Hints\r\nLink: </a.js>; rel=preload\r\n\r\n");
        wire.extend_from_slice(b"HTTP/1.1 100 Continue\r\n\r\n");
        wire.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n");
        // Pad close to 64 KiB across 60 headers so an O(N^2) byte-by-byte rescan would take
        // > 2e9 comparisons while incremental cursor scanning takes ~64K steps.
        for idx in 0..60 {
            let line = format!("X-Pad-{idx:02}: {}\r\n", "p".repeat(1030));
            wire.extend_from_slice(line.as_bytes());
        }
        wire.extend_from_slice(b"\r\n");
        assert!(wire.len() > 60 * 1024 && wire.len() <= super::MAX_RESPONSE_HEADER_BYTES);

        let mut cur = super::ResponseHeadCursor::default();
        // Feed 17-byte fragments (splitting `\r\n\r\n` boundaries repeatedly) and verify
        // `header_start` advances past both `1xx` responses as soon as they arrive.
        let mut pos = 0usize;
        let mut parsed = None;
        while pos < wire.len() {
            pos = (pos + 17).min(wire.len());
            if let Some(done) = super::parse_response_head_from(&wire[..pos], &mut cur).unwrap() {
                parsed = Some(done);
                break;
            }
        }
        let head = parsed.expect("complete 64 KiB fragmented response head");
        assert_eq!(head.status, 200);
        assert_eq!(head.header_end, wire.len());
        assert_eq!(cur.interim_count, 2);
        assert!(cur.header_start > 0, "1xx blocks must advance header_start");
        assert_eq!(head.headers["content-length"], "4");
    }
}
