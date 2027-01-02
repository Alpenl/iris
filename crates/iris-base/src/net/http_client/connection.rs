//! Resolution, connection setup and cancellation shared by VFS and authenticated playback.
mod dns;
pub mod proxy;

use std::any::Any;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use mio::{Events, Interest, Poll, Token, Waker};
use percent_encoding::percent_decode_str;
use rustls_pki_types::ServerName;
use url::{Host, Url};

pub use crate::rt::SocketRegistration;
use crate::rt::{CancelToken, Deadline, WaitError};
use crate::text::has_control_or_bidi;
pub type HttpCancel = CancelToken;

use super::address::{
    AddressKind, address_kind, is_public_or_tun_domain_ip, is_tun_or_nat64_domain_ip,
};
use super::{CONNECT_TIMEOUT, HttpPhase, IO_TIMEOUT};
use dns::resolve_system;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpClientError {
    Cancelled,
    Timeout,
    Denied,
}

impl std::fmt::Display for HttpClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "HTTP request cancelled",
            Self::Timeout => "HTTP request deadline exceeded",
            Self::Denied => "HTTP destination denied",
        })
    }
}

impl std::error::Error for HttpClientError {}

/// Optional per-connection authorization hook implemented by higher layers (e.g. plugin grants).
pub trait ConnectionPolicy: Send + Sync {
    fn check_url(&self, url: &Url) -> Result<()>;
    fn check_address(&self, url: &Url, addr: SocketAddr) -> Result<()>;
    fn cancel(&self) -> &HttpCancel;
    fn reserve_dns(&self) -> Result<Box<dyn Any + Send + Sync>>;
    fn bypass_proxy(&self, _url: &Url) -> bool {
        false
    }
}

type UrlCheck = dyn Fn(&Url) -> Result<()> + Send + Sync;

/// Private destinations are limited to the selected host's original addresses.
/// Public origins never acquire permission for a private destination via redirect or DNS.
pub struct NetworkScope {
    pub(super) source: Url,
    private_peers: OnceLock<Vec<IpAddr>>,
    policy: Option<Arc<dyn ConnectionPolicy>>,
    url_check: Option<Arc<UrlCheck>>,
}

impl NetworkScope {
    pub fn new(source: Url) -> Self {
        Self {
            source,
            private_peers: OnceLock::new(),
            policy: None,
            url_check: None,
        }
    }

    /// Adds a URL check before each connection without changing transport policy.
    pub fn with_url_check(
        mut self,
        check: impl Fn(&Url) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.url_check = Some(Arc::new(check));
        self
    }

    pub fn source(&self) -> &Url {
        &self.source
    }

    pub fn authorized(source: Url, policy: Arc<dyn ConnectionPolicy>) -> Result<Self> {
        policy.check_url(&source)?;
        Ok(Self {
            policy: Some(policy),
            ..Self::new(source)
        })
    }

    fn permits(&self, url: &Url, addr: SocketAddr) -> bool {
        if let Some(policy) = &self.policy {
            return policy.check_address(url, addr).is_ok();
        }
        let ip = addr.ip().to_canonical();
        if matches!(url.host(), Some(Host::Domain(_))) && is_tun_or_nat64_domain_ip(ip) {
            return true;
        }
        match address_kind(ip) {
            AddressKind::Forbidden => false,
            AddressKind::Loopback if addr.port() < 1024 => false,
            AddressKind::Public => true,
            AddressKind::Private | AddressKind::Loopback => {
                self.source.origin() == url.origin()
                    && self
                        .private_peers
                        .get()
                        .is_none_or(|peers| peers.contains(&ip))
            }
        }
    }

    fn bypasses_proxy(&self, url: &Url) -> bool {
        self.policy.as_ref().is_some_and(|p| p.bypass_proxy(url))
            || self.private_peers.get().is_some_and(|p| !p.is_empty())
    }
}

fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(v4)) => v4.is_loopback(),
        Some(Host::Ipv6(v6)) => address_kind(IpAddr::V6(v6)) == AddressKind::Loopback,
        Some(Host::Domain(d)) => {
            let d = d.trim_end_matches('.');
            d == "localhost" || d.ends_with(".localhost")
        }
        None => false,
    }
}

/// Validates an already-parsed remote media or bridge URL (`http`/`https` only; loopback requires port `>= 1024`).
pub fn validate_parsed_stream_url(parsed: Url) -> Result<Url> {
    if contains_forbidden_url_char(parsed.as_str()) {
        bail!("URL is empty or contains forbidden control characters");
    }
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!(
            "unsupported URL scheme '{}' (expected http or https)",
            parsed.scheme()
        );
    }
    let check_ip = |ip: IpAddr, kind: &str| {
        if address_kind(ip) == AddressKind::Forbidden {
            bail!("forbidden {kind} stream host: {ip}");
        }
        Ok(())
    };
    match parsed.host() {
        Some(Host::Ipv4(ip)) => check_ip(ip.into(), "IPv4")?,
        Some(Host::Ipv6(ip)) => check_ip(ip.into(), "IPv6")?,
        Some(Host::Domain(d)) if !d.is_empty() => {}
        _ => bail!("URL is missing host"),
    }
    if is_loopback_url(&parsed) && parsed.port_or_known_default().unwrap_or(80) < 1024 {
        bail!("loopback stream URL port must be >= 1024");
    }
    Ok(parsed)
}

pub fn contains_forbidden_url_char(raw: &str) -> bool {
    has_malformed_percent_escape(raw)
        || has_control_or_bidi(raw)
        || percent_decode_str(raw)
            .decode_utf8()
            .is_ok_and(|decoded| has_control_or_bidi(&decoded))
}

pub fn has_malformed_percent_escape(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.iter().enumerate().any(|(index, &byte)| {
        byte == b'%'
            && (index + 2 >= bytes.len()
                || !bytes[index + 1].is_ascii_hexdigit()
                || !bytes[index + 2].is_ascii_hexdigit())
    })
}

/// Validates a remote media or bridge URL (`http`/`https` only; loopback requires port `>= 1024`).
pub fn validate_stream_url(raw: &str) -> Result<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || contains_forbidden_url_char(trimmed) {
        bail!("URL is empty or contains forbidden control characters");
    }
    let parsed = Url::parse(trimmed).context("invalid stream URL")?;
    validate_parsed_stream_url(parsed)
}

/// Framing mode and actual transport route for an HTTP/1.1 request sent over
/// [`connect_http_transport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpProxyMode {
    /// Direct connection to the origin: use origin-form target.
    Direct,
    /// Tunneled (`CONNECT` / `SOCKS5`) stream through the resolved proxy: use origin-form target.
    Tunnel { route: proxy::ProxyRouteKey },
    /// Plain `http://` over an HTTP forward proxy: use absolute-URI target and attach
    /// `Proxy-Authorization` (if present) only on this hop.
    ForwardProxy { proxy_auth: Option<String> },
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>> {
    static CONFIG: Mutex<Option<Arc<rustls::ClientConfig>>> = Mutex::new(None);
    let mut guard = CONFIG.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(cfg) = guard.as_ref() {
        return Ok(cfg.clone());
    }
    let native = rustls_native_certs::load_native_certs();
    if !native.errors.is_empty() {
        log::warn!(
            "load_native_certs reported {} error(s); loaded {} cert(s)",
            native.errors.len(),
            native.certs.len()
        );
    }
    let mut roots = rustls::RootCertStore::empty();
    for cert in native.certs {
        let _ = roots.add(cert);
    }
    if roots.is_empty() {
        bail!(
            "no native TLS root certificates available ({} load error(s))",
            native.errors.len()
        );
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| anyhow!("TLS config failed: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    *guard = Some(cfg.clone());
    Ok(cfg)
}

const TIMEOUT_SYNC_STEP: Duration = Duration::from_millis(250);

pub struct TimedSocket {
    tcp: TcpStream,
    deadline: Option<Instant>,
    idle_timeout: Duration,
    last_read_timeout: Option<Duration>,
    last_write_timeout: Option<Duration>,
    read_recheck: Option<(Instant, HttpCancel)>,
    read_cancel: Option<HttpCancel>,
}

impl TimedSocket {
    pub(super) fn from_connected(
        tcp: TcpStream,
        deadline: Option<Instant>,
        idle_timeout: Duration,
        initial_timeout: Duration,
        read_cancel: Option<HttpCancel>,
    ) -> io::Result<Self> {
        tcp.set_nodelay(true)?;
        let mut sock = Self {
            tcp,
            deadline,
            idle_timeout,
            last_read_timeout: None,
            last_write_timeout: None,
            read_recheck: None,
            read_cancel,
        };
        sock.set_timeouts(initial_timeout)?;
        Ok(sock)
    }

    pub fn into_tcp(self) -> TcpStream {
        self.tcp
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }
    fn set_timeouts(&mut self, timeout: Duration) -> io::Result<()> {
        self.tcp.set_read_timeout(Some(timeout))?;
        self.tcp.set_write_timeout(Some(timeout))?;
        (self.last_read_timeout, self.last_write_timeout) = (Some(timeout), Some(timeout));
        Ok(())
    }
    fn restore_deadline(&mut self, cancel: &HttpCancel, deadline: Option<Instant>) -> Result<()> {
        let timeout = remaining_timeout(cancel, deadline, self.idle_timeout)?;
        self.deadline = deadline;
        Ok(self.set_timeouts(timeout)?)
    }
    fn remaining(&self) -> io::Result<Option<Duration>> {
        self.deadline
            .map(|d| {
                d.checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())
                    .map(|d| d.min(self.idle_timeout))
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::TimedOut, "HTTP request deadline exceeded")
                    })
            })
            .transpose()
    }

    fn sync_timeout(&mut self, write: bool) -> io::Result<()> {
        let Some(left) = self.remaining()? else {
            return Ok(());
        };
        let slot = if write {
            &mut self.last_write_timeout
        } else {
            &mut self.last_read_timeout
        };
        if slot.is_none_or(|p| {
            p.abs_diff(left) >= TIMEOUT_SYNC_STEP || (left <= TIMEOUT_SYNC_STEP && p != left)
        }) {
            if write {
                self.tcp.set_write_timeout(Some(left))?;
            } else {
                self.tcp.set_read_timeout(Some(left))?;
            }
            *slot = Some(left);
        }
        Ok(())
    }

    // Winsock shutdown on the registered duplicate does not reliably wake
    // a synchronous recv already pending on the original socket. Wait for
    // readability before entering recv, without changing the shared mode,
    // resetting the idle budget, or retrying a failed read.
    #[cfg(windows)]
    fn wait_readable(&self, cancel: &HttpCancel) -> io::Result<()> {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{
            POLLRDNORM, SOCKET, WSAGetLastError, WSAPOLLFD, WSAPoll,
        };

        let idle_end = Instant::now() + self.idle_timeout;
        let end = self
            .deadline
            .map_or(idle_end, |deadline| deadline.min(idle_end));
        let mut descriptor = WSAPOLLFD {
            fd: self.tcp.as_raw_socket() as SOCKET,
            events: POLLRDNORM,
            revents: 0,
        };
        loop {
            if cancel.is_cancelled() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            // This only bounds the cancellation check interval. The original
            // per-read idle limit and the request deadline both remain fixed.
            let millis = left.as_millis().clamp(1, 100) as i32;
            // SAFETY: the descriptor is writable, the socket outlives the
            // call, and only this reader consumes data from the connection.
            let ready = unsafe { WSAPoll(&mut descriptor, 1, millis) };
            if ready < 0 {
                // SAFETY: read the calling thread's error immediately.
                return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
            }
            if ready != 0 {
                if cancel.is_cancelled() {
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
                if Instant::now() >= end {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                // Read from the original stream even for hangup/error so the
                // caller gets the actual data, EOF, or native socket error.
                return Ok(());
            }
        }
    }

    fn ensure_readable(&self) -> io::Result<()> {
        let Some(cancel) = &self.read_cancel else {
            return Ok(());
        };
        if cancel.is_cancelled() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        #[cfg(windows)]
        self.wait_readable(cancel)?;
        Ok(())
    }

    pub(super) fn peek(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.sync_timeout(false)?;
        self.ensure_readable()?;
        self.tcp.peek(buf)
    }

    fn read_socket(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.sync_timeout(false)?;
        self.ensure_readable()?;
        self.tcp.read(buf)
    }

    // Use the same blocking read and Winsock cancellation path as an
    // ordinary request. A reader boundary must not be rounded up by
    // TIMEOUT_SYNC_STEP or carried over to a subsequent read.
    fn read_until(&mut self, buf: &mut [u8], until: Instant) -> io::Result<usize> {
        let absolute = self.deadline.replace(until);
        self.last_read_timeout = None;
        let result = self.read_socket(buf);
        self.deadline = absolute;
        result
    }
}

impl Read for TimedSocket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let Some(&(at, _)) = self.read_recheck.as_ref() else {
            return self.read_socket(buf);
        };
        let idle = Instant::now() + self.idle_timeout;
        let end = self.deadline.map_or(idle, |end| end.min(idle));
        if at >= end {
            return self.read_socket(buf);
        }

        // Only a timeout at the scheduled boundary may continue waiting.
        // Preserve bytes, EOF and other failures from the original socket.
        let result = self.read_until(buf, at);
        if Instant::now() < at {
            return result;
        }
        if self
            .read_recheck
            .take()
            .is_some_and(|(_, owner)| owner.is_cancelled())
        {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        self.last_read_timeout = None;
        match result {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                self.read_until(buf, end)
            }
            other => other,
        }
    }
}

impl Write for TimedSocket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.sync_timeout(true)?;
        self.tcp.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

pub enum Transport {
    Plain(TimedSocket),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TimedSocket>>),
}

impl Transport {
    fn socket(&self) -> &TimedSocket {
        match self {
            Self::Plain(s) => s,
            Self::Tls(s) => &s.sock,
        }
    }
    fn socket_mut(&mut self) -> &mut TimedSocket {
        match self {
            Self::Plain(s) => s,
            Self::Tls(s) => &mut s.sock,
        }
    }
    pub fn tcp_stream(&self) -> &TcpStream {
        &self.socket().tcp
    }
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.tcp_stream().peer_addr()
    }

    /// Non-blocking liveness probe before reusing an idle keep-alive socket.
    /// Rejects closed sockets, unexpected buffered plaintext, and socket errors,
    /// while cleanly consuming TLS 1.3 post-handshake messages (e.g. NewSessionTicket).
    pub fn is_idle_reusable(&mut self) -> bool {
        if self.tcp_stream().set_nonblocking(true).is_err() {
            return false;
        }
        let mut byte = [0u8; 1];
        let probe = match self {
            Self::Plain(sock) => sock.tcp.peek(&mut byte),
            Self::Tls(tls) => {
                tls.sock.deadline = None;
                // A reuse probe deliberately performs a nonblocking read.
                let cancel = tls.sock.read_cancel.take();
                let res = tls.read(&mut byte);
                tls.sock.read_cancel = cancel;
                res
            }
        };
        let alive = matches!(probe, Err(err) if err.kind() == io::ErrorKind::WouldBlock);
        alive && self.tcp_stream().set_nonblocking(false).is_ok()
    }

    pub(super) fn recheck_read_at(&mut self, at: Instant, owner: &HttpCancel) -> io::Result<()> {
        if Instant::now() >= at {
            return if owner.is_cancelled() {
                Err(io::ErrorKind::ConnectionAborted.into())
            } else {
                Ok(())
            };
        }
        self.socket_mut().read_recheck = Some((at, owner.clone()));
        Ok(())
    }

    pub fn set_body_deadline(&mut self, deadline: Option<Instant>) -> io::Result<()> {
        let socket = self.socket_mut();
        socket.deadline = deadline;
        socket.set_timeouts(socket.idle_timeout)
    }
}

impl Read for Transport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Transport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

pub(super) fn remaining_timeout(
    cancel: &HttpCancel,
    deadline: Option<Instant>,
    limit: Duration,
) -> Result<Duration> {
    cancel
        .remaining_timeout(Deadline::from_optional(deadline), limit)
        .map_err(|err| match err {
            WaitError::Cancelled => {
                anyhow::Error::new(HttpClientError::Cancelled).context("HTTP request cancelled")
            }
            WaitError::TimedOut => anyhow::Error::new(HttpClientError::Timeout)
                .context("HTTP request deadline exceeded"),
        })
}

fn connect_tcp(
    addr: SocketAddr,
    cancel: &HttpCancel,
    deadline: Option<Instant>,
) -> Result<TcpStream> {
    const SOCKET: Token = Token(0);
    const CANCEL: Token = Token(1);
    let end = Instant::now() + remaining_timeout(cancel, deadline, CONNECT_TIMEOUT)?;
    let mut poll = Poll::new()?;
    let _wake = cancel.register_connect(Waker::new(poll.registry(), CANCEL)?)?;
    let mut socket = mio::net::TcpStream::connect(addr)?;
    poll.registry()
        .register(&mut socket, SOCKET, Interest::WRITABLE)?;
    let mut events = Events::with_capacity(2);
    loop {
        let left = remaining_timeout(cancel, Some(end), CONNECT_TIMEOUT)?;
        match poll.poll(&mut events, Some(left)) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        }
        remaining_timeout(cancel, Some(end), CONNECT_TIMEOUT)?;
        if events.iter().any(|event| event.token() == SOCKET) {
            if let Some(err) = socket.take_error()? {
                return Err(err.into());
            }
            if socket.peer_addr().is_ok() {
                poll.registry().deregister(&mut socket)?;
                let tcp: TcpStream = socket.into();
                tcp.set_nonblocking(false)?;
                return Ok(tcp);
            }
        }
    }
}

fn filter_resolved_ips(ips: impl IntoIterator<Item = IpAddr>) -> Vec<IpAddr> {
    ips.into_iter()
        .filter(|ip| !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local()))
        .collect()
}

fn resolve_authorized_addresses(
    url: &Url,
    scope: &NetworkScope,
    host: &str,
    require_all: bool,
    resolve: impl FnOnce() -> Result<Vec<IpAddr>>,
) -> Result<Vec<SocketAddr>> {
    let port = url.port_or_known_default().unwrap_or(80);
    let literal = host.parse::<IpAddr>().ok();
    let ips = match literal {
        Some(ip) => vec![ip],
        None => resolve()?,
    };
    if require_all
        && ips
            .iter()
            .any(|&ip| !scope.permits(url, SocketAddr::new(ip, port)))
    {
        return Err(anyhow::Error::new(HttpClientError::Denied)
            .context("proxy destination resolves to a disallowed address"));
    }
    let addrs: Vec<_> = (if literal.is_some() {
        ips
    } else {
        filter_resolved_ips(ips)
    })
    .into_iter()
    .map(|ip| SocketAddr::new(ip, port))
    .filter(|&addr| scope.permits(url, addr))
    .collect();
    (!addrs.is_empty()).then_some(addrs).ok_or_else(|| {
        anyhow::Error::new(HttpClientError::Denied)
            .context("blocked disallowed or empty HTTP destination")
    })
}

#[derive(Clone, Copy)]
struct ConnectOptions {
    negotiate_tls: bool,
    allow_http_forward_proxy: bool,
}

pub fn connect_transport(
    url: &Url,
    scope: &NetworkScope,
    cancel: &HttpCancel,
    deadline: Option<Instant>,
) -> Result<(Transport, SocketRegistration)> {
    let opts = ConnectOptions {
        negotiate_tls: true,
        allow_http_forward_proxy: false,
    };
    connect_authorized_with_resolver(url, scope, cancel, deadline, opts, &resolve_system)
        .map(|(t, r, _)| (t, r))
}

/// Connects an HTTP/1.1 transport, allowing plain `http://` requests to fall back
/// to RFC 9110 absolute-URI forward-proxy mode when an HTTP proxy rejects `CONNECT`
/// to port 80/plain HTTP with `403`, `405`, or `501`.
pub fn connect_http_transport(
    url: &Url,
    scope: &NetworkScope,
    cancel: &HttpCancel,
    deadline: Option<Instant>,
) -> Result<(Transport, SocketRegistration, HttpProxyMode)> {
    let opts = ConnectOptions {
        negotiate_tls: true,
        allow_http_forward_proxy: true,
    };
    connect_authorized_with_resolver(url, scope, cancel, deadline, opts, &resolve_system)
}

/// Formats an HTTP/1.1 request-target according to [`HttpProxyMode`].
/// In `ForwardProxy` mode, strips userinfo and fragment so credentials never enter the request line.
pub fn http_request_target(url: &Url, mode: &HttpProxyMode) -> String {
    match mode {
        HttpProxyMode::Direct | HttpProxyMode::Tunnel { .. } => {
            url[url::Position::BeforePath..url::Position::AfterQuery].to_owned()
        }
        HttpProxyMode::ForwardProxy { .. } => {
            let mut clean = url.clone();
            let _ = clean.set_username("");
            let _ = clean.set_password(None);
            clean.set_fragment(None);
            clean.to_string()
        }
    }
}

fn connect_authorized_with_resolver(
    url: &Url,
    scope: &NetworkScope,
    cancel: &HttpCancel,
    deadline: Option<Instant>,
    options: ConnectOptions,
    resolve: &impl Fn(&str, &HttpCancel, Option<Instant>, &NetworkScope) -> Result<Vec<IpAddr>>,
) -> Result<(Transport, SocketRegistration, HttpProxyMode)> {
    if let Some(check) = &scope.url_check {
        check(url).map_err(|error| error.context(HttpClientError::Denied))?;
    }
    if let Some(policy) = &scope.policy {
        policy.check_url(url)?;
        policy.cancel().link(cancel)?;
    }
    let connect_deadline = scope
        .policy
        .is_some()
        .then(|| remaining_timeout(cancel, deadline, CONNECT_TIMEOUT).map(|d| Instant::now() + d))
        .transpose()?
        .or(deadline);
    let raw_host = url.host_str().ok_or_else(|| anyhow!("missing URL host"))?;
    let host = raw_host.trim_start_matches('[').trim_end_matches(']');
    let port = url.port_or_known_default().unwrap_or(80);
    let idle_timeout = if scope.policy.is_some() {
        Duration::from_secs(30)
    } else {
        IO_TIMEOUT
    };

    let (mut checked_addrs, mut proxy_mode) = (None, HttpProxyMode::Direct);
    let proxy_ctx = proxy::ProxyConnectOptions {
        idle_timeout,
        cancel,
        connect_deadline,
        body_deadline: deadline,
        scope,
    };
    let proxied = if !scope.bypasses_proxy(url)
        && let Some(proxy_ep) = proxy::resolve_for_url_with_cancel(url, cancel, connect_deadline)?
    {
        if scope.policy.is_some() {
            checked_addrs = Some(resolve_authorized_addresses(
                url,
                scope,
                host,
                true,
                || resolve(host, cancel, connect_deadline, scope),
            )?);
        }
        // The proxy still receives the hostname and resolves it independently;
        // DNS rebinding and local/proxy DNS differences are outside this check.
        match proxy::connect_via_proxy(&proxy_ep, host, port, &proxy_ctx) {
            Ok(Some(pair)) => {
                proxy_mode = HttpProxyMode::Tunnel {
                    route: proxy::ProxyRouteKey::from_endpoint(proxy_ep),
                };
                Some(pair)
            }
            Ok(None) => None,
            Err(err)
                if options.allow_http_forward_proxy
                    && url.scheme() == "http"
                    && proxy_ep.proto == proxy::ProxyProto::HttpConnect
                    && err
                        .downcast_ref::<proxy::HttpConnectRejected>()
                        .is_some_and(|r| matches!(r.status, 403 | 405 | 501)) =>
            {
                let pair = proxy::connect_http_forward_proxy(&proxy_ep, &proxy_ctx)?;
                if pair.is_some() {
                    proxy_mode = HttpProxyMode::ForwardProxy {
                        proxy_auth: proxy_ep.auth.as_ref().map(proxy::basic_proxy_auth_header),
                    };
                }
                pair
            }
            Err(err) => return Err(err),
        }
    } else {
        None
    };

    let (mut tcp, registration) = if let Some(pair) = proxied {
        if scope.source.origin() == url.origin() {
            let _ = scope.private_peers.set(Vec::new());
        }
        pair
    } else {
        let is_domain = matches!(url.host(), Some(Host::Domain(_)));
        let addrs = match checked_addrs {
            Some(addrs) => addrs,
            None => resolve_authorized_addresses(url, scope, host, false, || {
                resolve(host, cancel, connect_deadline, scope)
            })?,
        };
        let (mut connected, mut last_err) = (None, None);
        for &addr in &addrs {
            match connect_tcp(addr, cancel, connect_deadline) {
                Ok(sock) => {
                    if scope.source.origin() == url.origin() {
                        scope.private_peers.get_or_init(|| {
                            let kind = address_kind(addr.ip());
                            if kind == AddressKind::Public
                                || (is_domain && is_public_or_tun_domain_ip(addr.ip()))
                            {
                                return Vec::new();
                            }
                            addrs
                                .iter()
                                .map(|a| a.ip().to_canonical())
                                .filter(|ip| address_kind(*ip) == kind)
                                .collect()
                        });
                    }
                    if !scope.permits(url, sock.peer_addr()?) {
                        bail!("HTTP peer outside authorized destination");
                    }
                    connected = Some(sock);
                    break;
                }
                Err(err)
                    if matches!(
                        err.downcast_ref::<HttpClientError>(),
                        Some(HttpClientError::Cancelled | HttpClientError::Timeout)
                    ) =>
                {
                    return Err(err);
                }
                Err(err) => last_err = Some(err),
            }
        }
        let sock = connected
            .ok_or_else(|| last_err.unwrap_or_else(|| anyhow!("HTTP connection failed")))?;
        let reg = cancel.register(&sock)?;
        let timeout = remaining_timeout(cancel, deadline, idle_timeout)?;
        (
            TimedSocket::from_connected(
                sock,
                deadline,
                idle_timeout,
                timeout,
                Some(cancel.clone()),
            )?,
            reg,
        )
    };
    if options.negotiate_tls && matches!(url.scheme(), "https" | "wss") {
        let sni = ServerName::try_from(host.to_string()).map_err(|_| anyhow!("bad SNI: {host}"))?;
        let mut conn = rustls::ClientConnection::new(tls_config()?, sni)?;
        let handshake_end =
            Instant::now() + remaining_timeout(cancel, connect_deadline, CONNECT_TIMEOUT)?;
        tcp.deadline = Some(handshake_end);
        tcp.last_read_timeout = None;
        tcp.last_write_timeout = None;
        while conn.is_handshaking() {
            remaining_timeout(cancel, Some(handshake_end), CONNECT_TIMEOUT)?;
            conn.complete_io(&mut tcp)
                .context(HttpPhase::TlsHandshake)?;
        }
        tcp.restore_deadline(cancel, deadline)?;
        Ok((
            Transport::Tls(Box::new(rustls::StreamOwned::new(conn, tcp))),
            registration,
            proxy_mode,
        ))
    } else {
        Ok((Transport::Plain(tcp), registration, proxy_mode))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        HttpCancel, NetworkScope, TimedSocket, Transport, filter_resolved_ips, validate_stream_url,
    };
    use std::io::Read;
    use std::net::{IpAddr, SocketAddr, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use url::Url;

    #[test]
    fn eof_during_tls_handshake_preserves_the_io_error_and_phase() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("https://{}/", listener.local_addr().unwrap())).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(super::IO_TIMEOUT)).unwrap();
                // End the server half of the connection after the ClientHello starts.
                socket.read_exact(&mut [0; 1]).unwrap();
                socket.shutdown(std::net::Shutdown::Write).unwrap();
                std::io::copy(&mut socket, &mut std::io::sink()).unwrap();
            });
            let error = super::connect_transport(
                &url,
                &NetworkScope::new(url.clone()),
                &HttpCancel::default(),
                Some(Instant::now() + super::IO_TIMEOUT),
            )
            .err()
            .unwrap();
            assert_eq!(
                error.downcast_ref::<super::HttpPhase>(),
                Some(&super::HttpPhase::TlsHandshake)
            );
            assert_eq!(
                error.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
        });
    }

    #[test]
    fn resolved_policy_applies_ports_and_pins_private_redirects() {
        let selected = Url::parse("http://nas.example:9010/video").unwrap();
        let scope = NetworkScope::new(selected.clone());
        for low in ["127.0.0.1:80", "[::1]:443", "[::ffff:127.0.0.1]:100"] {
            assert!(!scope.permits(&selected, low.parse().unwrap()));
        }
        for high in [
            "127.0.0.1:9010",
            "[::1]:9010",
            "192.168.1.2:9010",
            "[fd00::1]:9010",
        ] {
            assert!(scope.permits(&selected, high.parse().unwrap()));
        }
        scope
            .private_peers
            .set(vec!["192.168.1.2".parse().unwrap()])
            .unwrap();
        let same_host = selected.join("/elsewhere").unwrap();
        assert!(scope.permits(&same_host, "192.168.1.2:9010".parse().unwrap()));
        let other_port = Url::parse("http://nas.example:9011/file").unwrap();
        assert!(!scope.permits(&other_port, "192.168.1.2:9011".parse().unwrap()));
        let other = Url::parse("http://other.example:9010/file").unwrap();
        for private in [
            "10.1.2.3:9010",
            "192.168.1.2:9010",
            "100.64.0.1:9010",
            "[fd00::1]:9010",
            "[::ffff:10.0.0.1]:9010",
        ] {
            assert!(!scope.permits(&other, private.parse().unwrap()));
        }
        assert!(!scope.permits(&same_host, "192.168.1.3:9010".parse().unwrap()));
        let public = NetworkScope::new(selected.clone());
        public.private_peers.set(vec![]).unwrap();
        for denied in [
            "127.0.0.1:9010",
            "[::1]:9010",
            "[::ffff:127.0.0.1]:9010",
            "169.254.1.1:9010",
            "[fe80::1]:9010",
        ] {
            let addr = denied.parse().unwrap();
            assert!(!public.permits(&other, addr));
            assert!(!public.permits(&selected, addr));
        }
        assert!(!public.permits(&selected, "10.0.0.1:9010".parse().unwrap()));
        assert!(public.permits(&other, "93.184.216.34:9010".parse().unwrap()));
        assert!(public.permits(&other, "198.18.0.42:9010".parse().unwrap()));
        assert!(!public.permits(
            &Url::parse("http://198.18.0.42:9010/file").unwrap(),
            "198.18.0.42:9010".parse().unwrap()
        ));
    }

    fn loopback_pair() -> (TcpStream, TcpStream) {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (peer, _) = listener.accept().unwrap();
        (client, peer)
    }

    #[test]
    fn cancelling_registered_socket_wakes_the_reader() {
        let (mut reader, _sender) = loopback_pair();
        let cancel = HttpCancel::default();
        let registration = cancel.register(&reader).unwrap();
        let (done, result) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _registration = registration;
            let value = reader.read(&mut [0]);
            done.send(value).unwrap();
        });
        cancel.cancel();
        assert!(!matches!(result.recv_timeout(Duration::from_secs(2)).unwrap(), Ok(n) if n > 0));
        worker.join().unwrap();
    }

    #[cfg(windows)]
    fn windows_read_pair(idle: Duration) -> (TimedSocket, TcpStream) {
        let (client, peer) = loopback_pair();
        client.set_read_timeout(Some(idle)).unwrap();
        (
            TimedSocket::from_connected(client, None, idle, idle, None).unwrap(),
            peer,
        )
    }

    #[cfg(windows)]
    #[test]
    fn windows_read_cancellation_stops_an_idle_request_without_socket_shutdown() {
        use std::{io::Write, sync::mpsc};
        let (mut socket, mut peer) = windows_read_pair(Duration::from_secs(8));
        let cancel = HttpCancel::default();
        // Deliberately omit socket registration. Even when a duplicated
        // handle does not wake recv, the transfer token must wake the reader.
        socket.read_cancel = Some(cancel.clone());
        std::thread::scope(|scope| {
            let (started, ready) = mpsc::channel();
            let (done, result) = mpsc::channel();
            let reader = scope.spawn(move || {
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                started.send(byte).unwrap();
                done.send(socket.read(&mut byte)).unwrap();
                socket
            });
            peer.write_all(b"x").unwrap();
            assert_eq!(ready.recv_timeout(Duration::from_secs(2)).unwrap(), [b'x']);
            assert!(matches!(
                result.recv_timeout(Duration::from_millis(150)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            cancel.cancel();
            let error = result
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::ConnectionAborted);
            let mut socket = reader.join().unwrap();
            assert_eq!(socket.read(&mut []).unwrap(), 0);
            // Cancellation must not change the socket's blocking mode or
            // consume bytes on behalf of the caller.
            socket.read_cancel = None;
            peer.write_all(b"y").unwrap();
            let mut byte = [0];
            socket.read_exact(&mut byte).unwrap();
            assert_eq!(byte, [b'y']);
        });
    }

    #[cfg(windows)]
    #[test]
    fn windows_read_wait_keeps_the_idle_limit_and_absolute_deadline() {
        let short = Duration::from_millis(250);
        let long = Duration::from_secs(8);
        for (idle, absolute) in [(short, long), (long, short)] {
            let (mut socket, _peer) = windows_read_pair(idle);
            socket.read_cancel = Some(HttpCancel::default());
            let start = Instant::now();
            socket.deadline = Some(start + absolute);
            let error = socket.read(&mut [0]).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
            assert!(start.elapsed() >= short);
            assert!(start.elapsed() < Duration::from_secs(2));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_read_forwards_payload_and_eof_with_or_without_a_request_token() {
        use std::io::Write;
        for token in [None, Some(HttpCancel::default())] {
            let (mut socket, mut peer) = windows_read_pair(Duration::from_secs(2));
            socket.read_cancel = token;
            assert_eq!(socket.read(&mut []).unwrap(), 0);
            peer.write_all(b"data").unwrap();
            peer.shutdown(std::net::Shutdown::Write).unwrap();
            let mut bytes = [0; 4];
            socket.read_exact(&mut bytes).unwrap();
            assert_eq!(&bytes, b"data");
            assert_eq!(socket.read(&mut [0]).unwrap(), 0);
        }
    }

    #[test]
    fn dual_stack_dns_filters_ipv6_link_local_while_blocking_pure_link_local_and_literals() {
        let bonjour = Url::parse("http://nas.local:5005/dav").unwrap();
        let scope = NetworkScope::new(bonjour.clone());
        let filtered = filter_resolved_ips([
            "192.168.1.42".parse().unwrap(),
            "fe80::1234:abcd".parse().unwrap(),
        ]);
        assert_eq!(filtered, vec!["192.168.1.42".parse::<IpAddr>().unwrap()]);
        assert!(
            filtered
                .iter()
                .all(|&ip| scope.permits(&bonjour, SocketAddr::new(ip, 5005)))
        );

        let only_link_local = filter_resolved_ips(["fe80::1".parse().unwrap()]);
        assert!(only_link_local.is_empty());
        assert!(validate_stream_url("http://[fe80::1]:5005/dav").is_err());

        let parent = HttpCancel::default();
        let child = parent.child().unwrap();
        assert!(!child.is_cancelled());
        parent.cancel();
        assert!(child.is_cancelled());
        assert!(parent.child().is_err());
    }

    #[test]
    fn cancel_callback_runs_outside_lock_and_respects_drop() {
        let cancel = HttpCancel::default();
        let fired = Arc::new(AtomicBool::new(false));
        let dropped_fired = Arc::new(AtomicBool::new(false));
        let cancel_clone = cancel.clone();
        let fired_clone = fired.clone();
        let _active = cancel
            .register_callback(Arc::new(move || {
                // Calling is_cancelled() inside the callback proves CancelState lock was released.
                assert!(cancel_clone.is_cancelled());
                fired_clone.store(true, Ordering::Release);
            }))
            .unwrap();
        let dropped_clone = dropped_fired.clone();
        let removed = cancel
            .register_callback(Arc::new(move || {
                dropped_clone.store(true, Ordering::Release);
            }))
            .unwrap();
        drop(removed);
        cancel.cancel();
        assert!(fired.load(Ordering::Acquire));
        assert!(!dropped_fired.load(Ordering::Acquire));
        assert!(cancel.register_callback(Arc::new(|| {})).is_err());
    }

    fn short_timed_socket(ms: u64) -> (TimedSocket, TcpStream) {
        let (tcp, peer) = loopback_pair();
        let short = Duration::from_millis(ms);
        let timed = TimedSocket::from_connected(
            tcp,
            Some(Instant::now() + short),
            Duration::from_secs(20),
            short,
            None,
        )
        .unwrap();
        (timed, peer)
    }

    fn assert_idle_timeouts_restored(timed: &TimedSocket) {
        assert!(timed.deadline.is_none());
        assert!(timed.tcp.read_timeout().unwrap().unwrap() >= Duration::from_secs(15));
        assert!(timed.tcp.write_timeout().unwrap().unwrap() >= Duration::from_secs(15));
    }

    #[test]
    fn set_body_deadline_resets_both_read_and_write_socket_timeouts() {
        let (timed, _peer) = short_timed_socket(20);
        let mut transport = Transport::Plain(timed);
        transport.set_body_deadline(None).unwrap();
        assert_idle_timeouts_restored(transport.socket_mut());
    }

    #[test]
    fn restore_deadline_resets_shrunken_handshake_socket_timeouts_to_idle_timeout() {
        let (mut timed, _peer) = short_timed_socket(25);
        timed
            .restore_deadline(&HttpCancel::default(), None)
            .unwrap();
        assert_idle_timeouts_restored(&timed);
    }

    #[test]
    fn direct_connect_preserves_cancelled_and_timeout_error_types() {
        let url = Url::parse("http://127.0.0.1:18080/video.mp4").unwrap();
        let scope = NetworkScope::new(url.clone());

        let cancelled = HttpCancel::default();
        cancelled.cancel();
        let err = super::connect_transport(&url, &scope, &cancelled, None)
            .err()
            .unwrap();
        assert_eq!(
            err.downcast_ref::<super::HttpClientError>(),
            Some(&super::HttpClientError::Cancelled)
        );

        let expired = Instant::now() - Duration::from_millis(1);
        let err = super::connect_transport(&url, &scope, &HttpCancel::default(), Some(expired))
            .err()
            .unwrap();
        assert_eq!(
            err.downcast_ref::<super::HttpClientError>(),
            Some(&super::HttpClientError::Timeout)
        );
    }

    #[test]
    fn direct_connect_without_policy_attaches_read_cancel_and_guards_peek_and_read() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let url = Url::parse(&format!("http://{addr}/asset.bin")).unwrap();
        let scope = NetworkScope::new(url.clone());
        assert!(scope.policy.is_none());
        let cancel = HttpCancel::default();
        let server = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            peer.write_all(b"ok").unwrap();
            peer
        });
        let (mut transport, _reg) = super::connect_transport(
            &url,
            &scope,
            &cancel,
            Some(Instant::now() + Duration::from_secs(5)),
        )
        .unwrap();
        let _peer = server.join().unwrap();
        assert!(
            transport.socket().read_cancel.is_some(),
            "non-policy direct socket must attach read_cancel unconditionally"
        );
        let mut peeked = [0u8; 2];
        assert!(transport.socket_mut().peek(&mut peeked).unwrap() >= 1);
        assert_eq!(peeked[0], b'o');
        assert_eq!(transport.socket_mut().peek(&mut []).unwrap(), 0);

        cancel.cancel();
        assert_eq!(
            transport.socket_mut().peek(&mut peeked).unwrap_err().kind(),
            std::io::ErrorKind::ConnectionAborted
        );
        assert_eq!(
            transport.read(&mut peeked).unwrap_err().kind(),
            std::io::ErrorKind::ConnectionAborted
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_peek_cancellation_stops_an_idle_read_without_socket_shutdown() {
        use std::sync::mpsc;
        let (mut socket, _peer) = windows_read_pair(Duration::from_secs(8));
        let cancel = HttpCancel::default();
        socket.read_cancel = Some(cancel.clone());
        std::thread::scope(|scope| {
            let (done, result) = mpsc::channel();
            let reader = scope.spawn(move || {
                let mut byte = [0];
                done.send(socket.peek(&mut byte)).unwrap();
            });
            assert!(matches!(
                result.recv_timeout(Duration::from_millis(150)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            cancel.cancel();
            let error = result
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::ConnectionAborted);
            reader.join().unwrap();
        });
    }
}
