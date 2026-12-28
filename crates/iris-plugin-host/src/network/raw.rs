//! Protocol-2 HTTP: exact header pairs, explicit redirect policy, streaming
//! uploads, and request authority retained through every body read.
mod response;

use super::{Origin, RequestGrant, TransportKind, normalize_url};
pub(crate) use crate::url_resolver::validate_headers;
use iris_api::v2::ErrorCode;
use iris_base::net::http_client::{
    HttpBody, HttpCancel, HttpClientError, HttpProxyMode, NetworkScope, SocketRegistration,
    Transport, connect_http_transport, http_request_target, is_tchar,
    proxy::{ProxyRouteKey, route_key_for_url},
};
use std::{
    io::{self, Read, Write},
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;

pub(crate) type Headers = Vec<(String, String)>;
pub(crate) trait Cookies: Send + Sync {
    fn header(&self, url: &Url) -> Option<String>;
    fn receive(&self, url: &Url, headers: &Headers) -> Result<(), ErrorCode>;
}

#[derive(Clone)]
pub(crate) struct RawRequest {
    pub method: String,
    pub url: Url,
    pub headers: Headers,
    pub follow_redirects: bool,
    pub timeout: Duration,
    pub cookies: Option<Arc<dyn Cookies>>,
}

pub(super) struct PoolMeta {
    pub(super) url: Url,
    pub(super) proxy: ProxyRouteKey,
    pub(super) peer_addr: Option<SocketAddr>,
}

struct Connection {
    transport: Transport,
    registration: SocketRegistration,
    grant: Arc<RequestGrant>,
    cancel: HttpCancel,
    reused: bool,
    pool_meta: Option<PoolMeta>,
}
pub(crate) struct Upload {
    connection: Connection,
    request: RawRequest,
    deadline: Instant,
}
pub(crate) struct Response {
    pub status: u16,
    pub url: Url,
    pub headers: Headers,
    body: ResponseBody,
    grant: Arc<RequestGrant>,
    cancel: HttpCancel,
    _registration: Option<SocketRegistration>,
    keep_alive: Option<PoolMeta>,
}
enum ResponseBody {
    Network(HttpBody),
    Video(super::video::VideoSlice),
}
impl Response {
    pub(crate) fn is_preloaded(&self) -> bool {
        matches!(self.body, ResponseBody::Video(_))
    }
    fn maybe_recycle(&mut self) {
        let ResponseBody::Network(body) = &mut self.body else {
            return;
        };
        if !body.is_eof() {
            return;
        }
        let Some(meta) = self.keep_alive.take() else {
            return;
        };
        if self.grant.check_live().is_err() || self.cancel.is_cancelled() {
            return;
        }
        let Some(transport) = body.try_into_reusable_transport() else {
            return;
        };
        // Detach from this completed request's cancel token before pooling so
        // dropping/cancelling the request handle does not shut down the socket.
        self._registration = None;
        self.grant
            .return_pooled(&meta.url, meta.proxy, transport, meta.peer_addr);
    }
}
pub(crate) enum RawState {
    Upload(Upload),
    Response(Response),
    Closed,
}

pub(super) enum ReceiveError {
    StalePooled,
    Error(ErrorCode),
}

fn is_idempotent(method: &str) -> bool {
    matches!(method, "GET" | "HEAD")
}

/// A validated, bodyless, non-streaming request. Only the isolated
/// preview reader may wait on an incomplete prefix, always on an I/O worker.
pub(super) fn cached_video(
    request: &RawRequest,
    grant: &Arc<RequestGrant>,
    cancel: &HttpCancel,
) -> Result<Option<RawState>, ErrorCode> {
    if request.method == "GET"
        && let Some(videos) = grant.videos()
        && let Some((slice, headers)) = videos.lookup(request)
    {
        grant.check_live()?;
        if cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        return Ok(Some(RawState::Response(Response {
            status: 206,
            url: request.url.clone(),
            headers,
            body: ResponseBody::Video(slice),
            grant: grant.clone(),
            cancel: cancel.clone(),
            _registration: None,
            keep_alive: None,
        })));
    }
    Ok(None)
}

pub(crate) fn open(
    request: RawRequest,
    body: Option<&[u8]>,
    streaming: bool,
    grant: Arc<RequestGrant>,
    cancel: HttpCancel,
) -> Result<RawState, ErrorCode> {
    validate_headers(&request.headers)?;
    if request.method.is_empty()
        || request.method.len() > 32
        || !request.method.bytes().all(is_tchar)
        || (streaming && body.is_some())
    {
        log::warn!("raw http invalid argument: reason=invalid_request_method_or_body");
        return Err(ErrorCode::InvalidArgument);
    }
    let deadline = Instant::now() + request.timeout.min(Duration::from_secs(60));
    if streaming {
        let connection = begin(&request, None, true, false, grant, cancel, deadline)
            .map_err(|(code, _)| code)?;
        Ok(RawState::Upload(Upload {
            connection,
            request,
            deadline,
        }))
    } else {
        if body.is_none()
            && let Some(state) = cached_video(&request, &grant, &cancel)?
        {
            return Ok(state);
        }
        follow(request, body, grant, cancel, deadline).map(RawState::Response)
    }
}

fn begin(
    request: &RawRequest,
    body: Option<&[u8]>,
    streaming: bool,
    allow_pool: bool,
    grant: Arc<RequestGrant>,
    cancel: HttpCancel,
    deadline: Instant,
) -> Result<Connection, (ErrorCode, bool)> {
    if grant.preload_only() {
        return Err((ErrorCode::Unsupported, false));
    }
    grant.check_live().map_err(|e| (e, false))?;
    grant
        .check_credentials(&request.url, &request.headers)
        .map_err(|e| (e, false))?;
    if cancel.is_cancelled() {
        return Err((ErrorCode::Cancelled, false));
    }
    let lookup_proxy_key = route_key_for_url(&request.url, grant.bypass_proxy(&request.url));
    let mut reused = false;
    let (mut transport, registration, proxy_mode) = if allow_pool
        && !streaming
        && let Some(pooled) = grant
            .checkout_pooled(&request.url, &lookup_proxy_key)
            .map_err(|e| (e, false))?
    {
        grant
            .cancel()
            .link(&cancel)
            .map_err(|_| (ErrorCode::Cancelled, false))?;
        let reg = cancel
            .register(pooled.tcp_stream())
            .map_err(|_| (ErrorCode::Cancelled, false))?;
        reused = true;
        let mode = if lookup_proxy_key.is_direct() {
            HttpProxyMode::Direct
        } else {
            HttpProxyMode::Tunnel {
                route: lookup_proxy_key,
            }
        };
        (pooled, reg, mode)
    } else {
        let scope = NetworkScope::authorized(request.url.clone(), grant.clone())
            .map_err(|_| (ErrorCode::Denied, false))?;
        connect_http_transport(
            &request.url,
            &scope,
            &cancel,
            Some(deadline.min(Instant::now() + Duration::from_secs(30))),
        )
        .map_err(|error| (transport_error(error, &grant, &cancel), false))?
    };
    transport
        .set_body_deadline(Some(deadline))
        .map_err(|e| (io_error(e, &grant, &cancel), reused))?;
    let pool_meta = if streaming {
        None
    } else {
        match &proxy_mode {
            HttpProxyMode::Direct => transport.peer_addr().ok().map(|peer_addr| PoolMeta {
                url: request.url.clone(),
                proxy: ProxyRouteKey::direct(),
                peer_addr: Some(peer_addr),
            }),
            HttpProxyMode::Tunnel { route } => Some(PoolMeta {
                url: request.url.clone(),
                proxy: route.clone(),
                peer_addr: None,
            }),
            HttpProxyMode::ForwardProxy { .. } => None,
        }
    };
    let origin = Origin::of(&request.url).map_err(|e| (e, reused))?;
    let host = if origin.host.contains(':') {
        format!("[{}]", origin.host)
    } else {
        origin.host
    };
    let target = http_request_target(&request.url, &proxy_mode);
    let default_port = matches!(
        (origin.scheme.as_str(), origin.port),
        ("http", 80) | ("https", 443)
    );
    let host_header = if default_port {
        host
    } else {
        format!("{host}:{}", origin.port)
    };
    let connection_hdr = if pool_meta.is_some() {
        "keep-alive"
    } else {
        "close"
    };
    let mut wire = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: {}\r\n",
        request.method, target, host_header, connection_hdr
    );
    if let HttpProxyMode::ForwardProxy { proxy_auth } = &proxy_mode {
        wire.push_str("Proxy-Connection: close\r\n");
        if let Some(auth) = proxy_auth {
            wire.push_str("Proxy-Authorization: ");
            wire.push_str(auth);
            wire.push_str("\r\n");
        }
    }
    if !request
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("accept-encoding"))
    {
        wire.push_str("Accept-Encoding: identity\r\n");
    }
    for (name, value) in &request.headers {
        wire.push_str(name);
        wire.push_str(": ");
        wire.push_str(value);
        wire.push_str("\r\n");
    }
    if !request
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("cookie"))
        && let Some(cookie) = request
            .cookies
            .as_ref()
            .and_then(|jar| jar.header(&request.url))
    {
        grant
            .check_credentials(&request.url, &[("cookie".into(), cookie.clone())])
            .map_err(|e| (e, false))?;
        wire.push_str("Cookie: ");
        wire.push_str(&cookie);
        wire.push_str("\r\n");
    }
    if streaming {
        wire.push_str("Transfer-Encoding: chunked\r\n");
    } else if let Some(body) = body {
        wire.push_str(&format!("Content-Length: {}\r\n", body.len()));
    } else if !matches!(request.method.as_str(), "GET" | "HEAD") {
        wire.push_str("Content-Length: 0\r\n");
    }
    wire.push_str("\r\n");
    if wire.len() > 80 * 1024 {
        return Err((ErrorCode::QuotaExceeded, false));
    }
    let wire = crate::url_resolver::http_wire_bytes(&wire);
    transport
        .write_all(&wire)
        .map_err(|e| (io_error(e, &grant, &cancel), reused))?;
    if let Some(body) = body {
        transport
            .write_all(body)
            .map_err(|e| (io_error(e, &grant, &cancel), reused))?;
    }
    transport
        .flush()
        .map_err(|e| (io_error(e, &grant, &cancel), reused))?;
    Ok(Connection {
        transport,
        registration,
        grant,
        cancel,
        reused,
        pool_meta,
    })
}

fn follow(
    mut request: RawRequest,
    mut body: Option<&[u8]>,
    grant: Arc<RequestGrant>,
    cancel: HttpCancel,
    deadline: Instant,
) -> Result<Response, ErrorCode> {
    let mut seen = std::collections::BTreeSet::new();
    for hop in 0..=10 {
        if !seen.insert((request.method.clone(), request.url.as_str().to_owned())) {
            log::warn!("raw http invalid argument: reason=redirect_loop hop={hop}");
            return Err(ErrorCode::InvalidArgument);
        }
        // Only idempotent methods (`GET` / `HEAD`) may check out a pooled keep-alive socket:
        // a half-closed idle peer socket cannot be safely retried for non-idempotent requests
        // such as `POST`, and would otherwise surface spurious `IoError` failures.
        let mut allow_pool = is_idempotent(&request.method);
        let response = loop {
            let connection = match begin(
                &request,
                body,
                false,
                allow_pool,
                grant.clone(),
                cancel.clone(),
                deadline,
            ) {
                Ok(conn) => conn,
                Err((ErrorCode::IoError, true)) if allow_pool && is_idempotent(&request.method) => {
                    allow_pool = false;
                    continue;
                }
                Err((code, _)) => return Err(code),
            };
            match response::receive(connection, &request, deadline) {
                Ok(resp) => break resp,
                Err(ReceiveError::StalePooled) if allow_pool && is_idempotent(&request.method) => {
                    allow_pool = false;
                    continue;
                }
                Err(ReceiveError::StalePooled) => return Err(ErrorCode::IoError),
                Err(ReceiveError::Error(code)) => return Err(code),
            }
        };
        if !request.follow_redirects || !matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            return Ok(response);
        }
        let Some(location) = unique_strict_header(&response.headers, "location")? else {
            return Ok(response);
        };
        if hop == 10 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let next = request.url.join(location).map_err(|_| {
            log::warn!(
                "raw http invalid argument: reason=invalid_redirect_location status={}",
                response.status
            );
            ErrorCode::InvalidArgument
        })?;
        let next = normalize_url(next.as_str(), TransportKind::Http)?;
        let change = Origin::of(&request.url)? != Origin::of(&next)?;
        let rewrite_to_get = response.status == 303 && request.method != "HEAD"
            || matches!(response.status, 301 | 302) && request.method == "POST";
        let next_body = if rewrite_to_get { None } else { body };
        if change && next_body.is_some_and(|b| !b.is_empty()) {
            return Err(ErrorCode::Denied);
        }
        let allow_public_cross_origin =
            matches!(request.method.as_str(), "GET" | "HEAD") || response.status == 303;
        grant.check_redirect(&request.url, &next, allow_public_cross_origin)?;
        if rewrite_to_get {
            request.method = "GET".into();
            body = None;
            request
                .headers
                .retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
        }
        if change {
            request.cookies = None;
            let mut kept = Vec::with_capacity(request.headers.len());
            for (name, value) in std::mem::take(&mut request.headers) {
                let lower = name.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "accept" | "accept-encoding" | "user-agent" | "range"
                ) {
                    kept.push((name, value));
                } else if lower == "referer"
                    && let Some(origin) = cross_origin_referer(&value, &next)
                {
                    kept.push((name, origin));
                }
            }
            request.headers = kept;
        }
        request.url = next;
    }
    log::warn!("raw http invalid argument: reason=redirect_exhausted");
    Err(ErrorCode::InvalidArgument)
}

impl RawState {
    /// A streaming selection may be framed by ordinary guest-written multipart
    /// headers and trailers. The handle, route and method cannot change between
    /// the destination check and the final chunk (caller holds its state lock).
    pub(super) fn write_selection(
        &mut self,
        approved: &Url,
        data: &[u8],
        finish: bool,
    ) -> Result<(), ErrorCode> {
        let Self::Upload(upload) = self else {
            return Err(ErrorCode::BadState);
        };
        let request = &upload.request;
        if request.follow_redirects
            || &request.url != approved
            || !matches!(request.method.as_str(), "POST" | "PUT" | "PATCH")
        {
            return Err(ErrorCode::Denied);
        }
        if data.is_empty() {
            return self.write(data, finish);
        }
        let mut chunks = data.chunks(iris_api::v2::CHUNK_LIMIT).peekable();
        while let Some(chunk) = chunks.next() {
            // write() checks the network grant, cancellation and deadline
            // each time, and never retries a streaming body on a 30x.
            self.write(chunk, finish && chunks.peek().is_none())?;
        }
        Ok(())
    }

    pub(crate) fn write(&mut self, bytes: &[u8], finish: bool) -> Result<(), ErrorCode> {
        let Self::Upload(upload) = self else {
            return Err(ErrorCode::BadState);
        };
        upload.connection.grant.check_live()?;
        crate::check_cancelled(&upload.connection.cancel)?;
        if Instant::now() >= upload.deadline {
            return Err(ErrorCode::Timeout);
        }
        let conn = &mut upload.connection;
        if !bytes.is_empty() {
            write!(conn.transport, "{:x}\r\n", bytes.len())
                .and_then(|()| conn.transport.write_all(bytes))
                .and_then(|()| conn.transport.write_all(b"\r\n"))
                .map_err(|e| io_error(e, &conn.grant, &conn.cancel))?;
        } else if !finish {
            log::warn!("raw http invalid argument: reason=empty_non_final_write");
            return Err(ErrorCode::InvalidArgument);
        }
        if finish {
            conn.transport
                .write_all(b"0\r\n\r\n")
                .map_err(|e| io_error(e, &conn.grant, &conn.cancel))?;
        }
        conn.transport
            .flush()
            .map_err(|e| io_error(e, &conn.grant, &conn.cancel))?;
        if finish {
            let Self::Upload(upload) = std::mem::replace(self, Self::Closed) else {
                return Err(ErrorCode::BadState);
            };
            // Shutting down an active socket may return EOF rather than an
            // error from read(). Recheck authority before delivering either
            // the response or a transport error to the guest.
            let grant = upload.connection.grant.clone();
            let cancel = upload.connection.cancel.clone();
            let received = response::receive(upload.connection, &upload.request, upload.deadline);
            grant.check_live()?;
            crate::check_cancelled(&cancel)?;
            let response = received.map_err(|e| match e {
                ReceiveError::StalePooled => ErrorCode::IoError,
                ReceiveError::Error(code) => code,
            })?;
            if upload.request.follow_redirects
                && matches!(response.status, 301 | 302 | 303 | 307 | 308)
            {
                return Err(ErrorCode::Unsupported);
            }
            *self = Self::Response(response);
        }
        Ok(())
    }

    pub(crate) fn read(&mut self, out: &mut [u8], deadline: Instant) -> Result<usize, ErrorCode> {
        let Self::Response(response) = self else {
            return Err(ErrorCode::BadState);
        };
        response.grant.check_live()?;
        crate::check_cancelled(&response.cancel)?;
        let n = match &mut response.body {
            ResponseBody::Network(body) => {
                body.set_body_deadline(Some(deadline))
                    .map_err(|e| io_error(e, &response.grant, &response.cancel))?;
                body.read(out)
                    .map_err(|e| io_error(e, &response.grant, &response.cancel))?
            }
            ResponseBody::Video(slice) => {
                if Instant::now() >= deadline {
                    return Err(ErrorCode::Timeout);
                }
                slice.read(out)
            }
        };
        response.grant.check_live()?;
        crate::check_cancelled(&response.cancel)?;
        response.maybe_recycle();
        Ok(n)
    }
}

fn cross_origin_referer(value: &str, next: &Url) -> Option<String> {
    let parsed = Url::parse(value.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || (parsed.scheme() == "https" && next.scheme() != "https")
    {
        return None;
    }
    let host = match parsed.host() {
        Some(url::Host::Ipv6(addr)) => format!("[{addr}]"),
        Some(_) => parsed.host_str()?.to_owned(),
        None => return None,
    };
    Some(match parsed.port() {
        Some(port) => format!("{}://{host}:{port}/", parsed.scheme()),
        None => format!("{}://{host}/", parsed.scheme()),
    })
}

/// Trims leading and trailing HTTP optional whitespace (`SP` / `HTAB`, RFC 9110 §5.6.3).
pub(crate) fn trim_http_ows(value: &str) -> &str {
    value.trim_matches([' ', '\t'])
}

fn static_header_tag(name: &str) -> &'static str {
    if name.eq_ignore_ascii_case("content-length") {
        "content-length"
    } else if name.eq_ignore_ascii_case("transfer-encoding") {
        "transfer-encoding"
    } else if name.eq_ignore_ascii_case("location") {
        "location"
    } else if name.eq_ignore_ascii_case("etag") {
        "etag"
    } else if name.eq_ignore_ascii_case("content-range") {
        "content-range"
    } else if name.eq_ignore_ascii_case("content-encoding") {
        "content-encoding"
    } else {
        "other"
    }
}

/// Returns the single HTTP OWS-trimmed value for a header that MUST NOT appear
/// more than once (such as `Transfer-Encoding` or `Location`).
pub(super) fn unique_strict_header<'a>(
    headers: &'a [(String, String)],
    name: &str,
) -> Result<Option<&'a str>, ErrorCode> {
    let mut values = headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| trim_http_ows(value));
    let first = values.next();
    if values.next().is_some() {
        log::warn!(
            "raw http invalid argument: reason=duplicate_strict_header header={}",
            static_header_tag(name)
        );
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(first)
}

/// Returns the single HTTP OWS-trimmed value for `name`.
///
/// Per RFC 9110 §5.3 / RFC 9112 §6.3, multiple occurrences with byte-identical
/// values after HTTP OWS (`SP` / `HTAB`) trimming are unambiguous and collapse
/// to that value. Conflicting duplicate values remain strictly rejected with
/// `ErrorCode::InvalidArgument`.
pub(crate) fn unique_header<'a>(
    headers: &'a [(String, String)],
    name: &str,
) -> Result<Option<&'a str>, ErrorCode> {
    let mut values = headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| trim_http_ows(value));
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.any(|other| other != first) {
        log::warn!(
            "raw http invalid argument: reason=duplicate_header_mismatch header={}",
            static_header_tag(name)
        );
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(Some(first))
}

/// Parses `Content-Length` header(s) per RFC 9112 §6.3, returning
/// `(length, had_duplicate)` where `had_duplicate` is `true` whenever more than
/// one header line or comma-separated token was present.
///
/// Multiple values (separate headers or a comma-separated list) are accepted
/// ONLY when every OWS-trimmed token is a valid ASCII decimal `u64` and all
/// tokens are byte-identical (e.g. `1024` + `1024`, or `1024, 1024`).
/// Conflicting values, leading-zero mismatches (`042` vs `42`), empty elements,
/// signs, or non-digits remain strictly rejected.
pub(super) fn parse_content_length_headers(
    headers: &[(String, String)],
) -> Result<(Option<u64>, bool), ErrorCode> {
    let mut first_token: Option<&str> = None;
    let mut parsed: Option<u64> = None;
    let mut count: usize = 0;
    for (key, value) in headers {
        if !key.eq_ignore_ascii_case("content-length") {
            continue;
        }
        for raw_tok in value.split(',') {
            let tok = trim_http_ows(raw_tok);
            let Some(n) = iris_base::net::http_client::parse_decimal_u64(tok) else {
                log::warn!("raw http invalid argument: reason=invalid_content_length");
                return Err(ErrorCode::InvalidArgument);
            };
            match first_token {
                None => {
                    first_token = Some(tok);
                    parsed = Some(n);
                }
                Some(prev) if prev != tok => {
                    log::warn!(
                        "raw http invalid argument: reason=duplicate_header_mismatch header=content-length"
                    );
                    return Err(ErrorCode::InvalidArgument);
                }
                Some(_) => {}
            }
            count = count.saturating_add(1);
        }
    }
    Ok((parsed, count > 1))
}

pub(crate) fn content_range(value: &str) -> Result<(u64, u64, Option<u64>), ErrorCode> {
    let decimal =
        |n: &str| iris_base::net::range::parse_decimal_u64(n).map_err(|_| ErrorCode::RangeInvalid);
    let value = trim_http_ows(value);
    let (range, total) = value
        .strip_prefix("bytes ")
        .and_then(|v| v.split_once('/'))
        .ok_or(ErrorCode::RangeInvalid)?;
    let (start, end) = range.split_once('-').ok_or(ErrorCode::RangeInvalid)?;
    let start = decimal(start)?;
    let end = decimal(end)?;
    let total = if total == "*" {
        None
    } else {
        Some(decimal(total)?)
    };
    if total.is_some_and(|n| end >= n) {
        return Err(ErrorCode::RangeInvalid);
    }
    Ok((
        start,
        end.checked_sub(start)
            .and_then(|n| n.checked_add(1))
            .ok_or(ErrorCode::RangeInvalid)?,
        total,
    ))
}

pub(crate) fn content_length(headers: &[(String, String)]) -> Result<Option<u64>, ErrorCode> {
    parse_content_length_headers(headers).map(|(len, _)| len)
}
fn io_error(error: io::Error, grant: &RequestGrant, cancel: &HttpCancel) -> ErrorCode {
    if let Err(error) = grant.check_live() {
        return error;
    }
    if cancel.is_cancelled() {
        ErrorCode::Cancelled
    } else if matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        ErrorCode::Timeout
    } else {
        ErrorCode::IoError
    }
}
pub(crate) fn transport_error(
    error: anyhow::Error,
    grant: &RequestGrant,
    cancel: &HttpCancel,
) -> ErrorCode {
    if let Some(code) = error.downcast_ref::<ErrorCode>() {
        return *code;
    }
    if let Some(http_err) = error.downcast_ref::<HttpClientError>() {
        return match http_err {
            HttpClientError::Cancelled => ErrorCode::Cancelled,
            HttpClientError::Timeout => ErrorCode::Timeout,
            HttpClientError::Denied => ErrorCode::Denied,
        };
    }
    if let Err(error) = grant.check_live() {
        return error;
    }
    if cancel.is_cancelled() {
        return ErrorCode::Cancelled;
    }
    if let Some(io) = error.downcast_ref::<io::Error>()
        && matches!(
            io.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        )
    {
        return ErrorCode::Timeout;
    }
    ErrorCode::IoError
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_origin_referer_is_strict_origin_and_never_downgrades() {
        let https_cdn = Url::parse("https://upos-hz-mirrorakam.akamaized.net/video.m4s").unwrap();
        let http_cdn = Url::parse("http://cdn.example/video.m4s").unwrap();
        assert_eq!(
            cross_origin_referer(
                "https://www.bilibili.com/video/BV1?token=secret",
                &https_cdn
            )
            .as_deref(),
            Some("https://www.bilibili.com/")
        );
        assert_eq!(
            cross_origin_referer("https://site.example:8443/private/path", &https_cdn).as_deref(),
            Some("https://site.example:8443/")
        );
        assert_eq!(
            cross_origin_referer("https://www.bilibili.com/", &http_cdn),
            None
        );
        assert_eq!(
            cross_origin_referer("https://user:pass@www.bilibili.com/", &https_cdn),
            None
        );
        assert_eq!(
            cross_origin_referer("http://site.example/path?a=1", &http_cdn).as_deref(),
            Some("http://site.example/")
        );
        assert_eq!(
            cross_origin_referer("https://[2001:db8::1]/private", &https_cdn).as_deref(),
            Some("https://[2001:db8::1]/")
        );
    }

    #[test]
    fn raw_open_restores_full_control_deadline_after_30s_connect_cap() {
        use crate::ledger::Ledger;
        use crate::network::NetworkGrant;
        use iris_api::v2::{Capability, NetworkDeclaration};
        use std::collections::BTreeSet;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url_str = format!("http://{}/upload", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (_sock, _) = listener.accept().unwrap();
        });

        let ledger = Ledger::default();
        let grant = NetworkGrant::new(
            "raw-deadline-test".into(),
            BTreeSet::from([Capability::NetHttp]),
            NetworkDeclaration::default(),
            &ledger,
        )
        .unwrap();
        let origin = grant
            .confirm_origin(
                &url_str,
                TransportKind::Http,
                &["127.0.0.1".parse().unwrap()],
            )
            .unwrap();
        let req_grant = grant
            .request(&url_str, TransportKind::Http, Some(origin))
            .unwrap();
        let state = open(
            RawRequest {
                method: "POST".into(),
                url: Url::parse(&url_str).unwrap(),
                headers: Vec::new(),
                follow_redirects: false,
                timeout: Duration::from_secs(60),
                cookies: None,
            },
            None,
            true,
            req_grant,
            HttpCancel::default(),
        )
        .unwrap();
        let RawState::Upload(upload) = state else {
            panic!("expected Upload state");
        };
        let Transport::Plain(timed) = &upload.connection.transport else {
            panic!("expected Plain transport");
        };
        assert!(
            timed.deadline().unwrap() >= Instant::now() + Duration::from_secs(45),
            "transport deadline must reflect full 60s request budget rather than 30s connect cap"
        );
        server.join().unwrap();
    }

    #[test]
    fn unique_header_and_content_length_follow_rfc9112_without_weakening_conflict_checks() {
        let hdrs = |pairs: &[(&str, &str)]| -> Headers {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };

        // OWS trimming and byte-identical duplicates succeed for ETag, Content-Range, Content-Encoding.
        assert_eq!(
            unique_header(
                &hdrs(&[("etag", " \"abc\"\t"), ("ETag", "\"abc\"")]),
                "etag"
            ),
            Ok(Some("\"abc\""))
        );
        assert_eq!(
            unique_header(
                &hdrs(&[
                    ("content-range", " bytes 0-9/10 "),
                    ("Content-Range", "\tbytes 0-9/10")
                ]),
                "content-range"
            ),
            Ok(Some("bytes 0-9/10"))
        );
        assert_eq!(
            unique_header(
                &hdrs(&[
                    ("content-encoding", "identity "),
                    ("content-encoding", " identity")
                ]),
                "content-encoding"
            ),
            Ok(Some("identity"))
        );
        // Conflicting duplicates remain strictly rejected.
        assert_eq!(
            unique_header(&hdrs(&[("etag", "\"a\""), ("etag", "\"b\"")]), "etag"),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            unique_header(
                &hdrs(&[
                    ("content-range", "bytes 0-9/10"),
                    ("content-range", "bytes 0-8/10")
                ]),
                "content-range"
            ),
            Err(ErrorCode::InvalidArgument)
        );

        // Strict headers reject EVEN byte-identical duplicates.
        assert_eq!(
            unique_strict_header(
                &hdrs(&[("transfer-encoding", " chunked\t")]),
                "transfer-encoding"
            ),
            Ok(Some("chunked"))
        );
        assert_eq!(
            unique_strict_header(
                &hdrs(&[
                    ("transfer-encoding", "chunked"),
                    ("transfer-encoding", "chunked")
                ]),
                "transfer-encoding"
            ),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            unique_strict_header(&hdrs(&[("location", "/a"), ("location", "/a")]), "location"),
            Err(ErrorCode::InvalidArgument)
        );

        // Content-Length: single with OWS, identical duplicates, and identical comma list succeed.
        assert_eq!(
            parse_content_length_headers(&hdrs(&[("content-length", " 1024\t")])),
            Ok((Some(1024), false))
        );
        assert_eq!(
            parse_content_length_headers(&hdrs(&[
                ("content-length", "1024"),
                ("content-length", " 1024 ")
            ])),
            Ok((Some(1024), true))
        );
        assert_eq!(
            parse_content_length_headers(&hdrs(&[("content-length", "1024, 1024")])),
            Ok((Some(1024), true))
        );
        assert_eq!(parse_content_length_headers(&hdrs(&[])), Ok((None, false)));

        // Content-Length: conflicts, leading-zero mismatches, empty items, signs, non-OWS reject.
        for bad in [
            hdrs(&[("content-length", "10"), ("content-length", "20")]),
            hdrs(&[("content-length", "10, 20")]),
            hdrs(&[("content-length", "010"), ("content-length", "10")]),
            hdrs(&[("content-length", "010, 10")]),
            hdrs(&[("content-length", "10, ")]),
            hdrs(&[("content-length", "")]),
            hdrs(&[("content-length", "+10")]),
            hdrs(&[("content-length", "-1")]),
            hdrs(&[("content-length", "18446744073709551616")]),
            hdrs(&[("content-length", "\x0b10")]),
        ] {
            assert_eq!(
                parse_content_length_headers(&bad),
                Err(ErrorCode::InvalidArgument),
                "expected InvalidArgument for {bad:?}"
            );
        }
    }
}
