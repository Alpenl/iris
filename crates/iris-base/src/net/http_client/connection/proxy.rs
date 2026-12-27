//! Zero-configuration OS-following `HTTP CONNECT` and `SOCKS5`/`SOCKS5h` proxy
//! tunneling, environment and desktop system-proxy discovery, and strict
//! private/loopback/`NO_PROXY` bypass.
//!
//! Security boundary:
//! - Outbound routing follows the operating system (`scutil` on macOS, WinINET
//!   registry on Windows, `kioslaverc` on Linux, plus standard `HTTPS_PROXY` /
//!   `HTTP_PROXY` / `ALL_PROXY` / `NO_PROXY` environment variables); plugins have
//!   zero API to inspect or mutate proxy state.
//! - Confirmed private plugin `OriginGrant`s, loopback/private IP literals, `.local`
//!   mDNS names, and `NO_PROXY` matches always bypass the proxy and connect directly.
//! - If a stale loopback system proxy port refuses TCP connection before any bytes
//!   are exchanged, transport transparently falls back to direct OS/TUN sockets; an
//!   active proxy that rejects `CONNECT` or authentication still fails closed.
//! - HTTPS/WSS negotiates `rustls` end-to-end inside the tunnel using the target's
//!   real `ServerName`, and `Proxy-Authorization` never leaves the `CONNECT` frame.

mod os_probe;

use os_probe::probe_os_system_proxy;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use url::{Host, Url};

use super::super::address::{AddressKind, address_kind};
use super::super::{CONNECT_TIMEOUT, HttpPhase};
use super::{
    HttpCancel, NetworkScope, SocketRegistration, TimedSocket, connect_tcp, remaining_timeout,
};

/// CONNECT response status without the proxy address, credentials, or reason phrase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HttpConnectRejected {
    pub status: u16,
}

impl fmt::Display for HttpConnectRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "HTTP CONNECT proxy rejected tunnel with status {}",
            self.status
        )
    }
}

impl std::error::Error for HttpConnectRejected {}

pub(super) fn basic_proxy_auth_header(auth: &ProxyAuth) -> String {
    let token = STANDARD.encode(format!("{}:{}", auth.username, auth.password));
    format!("Basic {token}")
}

const MAX_CONNECT_HEADER_BYTES: usize = 16 * 1024;
const OS_PROXY_CACHE_TTL: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ProxyProto {
    HttpConnect,
    Socks5,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ProxyAuth {
    pub username: String,
    pub password: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ProxyEndpoint {
    pub proto: ProxyProto,
    pub host: String,
    pub port: u16,
    pub auth: Option<ProxyAuth>,
}

/// Opaque, comparable routing identity for keep-alive connection pooling.
/// Ensures sockets opened directly vs. through different proxy endpoints/credentials
/// are never mixed, without exposing credentials in `Debug` output.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProxyRouteKey(Option<ProxyEndpoint>);

impl ProxyRouteKey {
    pub fn direct() -> Self {
        Self(None)
    }

    pub(super) fn from_endpoint(ep: ProxyEndpoint) -> Self {
        Self(Some(ep))
    }

    pub fn is_direct(&self) -> bool {
        self.0.is_none()
    }
}

impl fmt::Debug for ProxyRouteKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            None => f.write_str("ProxyRouteKey(direct)"),
            Some(ep) => write!(f, "ProxyRouteKey({})", ep.redacted_string()),
        }
    }
}

impl ProxyEndpoint {
    pub(crate) fn redacted_string(&self) -> String {
        let scheme = match self.proto {
            ProxyProto::HttpConnect => "http",
            ProxyProto::Socks5 => "socks5",
        };
        let host_fmt = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.auth.is_some() {
            format!("{scheme}://***@{host_fmt}:{}", self.port)
        } else {
            format!("{scheme}://{host_fmt}:{}", self.port)
        }
    }

    pub(crate) fn is_loopback_host(&self) -> bool {
        if let Ok(ip) = self.host.parse::<IpAddr>() {
            return address_kind(ip) == AddressKind::Loopback;
        }
        self.host.eq_ignore_ascii_case("localhost")
    }
}

#[derive(Clone, Debug, Default)]
struct OsProxySnapshot {
    https: Option<ProxyEndpoint>,
    http: Option<ProxyEndpoint>,
    socks: Option<ProxyEndpoint>,
    no_proxy: String,
}

struct ProxyInner {
    os_cache: Option<(Instant, Arc<OsProxySnapshot>)>,
    override_endpoint: Option<Option<ProxyEndpoint>>,
}

struct ProxyState {
    inner: Mutex<ProxyInner>,
    probe_lock: Mutex<()>,
}

impl ProxyState {
    const fn new() -> Self {
        Self {
            inner: Mutex::new(ProxyInner {
                os_cache: None,
                override_endpoint: None,
            }),
            probe_lock: Mutex::new(()),
        }
    }

    fn resolve_for_url(&self, url: &Url) -> Option<ProxyEndpoint> {
        let raw_host = url.host_str()?;
        let host = raw_host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(raw_host);
        let port = url.port_or_known_default().unwrap_or(80);
        if is_always_direct_target(host) {
            return None;
        }
        let explicit = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .override_endpoint
            .clone();
        if let Some(ovr) = explicit {
            return ovr;
        }
        self.resolve_system_proxy(url.scheme(), host, port)
    }

    fn resolve_system_proxy(&self, scheme: &str, host: &str, port: u16) -> Option<ProxyEndpoint> {
        if let Some(env_no_proxy) = read_env_ci("NO_PROXY", "no_proxy")
            && matches_no_proxy_rules(host, port, &env_no_proxy)
        {
            return None;
        }
        let is_secure = matches!(scheme, "https" | "wss");
        let env_keys: &[(&str, &str)] = if is_secure {
            &[
                ("HTTPS_PROXY", "https_proxy"),
                ("ALL_PROXY", "all_proxy"),
                ("HTTP_PROXY", "http_proxy"),
            ]
        } else {
            &[("HTTP_PROXY", "http_proxy"), ("ALL_PROXY", "all_proxy")]
        };
        for &(upper, lower) in env_keys {
            if let Some(val) = read_env_ci(upper, lower)
                && let Some(ep) = parse_proxy_endpoint(&val)
            {
                return Some(ep);
            }
        }
        let os_snap = self.cached_os_proxy();
        if matches_no_proxy_rules(host, port, &os_snap.no_proxy) {
            return None;
        }
        if is_secure {
            os_snap
                .https
                .clone()
                .or_else(|| os_snap.socks.clone())
                .or_else(|| os_snap.http.clone())
        } else {
            os_snap.http.clone().or_else(|| os_snap.socks.clone())
        }
    }

    fn cached_os_proxy(&self) -> Arc<OsProxySnapshot> {
        self.cached_os_proxy_with(probe_os_system_proxy)
    }

    fn cached_os_proxy_with(
        &self,
        probe: impl FnOnce() -> OsProxySnapshot,
    ) -> Arc<OsProxySnapshot> {
        let now = Instant::now();
        {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((expires, ref snap)) = guard.os_cache
                && now < expires
            {
                return Arc::clone(snap);
            }
        }
        // Singleflight: serialize OS proxy probes so cache expiry never stampedes OS queries.
        let _probe_guard = self
            .probe_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((expires, ref snap)) = guard.os_cache
                && now < expires
            {
                return Arc::clone(snap);
            }
        }
        let fresh = Arc::new(probe());
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.os_cache = Some((Instant::now() + OS_PROXY_CACHE_TTL, Arc::clone(&fresh)));
        fresh
    }
}

static DEFAULT_PROXY: ProxyState = ProxyState::new();

pub(crate) fn resolve_for_url(url: &Url) -> Option<ProxyEndpoint> {
    DEFAULT_PROXY.resolve_for_url(url)
}

/// Resolves the comparable proxy routing key for `url`, respecting caller bypass.
pub fn route_key_for_url(url: &Url, bypass_proxy: bool) -> ProxyRouteKey {
    if bypass_proxy {
        ProxyRouteKey::direct()
    } else {
        ProxyRouteKey(DEFAULT_PROXY.resolve_for_url(url))
    }
}

pub(crate) fn parse_proxy_endpoint(raw: &str) -> Option<ProxyEndpoint> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || contains_forbidden_proxy_char(trimmed) {
        return None;
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    };
    let parsed = Url::parse(&with_scheme).ok()?;
    let proto = match parsed.scheme() {
        "http" => ProxyProto::HttpConnect,
        "socks5" | "socks5h" => ProxyProto::Socks5,
        _ => return None,
    };
    if parsed.query().is_some()
        || parsed.fragment().is_some()
        || (!parsed.path().is_empty() && parsed.path() != "/")
    {
        return None;
    }
    let port = match proto {
        ProxyProto::HttpConnect => parsed.port_or_known_default()?,
        ProxyProto::Socks5 => parsed.port()?,
    };
    if port == 0 {
        return None;
    }
    let host = match parsed.host()? {
        Host::Ipv4(v4) => {
            if address_kind(IpAddr::V4(v4)) == AddressKind::Forbidden {
                return None;
            }
            v4.to_string()
        }
        Host::Ipv6(v6) => {
            let ip = IpAddr::V6(v6).to_canonical();
            if address_kind(ip) == AddressKind::Forbidden || v6.is_unicast_link_local() {
                return None;
            }
            v6.to_string()
        }
        Host::Domain(d) => {
            let clean = d.trim_end_matches('.').to_ascii_lowercase();
            if clean.is_empty() || clean.len() > 253 {
                return None;
            }
            clean
        }
    };
    let auth = if !parsed.username().is_empty() || parsed.password().is_some() {
        let user = percent_decode_str(parsed.username())
            .decode_utf8()
            .ok()?
            .into_owned();
        let pass = percent_decode_str(parsed.password().unwrap_or_default())
            .decode_utf8()
            .ok()?
            .into_owned();
        if user.len() > 255
            || pass.len() > 255
            || user.bytes().any(|b| b < 0x20 || b == 0x7f)
            || pass.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            return None;
        }
        Some(ProxyAuth {
            username: user,
            password: pass,
        })
    } else {
        None
    };
    Some(ProxyEndpoint {
        proto,
        host,
        port,
        auth,
    })
}

fn contains_forbidden_proxy_char(raw: &str) -> bool {
    crate::text::has_control_or_bidi(raw)
        || percent_decode_str(raw)
            .decode_utf8()
            .is_ok_and(|decoded| crate::text::has_control_or_bidi(&decoded))
}

#[inline]
fn ends_with_ci(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

#[inline]
fn matches_domain_suffix_ci(host: &str, pat: &str) -> bool {
    if host.len() == pat.len() {
        host.eq_ignore_ascii_case(pat)
    } else {
        host.len() > pat.len()
            && host.as_bytes()[host.len() - pat.len() - 1] == b'.'
            && host.as_bytes()[host.len() - pat.len()..].eq_ignore_ascii_case(pat.as_bytes())
    }
}

#[inline]
fn may_be_ip_literal(host: &str) -> bool {
    host.as_bytes().first().is_some_and(u8::is_ascii_digit) || host.as_bytes().contains(&b':')
}

pub(crate) fn is_always_direct_target(host: &str) -> bool {
    let clean = host.trim_end_matches('.');
    if clean.is_empty() {
        return true;
    }
    if may_be_ip_literal(clean)
        && let Ok(ip) = clean.parse::<IpAddr>()
    {
        return address_kind(ip) != AddressKind::Public;
    }
    !clean.as_bytes().contains(&b'.')
        || clean.eq_ignore_ascii_case("localhost")
        || ends_with_ci(clean, ".localhost")
        || ends_with_ci(clean, ".local")
        || ends_with_ci(clean, ".lan")
        || ends_with_ci(clean, ".internal")
        || ends_with_ci(clean, ".home.arpa")
}

#[cfg(test)]
pub(crate) fn matches_no_proxy(host: &str, port: u16, no_proxy: &str) -> bool {
    if is_always_direct_target(host) {
        return true;
    }
    matches_no_proxy_rules(host, port, no_proxy)
}

fn wildcard_match_ci(pat: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while t < text.len() {
        if p < pat.len() && pat[p].eq_ignore_ascii_case(&text[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == b'*' {
            star_p = Some(p);
            p += 1;
            star_t = t;
        } else if let Some(sp) = star_p {
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

fn matches_no_proxy_rules(host: &str, port: u16, no_proxy: &str) -> bool {
    if no_proxy.trim().is_empty() {
        return false;
    }
    let clean_host = host.trim_end_matches('.');
    let host_ip = if may_be_ip_literal(clean_host) {
        clean_host
            .parse::<IpAddr>()
            .ok()
            .map(|ip| ip.to_canonical())
    } else {
        None
    };
    let host_has_dot = clean_host.as_bytes().contains(&b'.');
    for raw_rule in no_proxy.split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace()) {
        let rule = raw_rule.trim();
        if rule.is_empty() {
            continue;
        }
        if rule == "*" {
            return true;
        }
        if rule.eq_ignore_ascii_case("<local>") {
            if !host_has_dot && host_ip.is_none() {
                return true;
            }
            continue;
        }
        if let Some(ip) = host_ip
            && let Some((net_str, prefix_str)) = rule.split_once('/')
            && let (Ok(net_ip), Ok(prefix)) = (
                net_str.trim().parse::<IpAddr>(),
                prefix_str.trim().parse::<u32>(),
            )
            && let Some((canon_net, canon_prefix)) = canonicalize_cidr(net_ip, prefix)
            && ip_in_cidr(ip, canon_net, canon_prefix)
        {
            return true;
        }
        let (rule_host, rule_port) = split_rule_host_port(rule);
        if let Some(rp) = rule_port
            && rp != port
        {
            continue;
        }
        if let Some(suffix) = rule_host.strip_prefix("*.")
            && !suffix.contains('*')
        {
            let pat = suffix.trim_start_matches('.').trim_end_matches('.');
            if !pat.is_empty() && matches_domain_suffix_ci(clean_host, pat) {
                return true;
            }
            continue;
        }
        if rule_host.contains('*') {
            let pat = rule_host.trim_end_matches('.');
            if !pat.is_empty() && wildcard_match_ci(pat.as_bytes(), clean_host.as_bytes()) {
                return true;
            }
            continue;
        }
        let pat = rule_host.trim_start_matches('.').trim_end_matches('.');
        if !pat.is_empty() && matches_domain_suffix_ci(clean_host, pat) {
            return true;
        }
    }
    false
}

fn split_rule_host_port(rule: &str) -> (&str, Option<u16>) {
    if let Some(rest) = rule.strip_prefix('[')
        && let Some((v6, tail)) = rest.split_once(']')
    {
        let port = tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
        return (v6, port);
    }
    if let Some((h, p)) = rule.rsplit_once(':')
        && !h.contains(':')
        && let Ok(port) = p.parse::<u16>()
    {
        return (h, Some(port));
    }
    (rule, None)
}

fn canonicalize_cidr(net_ip: IpAddr, prefix: u32) -> Option<(IpAddr, u32)> {
    match net_ip {
        IpAddr::V4(_) if prefix <= 32 => Some((net_ip, prefix)),
        IpAddr::V6(v6) if prefix <= 128 => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                prefix
                    .checked_sub(96)
                    .map(|v4_prefix| (IpAddr::V4(v4), v4_prefix))
            } else {
                Some((IpAddr::V6(v6), prefix))
            }
        }
        _ => None,
    }
}

fn ip_in_cidr(ip: IpAddr, net: IpAddr, prefix: u32) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) if prefix <= 32 => {
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            (u32::from(a) & mask) == (u32::from(b) & mask)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if prefix <= 128 => {
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix)
            };
            (u128::from(a) & mask) == (u128::from(b) & mask)
        }
        _ => false,
    }
}

fn read_env_ci(upper_key: &str, lower_key: &str) -> Option<String> {
    std::env::var(upper_key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var(lower_key)
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
}

fn connect_proxy_socket(
    proxy: &ProxyEndpoint,
    idle_timeout: Duration,
    cancel: &HttpCancel,
    connect_deadline: Option<Instant>,
    scope: &NetworkScope,
) -> Result<Option<(TimedSocket, SocketRegistration)>> {
    let proxy_addrs = resolve_proxy_addrs(proxy, cancel, connect_deadline, scope)?;
    let mut connected = None;
    let mut all_refused = true;
    let mut last_error = None;
    for addr in proxy_addrs {
        match connect_tcp(addr, cancel, connect_deadline) {
            Ok(tcp) => {
                connected = Some(tcp);
                break;
            }
            Err(err) => {
                if cancel.is_cancelled()
                    || matches!(
                        err.downcast_ref::<super::HttpClientError>(),
                        Some(super::HttpClientError::Cancelled | super::HttpClientError::Timeout)
                    )
                {
                    return Err(err);
                }
                let refused = err
                    .downcast_ref::<io::Error>()
                    .is_some_and(|ioe| ioe.kind() == io::ErrorKind::ConnectionRefused);
                if !refused {
                    all_refused = false;
                }
                last_error = Some(err);
            }
        }
    }
    let Some(tcp) = connected else {
        if proxy.is_loopback_host() && all_refused {
            log::debug!(
                "loopback system proxy {} refused connection; falling back to direct OS transport",
                proxy.redacted_string()
            );
            return Ok(None);
        }
        return Err(last_error.unwrap_or_else(|| anyhow!("no usable proxy addresses")))
            .context(HttpPhase::ProxyConnect);
    };
    let registration = cancel.register(&tcp)?;
    let handshake_end =
        Instant::now() + remaining_timeout(cancel, connect_deadline, CONNECT_TIMEOUT)?;
    let timeout = remaining_timeout(cancel, Some(handshake_end), idle_timeout)?;
    tcp.set_nodelay(true)?;
    tcp.set_read_timeout(Some(timeout))?;
    tcp.set_write_timeout(Some(timeout))?;
    let timed = TimedSocket::new(tcp, Some(handshake_end), idle_timeout, timeout);
    Ok(Some((timed, registration)))
}

/// Shared timing, cancellation, and policy options for proxy transport connections.
pub(crate) struct ProxyConnectOptions<'a> {
    pub(crate) idle_timeout: Duration,
    pub(crate) cancel: &'a HttpCancel,
    pub(crate) connect_deadline: Option<Instant>,
    pub(crate) body_deadline: Option<Instant>,
    pub(crate) scope: &'a NetworkScope,
}

pub(crate) fn connect_via_proxy(
    proxy: &ProxyEndpoint,
    target_host: &str,
    target_port: u16,
    opts: &ProxyConnectOptions<'_>,
) -> Result<Option<(TimedSocket, SocketRegistration)>> {
    let Some((mut timed, registration)) = connect_proxy_socket(
        proxy,
        opts.idle_timeout,
        opts.cancel,
        opts.connect_deadline,
        opts.scope,
    )?
    else {
        return Ok(None);
    };

    match proxy.proto {
        ProxyProto::HttpConnect => {
            handshake_http_connect(&mut timed, proxy, target_host, target_port, opts.cancel)
        }
        ProxyProto::Socks5 => {
            handshake_socks5(&mut timed, proxy, target_host, target_port, opts.cancel)
        }
    }
    .context(HttpPhase::ProxyConnect)?;
    timed.restore_deadline(opts.cancel, opts.body_deadline)?;
    Ok(Some((timed, registration)))
}

pub(super) fn connect_http_forward_proxy(
    proxy: &ProxyEndpoint,
    opts: &ProxyConnectOptions<'_>,
) -> Result<Option<(TimedSocket, SocketRegistration)>> {
    let Some((mut timed, registration)) = connect_proxy_socket(
        proxy,
        opts.idle_timeout,
        opts.cancel,
        opts.connect_deadline,
        opts.scope,
    )?
    else {
        return Ok(None);
    };
    timed.restore_deadline(opts.cancel, opts.body_deadline)?;
    Ok(Some((timed, registration)))
}

fn resolve_proxy_addrs(
    proxy: &ProxyEndpoint,
    cancel: &HttpCancel,
    connect_deadline: Option<Instant>,
    scope: &NetworkScope,
) -> Result<Vec<SocketAddr>> {
    if let Ok(ip) = proxy.host.parse::<IpAddr>() {
        if address_kind(ip) == AddressKind::Forbidden {
            bail!("proxy IP address is forbidden");
        }
        return Ok(vec![SocketAddr::new(ip, proxy.port)]);
    }
    let ips = super::dns::resolve_system(&proxy.host, cancel, connect_deadline, scope)?;
    let resolved: Vec<SocketAddr> = ips
        .into_iter()
        .take(16)
        .filter(|ip| {
            let ip = ip.to_canonical();
            address_kind(ip) != AddressKind::Forbidden
                && !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local())
        })
        .map(|ip| SocketAddr::new(ip, proxy.port))
        .collect();
    if resolved.is_empty() {
        bail!("proxy hostname resolved to no usable addresses");
    }
    Ok(resolved)
}

fn handshake_http_connect(
    stream: &mut TimedSocket,
    proxy: &ProxyEndpoint,
    target_host: &str,
    target_port: u16,
    cancel: &HttpCancel,
) -> Result<()> {
    let authority = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };
    let mut req = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\n"
    );
    if let Some(auth) = &proxy.auth {
        req.push_str("Proxy-Authorization: ");
        req.push_str(&basic_proxy_auth_header(auth));
        req.push_str("\r\n");
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    // Peek chunks and consume only up to `\r\n\r\n` so zero tunneled TLS/payload
    // bytes are ever read ahead of the inner transport without 1-byte syscalls.
    let mut buf = Vec::with_capacity(256);
    let mut window = [0u8; 3 + 1024];
    while !buf.ends_with(b"\r\n\r\n") {
        if cancel.is_cancelled() {
            return Err(anyhow::Error::new(super::HttpClientError::Cancelled));
        }
        if buf.len() >= MAX_CONNECT_HEADER_BYTES {
            bail!("HTTP CONNECT proxy response header exceeds 16 KiB");
        }
        let overlap = buf.len().min(3);
        let max_peek = (MAX_CONNECT_HEADER_BYTES - buf.len()).min(1024);
        let n = stream.peek(&mut window[overlap..overlap + max_peek])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "HTTP CONNECT proxy closed connection before response header",
            )
            .into());
        }
        window[..overlap].copy_from_slice(&buf[buf.len() - overlap..]);
        let consume = window[..overlap + n]
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map_or(n, |pos| pos + 4 - overlap);
        let start = buf.len();
        buf.resize(start + consume, 0);
        stream.read_exact(&mut buf[start..])?;
    }
    let status_line_end = buf
        .windows(2)
        .position(|w| w == b"\r\n")
        .unwrap_or(buf.len());
    let status_line = std::str::from_utf8(&buf[..status_line_end])
        .map_err(|_| anyhow!("invalid UTF-8 in HTTP CONNECT status line"))?;
    let mut parts = status_line.split_whitespace();
    let proto = parts.next().unwrap_or("");
    let code: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("malformed HTTP CONNECT status line"))?;
    if !proto.starts_with("HTTP/1.") {
        bail!("malformed HTTP CONNECT status line");
    }
    if !(200..300).contains(&code) {
        return Err(anyhow::Error::new(HttpConnectRejected { status: code }));
    }
    Ok(())
}

fn handshake_socks5(
    stream: &mut TimedSocket,
    proxy: &ProxyEndpoint,
    target_host: &str,
    target_port: u16,
    cancel: &HttpCancel,
) -> Result<()> {
    if let Some(auth) = &proxy.auth {
        stream.write_all(&[0x05, 0x02, 0x00, 0x02])?;
        stream.flush()?;
        let mut choice = [0u8; 2];
        stream.read_exact(&mut choice)?;
        if choice[0] != 0x05 {
            bail!("invalid SOCKS5 greeting version: {}", choice[0]);
        }
        match choice[1] {
            0x00 => {}
            0x02 => {
                let ub = auth.username.as_bytes();
                let pb = auth.password.as_bytes();
                let mut pkt = Vec::with_capacity(3 + ub.len() + pb.len());
                pkt.push(0x01);
                pkt.push(ub.len() as u8);
                pkt.extend_from_slice(ub);
                pkt.push(pb.len() as u8);
                pkt.extend_from_slice(pb);
                stream.write_all(&pkt)?;
                stream.flush()?;
                let mut auth_rep = [0u8; 2];
                stream.read_exact(&mut auth_rep)?;
                if auth_rep[0] != 0x01 || auth_rep[1] != 0x00 {
                    bail!("SOCKS5 proxy authentication rejected");
                }
            }
            _ => bail!("SOCKS5 proxy offered no acceptable auth method"),
        }
    } else {
        stream.write_all(&[0x05, 0x01, 0x00])?;
        stream.flush()?;
        let mut choice = [0u8; 2];
        stream.read_exact(&mut choice)?;
        if choice != [0x05, 0x00] {
            bail!("SOCKS5 proxy requires authentication or returned bad greeting");
        }
    }

    if cancel.is_cancelled() {
        return Err(anyhow::Error::new(super::HttpClientError::Cancelled));
    }

    let mut req = Vec::with_capacity(7 + target_host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(v4) = target_host.parse::<Ipv4Addr>() {
        req.push(0x01);
        req.extend_from_slice(&v4.octets());
    } else if let Ok(v6) = target_host.parse::<Ipv6Addr>() {
        req.push(0x04);
        req.extend_from_slice(&v6.octets());
    } else {
        let hb = target_host.trim_end_matches('.').as_bytes();
        if hb.is_empty() || hb.len() > 255 {
            bail!("SOCKS5 target domain length out of range");
        }
        // `ATYP = 0x03` (`SOCKS5h`) forwards the raw domain name to the proxy so
        // local Fake-IP DNS is bypassed and proxy domain routing rules apply.
        req.push(0x03);
        req.push(hb.len() as u8);
        req.extend_from_slice(hb);
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    stream.write_all(&req)?;
    stream.flush()?;

    let mut head = [0u8; 4];
    stream.read_exact(&mut head)?;
    if head[0] != 0x05 {
        bail!("invalid SOCKS5 CONNECT reply version");
    }
    if head[1] != 0x00 {
        // RFC 1928 §6 exposes transport failures as reply codes, not socket errors.
        let kind = match head[1] {
            0x03 => io::ErrorKind::NetworkUnreachable,
            0x04 => io::ErrorKind::HostUnreachable,
            0x05 => io::ErrorKind::ConnectionRefused,
            0x06 => io::ErrorKind::TimedOut,
            code => bail!("SOCKS5 CONNECT failed with reply code 0x{code:02x}"),
        };
        return Err(io::Error::from(kind).into());
    }
    match head[3] {
        0x01 => {
            let mut tail = [0u8; 6];
            stream.read_exact(&mut tail)?;
        }
        0x04 => {
            let mut tail = [0u8; 18];
            stream.read_exact(&mut tail)?;
        }
        0x03 => {
            let mut dlen = [0u8; 1];
            stream.read_exact(&mut dlen)?;
            let mut tail = vec![0u8; usize::from(dlen[0]) + 2];
            stream.read_exact(&mut tail)?;
        }
        other => bail!("SOCKS5 reply returned unknown ATYP 0x{other:02x}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
