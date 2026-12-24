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
    body: HttpBody,
    grant: Arc<RequestGrant>,
    cancel: HttpCancel,
    _registration: Option<SocketRegistration>,
    keep_alive: Option<PoolMeta>,
}
impl Response {
    fn maybe_recycle(&mut self) {
        if !self.body.is_eof() {
            return;
        }
        let Some(meta) = self.keep_alive.take() else {
            return;
        };
        if self.grant.check_live().is_err() || self.cancel.is_cancelled() {
            return;
        }
        let Some(transport) = self.body.try_into_reusable_transport() else {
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
    let wire: Vec<u8> = wire.chars().map(|c| c as u8).collect();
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
        let Some(location) = unique_header(&response.headers, "location")? else {
            return Ok(response);
        };
        if hop == 10 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let next = request
            .url
            .join(location)
            .map_err(|_| ErrorCode::InvalidArgument)?;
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
        if upload.connection.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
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
            if cancel.is_cancelled() {
                return Err(ErrorCode::Cancelled);
            }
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
        if response.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        response
            .body
            .set_body_deadline(Some(deadline))
            .map_err(|e| io_error(e, &response.grant, &response.cancel))?;
        let n = response
            .body
            .read(out)
            .map_err(|e| io_error(e, &response.grant, &response.cancel))?;
        response.grant.check_live()?;
        if response.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if response.body.is_eof() {
            response.maybe_recycle();
        }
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

fn unique_header<'a>(headers: &'a Headers, name: &str) -> Result<Option<&'a str>, ErrorCode> {
    let mut values = headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name));
    let first = values.next().map(|(_, value)| value.as_str());
    if values.next().is_some() {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(first)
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
}
