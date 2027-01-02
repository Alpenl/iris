//! Zero-configuration OS-following `HTTP CONNECT` and `SOCKS5`/`SOCKS5h` proxy
//! tunneling, environment and desktop discovery, and private/loopback/`NO_PROXY` bypass.

mod os_probe;

use os_probe::probe_os_system_proxy;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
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
    crate::net::http_auth::encode_basic_bytes(auth.username.as_bytes(), auth.password.as_bytes())
}

const MAX_CONNECT_HEADER_BYTES: usize = 16 * 1024;
const OS_PROXY_CACHE_TTL: Duration = Duration::from_secs(15);
const OS_PROXY_TIMEOUT_BACKOFF: Duration = Duration::from_secs(5);
const SINGLEFLIGHT_WAIT_SLICE: Duration = Duration::from_millis(25);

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

impl Drop for ProxyAuth {
    fn drop(&mut self) {
        crate::text::zeroize_string(&mut self.password);
    }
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
        let auth = if self.auth.is_some() { "***@" } else { "" };
        if self.host.contains(':') && !self.host.starts_with('[') {
            format!("{scheme}://{auth}[{}]:{}", self.host, self.port)
        } else {
            format!("{scheme}://{auth}{}:{}", self.host, self.port)
        }
    }

    pub(crate) fn is_loopback_host(&self) -> bool {
        self.host.parse::<IpAddr>().map_or_else(
            |_| self.host.eq_ignore_ascii_case("localhost"),
            |ip| address_kind(ip) == AddressKind::Loopback,
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct OsProxySnapshot {
    https: Option<ProxyEndpoint>,
    http: Option<ProxyEndpoint>,
    socks: Option<ProxyEndpoint>,
    no_proxy: String,
}

struct ProxyInner {
    os_cache: Option<(Instant, Arc<OsProxySnapshot>)>,
    override_endpoint: Option<Option<ProxyEndpoint>>,
    probing: bool,
}

struct ProxyState {
    inner: Mutex<ProxyInner>,
    probe_done: Condvar,
}

impl ProxyState {
    const fn new() -> Self {
        Self {
            inner: Mutex::new(ProxyInner {
                os_cache: None,
                override_endpoint: None,
                probing: false,
            }),
            probe_done: Condvar::new(),
        }
    }

    #[cfg(test)]
    fn resolve_for_url(&self, url: &Url) -> Option<ProxyEndpoint> {
        self.resolve_for_url_with_cancel(url, &HttpCancel::default(), None)
            .ok()
            .flatten()
    }

    fn resolve_for_url_with_cancel(
        &self,
        url: &Url,
        cancel: &HttpCancel,
        deadline: Option<Instant>,
    ) -> Result<Option<ProxyEndpoint>> {
        if cancel.is_cancelled() {
            return Err(super::HttpClientError::Cancelled.into());
        }
        let Some(raw_host) = url.host_str() else {
            return Ok(None);
        };
        let host = raw_host.trim_start_matches('[').trim_end_matches(']');
        let port = url.port_or_known_default().unwrap_or(80);
        if is_always_direct_target(host) {
            return Ok(None);
        }
        let explicit = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .override_endpoint
            .clone();
        if let Some(ovr) = explicit {
            return Ok(ovr);
        }
        self.resolve_system_proxy(url.scheme(), host, port, cancel, deadline)
    }

    fn resolve_system_proxy(
        &self,
        scheme: &str,
        host: &str,
        port: u16,
        cancel: &HttpCancel,
        deadline: Option<Instant>,
    ) -> Result<Option<ProxyEndpoint>> {
        if let Some(env_no_proxy) = read_env_ci("NO_PROXY")
            && matches_no_proxy_rules(host, port, &env_no_proxy)
        {
            return Ok(None);
        }
        let is_secure = matches!(scheme, "https" | "wss");
        let env_keys: &[&str] = if is_secure {
            &["HTTPS_PROXY", "ALL_PROXY", "HTTP_PROXY"]
        } else {
            &["HTTP_PROXY", "ALL_PROXY"]
        };
        for &key in env_keys {
            if let Some(ep) = read_env_ci(key).and_then(|val| parse_proxy_endpoint(&val)) {
                return Ok(Some(ep));
            }
        }
        let os_snap = self.cached_os_proxy_with(cancel, deadline, probe_os_system_proxy)?;
        if matches_no_proxy_rules(host, port, &os_snap.no_proxy) {
            return Ok(None);
        }
        Ok(if is_secure {
            os_snap
                .https
                .clone()
                .or_else(|| os_snap.socks.clone())
                .or_else(|| os_snap.http.clone())
        } else {
            os_snap.http.clone().or_else(|| os_snap.socks.clone())
        })
    }

    fn cached_os_proxy_with(
        &self,
        cancel: &HttpCancel,
        deadline: Option<Instant>,
        probe: impl FnOnce(&HttpCancel, Option<Instant>) -> os_probe::OsProbeOutcome,
    ) -> Result<Arc<OsProxySnapshot>> {
        loop {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((expires, snap)) = guard.os_cache.as_ref()
                && Instant::now() < *expires
            {
                return Ok(Arc::clone(snap));
            }
            if cancel.is_cancelled() {
                return Err(super::HttpClientError::Cancelled.into());
            }
            if let Some(limit) = deadline
                && Instant::now() >= limit
            {
                return Err(super::HttpClientError::Timeout.into());
            }
            if !guard.probing {
                // Singleflight: release mutex before executing OS probe so concurrent
                // callers remain cancellable and bounded by their own deadlines.
                guard.probing = true;
                drop(guard);
                break;
            }
            let slice = deadline.map_or(SINGLEFLIGHT_WAIT_SLICE, |limit| {
                limit
                    .saturating_duration_since(Instant::now())
                    .min(SINGLEFLIGHT_WAIT_SLICE)
            });
            if slice.is_zero() {
                return Err(super::HttpClientError::Timeout.into());
            }
            let (next_guard, _) = self
                .probe_done
                .wait_timeout(guard, slice)
                .unwrap_or_else(PoisonError::into_inner);
            drop(next_guard);
        }

        struct ProbeGuard<'a> {
            state: &'a ProxyState,
            completed: bool,
        }
        impl Drop for ProbeGuard<'_> {
            fn drop(&mut self) {
                if !self.completed {
                    let mut guard = self
                        .state
                        .inner
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    guard.probing = false;
                    self.state.probe_done.notify_all();
                }
            }
        }
        let mut probe_guard = ProbeGuard {
            state: self,
            completed: false,
        };

        let outcome = probe(cancel, deadline);
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.probing = false;
        probe_guard.completed = true;
        let result = match outcome {
            os_probe::OsProbeOutcome::Ready(fresh) => {
                guard.os_cache = Some((Instant::now() + OS_PROXY_CACHE_TTL, Arc::clone(&fresh)));
                Ok(fresh)
            }
            os_probe::OsProbeOutcome::TimedOut => {
                if deadline.is_some_and(|limit| Instant::now() >= limit) {
                    Err(super::HttpClientError::Timeout.into())
                } else {
                    let fallback = Arc::new(OsProxySnapshot::default());
                    guard.os_cache = Some((
                        Instant::now() + OS_PROXY_TIMEOUT_BACKOFF,
                        Arc::clone(&fallback),
                    ));
                    Ok(fallback)
                }
            }
            os_probe::OsProbeOutcome::Cancelled => Err(super::HttpClientError::Cancelled.into()),
        };
        self.probe_done.notify_all();
        result
    }
}

static DEFAULT_PROXY: ProxyState = ProxyState::new();

pub(crate) fn resolve_for_url_with_cancel(
    url: &Url,
    cancel: &HttpCancel,
    deadline: Option<Instant>,
) -> Result<Option<ProxyEndpoint>> {
    DEFAULT_PROXY.resolve_for_url_with_cancel(url, cancel, deadline)
}

/// Resolves the comparable proxy routing key for `url`, respecting caller bypass.
pub fn route_key_for_url(url: &Url, bypass_proxy: bool) -> ProxyRouteKey {
    if bypass_proxy {
        ProxyRouteKey::direct()
    } else {
        ProxyRouteKey(
            DEFAULT_PROXY
                .resolve_for_url_with_cancel(url, &HttpCancel::default(), None)
                .ok()
                .flatten(),
        )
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
        Host::Ipv4(v4) if address_kind(IpAddr::V4(v4)) != AddressKind::Forbidden => v4.to_string(),
        Host::Ipv6(v6)
            if address_kind(IpAddr::V6(v6).to_canonical()) != AddressKind::Forbidden
                && !v6.is_unicast_link_local() =>
        {
            v6.to_string()
        }
        Host::Domain(d) => {
            let clean = d.trim_end_matches('.').to_ascii_lowercase();
            if clean.is_empty() || clean.len() > 253 {
                return None;
            }
            clean
        }
        _ => return None,
    };
    let auth = if !parsed.username().is_empty() || parsed.password().is_some() {
        let decode = |s| {
            let text = percent_decode_str(s).decode_utf8().ok()?.into_owned();
            (text.len() <= 255 && !text.bytes().any(|b| b < 0x20 || b == 0x7f)).then_some(text)
        };
        Some(ProxyAuth {
            username: decode(parsed.username())?,
            password: decode(parsed.password().unwrap_or_default())?,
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
    ends_with_ci(host, pat)
        && (host.len() == pat.len() || host.as_bytes()[host.len() - pat.len() - 1] == b'.')
}

#[inline]
fn may_be_ip_literal(host: &str) -> bool {
    host.as_bytes().first().is_some_and(u8::is_ascii_digit) || host.as_bytes().contains(&b':')
}

pub(crate) fn is_always_direct_target(host: &str) -> bool {
    const SUFFIXES: &[&str] = &[".localhost", ".local", ".lan", ".internal", ".home.arpa"];
    let clean = host.trim_end_matches('.');
    if clean.is_empty() {
        return true;
    }
    if may_be_ip_literal(clean)
        && let Ok(ip) = clean.parse::<IpAddr>()
    {
        return address_kind(ip) != AddressKind::Public;
    }
    !clean.as_bytes().contains(&b'.') || SUFFIXES.iter().any(|s| ends_with_ci(clean, s))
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
    let host_ip = may_be_ip_literal(clean_host)
        .then(|| {
            clean_host
                .parse::<IpAddr>()
                .ok()
                .map(|ip| ip.to_canonical())
        })
        .flatten();
    let host_has_dot = clean_host.as_bytes().contains(&b'.');
    for rule in no_proxy
        .split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace())
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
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
        if rule_port.is_some_and(|rp| rp != port) {
            continue;
        }
        if let Some(ip) = host_ip
            && may_be_ip_literal(rule_host)
            && rule_host
                .parse::<IpAddr>()
                .is_ok_and(|rip| rip.to_canonical() == ip)
        {
            return true;
        }
        let matched = if let Some(raw) = rule_host
            .strip_prefix("*.")
            .or(Some(rule_host))
            .filter(|s| !s.contains('*'))
        {
            let pat = raw.trim_matches('.');
            !pat.is_empty() && matches_domain_suffix_ci(clean_host, pat)
        } else {
            let pat = rule_host.trim_end_matches('.');
            !pat.is_empty() && wildcard_match_ci(pat.as_bytes(), clean_host.as_bytes())
        };
        if matched {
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
            let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
            (u32::from(a) & mask) == (u32::from(b) & mask)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if prefix <= 128 => {
            let mask = u128::MAX.checked_shl(128 - prefix).unwrap_or(0);
            (u128::from(a) & mask) == (u128::from(b) & mask)
        }
        _ => false,
    }
}

fn read_env_ci(upper_key: &str) -> Option<String> {
    [upper_key, &upper_key.to_ascii_lowercase()]
        .into_iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
}

/// Shared timing, cancellation, and policy options for proxy transport connections.
pub(crate) struct ProxyConnectOptions<'a> {
    pub(crate) idle_timeout: Duration,
    pub(crate) cancel: &'a HttpCancel,
    pub(crate) connect_deadline: Option<Instant>,
    pub(crate) body_deadline: Option<Instant>,
    pub(crate) scope: &'a NetworkScope,
}

fn connect_proxy_with(
    proxy: &ProxyEndpoint,
    opts: &ProxyConnectOptions<'_>,
    handshake: impl FnOnce(&mut TimedSocket) -> Result<()>,
) -> Result<Option<(TimedSocket, SocketRegistration)>> {
    let (mut connected, mut all_refused, mut last_error) = (None, true, None);
    for addr in resolve_proxy_addrs(proxy, opts.cancel, opts.connect_deadline, opts.scope)? {
        match connect_tcp(addr, opts.cancel, opts.connect_deadline) {
            Ok(tcp) => {
                connected = Some(tcp);
                break;
            }
            Err(err) => {
                if opts.cancel.is_cancelled()
                    || matches!(
                        err.downcast_ref::<super::HttpClientError>(),
                        Some(super::HttpClientError::Cancelled | super::HttpClientError::Timeout)
                    )
                {
                    return Err(err);
                }
                all_refused &= err
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::ConnectionRefused);
                last_error = Some(err);
            }
        }
    }
    let Some(tcp) = connected else {
        if proxy.is_loopback_host() && all_refused {
            log::debug!(
                "loopback system proxy {} refused; using direct transport",
                proxy.redacted_string()
            );
            return Ok(None);
        }
        return Err(last_error.unwrap_or_else(|| anyhow!("no usable proxy addresses")))
            .context(HttpPhase::ProxyConnect);
    };
    let reg = opts.cancel.register(&tcp)?;
    let end =
        Instant::now() + remaining_timeout(opts.cancel, opts.connect_deadline, CONNECT_TIMEOUT)?;
    let timeout = remaining_timeout(opts.cancel, Some(end), opts.idle_timeout)?;
    let mut timed = TimedSocket::from_connected(
        tcp,
        Some(end),
        opts.idle_timeout,
        timeout,
        Some(opts.cancel.clone()),
    )?;
    handshake(&mut timed)?;
    timed.restore_deadline(opts.cancel, opts.body_deadline)?;
    Ok(Some((timed, reg)))
}

pub(crate) fn connect_via_proxy(
    proxy: &ProxyEndpoint,
    target_host: &str,
    target_port: u16,
    opts: &ProxyConnectOptions<'_>,
) -> Result<Option<(TimedSocket, SocketRegistration)>> {
    connect_proxy_with(proxy, opts, |timed| {
        match proxy.proto {
            ProxyProto::HttpConnect => {
                handshake_http_connect(timed, proxy, target_host, target_port, opts.cancel)
            }
            ProxyProto::Socks5 => {
                handshake_socks5(timed, proxy, target_host, target_port, opts.cancel)
            }
        }
        .context(HttpPhase::ProxyConnect)
    })
}

pub(super) fn connect_http_forward_proxy(
    proxy: &ProxyEndpoint,
    opts: &ProxyConnectOptions<'_>,
) -> Result<Option<(TimedSocket, SocketRegistration)>> {
    connect_proxy_with(proxy, opts, |_| Ok(()))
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
        let mut hdr = basic_proxy_auth_header(auth);
        req.push_str("Proxy-Authorization: ");
        req.push_str(&hdr);
        req.push_str("\r\n");
        crate::text::zeroize_string(&mut hdr);
    }
    req.push_str("\r\n");
    let mut req_bytes = req.into_bytes();
    let write_res = stream.write_all(&req_bytes);
    crate::text::zeroize_bytes(&mut req_bytes);
    write_res?;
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
        let consume = memchr::memmem::find(&window[..overlap + n], b"\r\n\r\n")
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
    let greeting: &[u8] = if proxy.auth.is_some() {
        &[0x05, 0x02, 0x00, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };
    stream.write_all(greeting)?;
    stream.flush()?;
    let mut choice = [0u8; 2];
    stream.read_exact(&mut choice)?;
    if choice[0] != 0x05 {
        bail!("invalid SOCKS5 greeting version: {}", choice[0]);
    }
    match (choice[1], &proxy.auth) {
        (0x00, _) => {}
        (0x02, Some(auth)) => {
            let (ub, pb) = (auth.username.as_bytes(), auth.password.as_bytes());
            let mut pkt = Vec::with_capacity(3 + ub.len() + pb.len());
            pkt.extend_from_slice(&[0x01, ub.len() as u8]);
            pkt.extend_from_slice(ub);
            pkt.push(pb.len() as u8);
            pkt.extend_from_slice(pb);
            let write_res = stream.write_all(&pkt);
            crate::text::zeroize_bytes(&mut pkt);
            write_res?;
            stream.flush()?;
            let mut rep = [0u8; 2];
            stream.read_exact(&mut rep)?;
            if rep != [0x01, 0x00] {
                bail!("SOCKS5 proxy authentication rejected");
            }
        }
        _ => bail!("SOCKS5 proxy offered no acceptable auth method"),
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
        req.extend_from_slice(&[0x03, hb.len() as u8]);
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
    let drain_len = match head[3] {
        0x01 => 6,
        0x04 => 18,
        0x03 => {
            let mut dlen = [0u8; 1];
            stream.read_exact(&mut dlen)?;
            usize::from(dlen[0]) + 2
        }
        other => bail!("SOCKS5 reply returned unknown ATYP 0x{other:02x}"),
    };
    let mut tail = [0u8; 257];
    stream.read_exact(&mut tail[..drain_len])?;
    Ok(())
}

#[cfg(test)]
mod tests;
