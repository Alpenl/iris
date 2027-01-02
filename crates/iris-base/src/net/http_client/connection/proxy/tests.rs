use super::{
    DEFAULT_PROXY, ProxyConnectOptions, ProxyEndpoint, ProxyProto, ProxyState, connect_via_proxy,
    matches_no_proxy, parse_proxy_endpoint,
};
use crate::net::http_client::{HttpCancel, NetworkScope, Transport, connect_transport};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use url::Url;

static SERIAL_PROXY_TESTS: Mutex<()> = Mutex::new(());

impl ProxyEndpoint {
    fn canonical_string(&self) -> String {
        let scheme = match self.proto {
            ProxyProto::HttpConnect => "http",
            ProxyProto::Socks5 => "socks5",
        };
        let host_fmt = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match &self.auth {
            Some(auth) if !auth.password.is_empty() => {
                format!(
                    "{scheme}://{}:{}@{host_fmt}:{}",
                    auth.username, auth.password, self.port
                )
            }
            Some(auth) => format!("{scheme}://{}@{host_fmt}:{}", auth.username, self.port),
            None => format!("{scheme}://{host_fmt}:{}", self.port),
        }
    }
}

impl ProxyState {
    fn set_test_endpoint(&self, endpoint: Option<ProxyEndpoint>) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.override_endpoint = Some(endpoint);
        guard.os_cache = None;
    }
}

fn set_test_proxy(raw: Option<&str>) {
    let ep = raw.and_then(parse_proxy_endpoint);
    let mut guard = DEFAULT_PROXY
        .inner
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard.override_endpoint = if raw.is_some() { Some(ep) } else { None };
    guard.os_cache = None;
}

fn serial_proxy_guard() -> (std::sync::MutexGuard<'static, ()>, ProxyReset) {
    (
        SERIAL_PROXY_TESTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
        ProxyReset,
    )
}

fn loopback() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}

fn read_http_head(sock: &mut impl Read) -> String {
    let mut req = Vec::new();
    let mut b = [0u8; 1];
    while !req.ends_with(b"\r\n\r\n") {
        sock.read_exact(&mut b).unwrap();
        req.push(b[0]);
    }
    String::from_utf8(req).unwrap()
}

fn connect_proxy(
    ep: &ProxyEndpoint,
    host: &str,
    port: u16,
    url: &str,
    secs: u64,
) -> anyhow::Result<Option<(super::TimedSocket, super::SocketRegistration)>> {
    let cancel = HttpCancel::default();
    let deadline = Some(Instant::now() + Duration::from_secs(secs));
    let scope = NetworkScope::new(Url::parse(url).unwrap());
    connect_via_proxy(
        ep,
        host,
        port,
        &ProxyConnectOptions {
            idle_timeout: Duration::from_secs(secs),
            cancel: &cancel,
            connect_deadline: deadline,
            body_deadline: deadline,
            scope: &scope,
        },
    )
}

fn connect_with_dns(
    url: &Url,
    scope: &NetworkScope,
    deadline: Option<Instant>,
    options: super::super::ConnectOptions,
    resolve: impl Fn(&str) -> anyhow::Result<Vec<IpAddr>>,
) -> anyhow::Result<(
    Transport,
    super::SocketRegistration,
    super::super::HttpProxyMode,
)> {
    super::super::connect_authorized_with_resolver(
        url,
        scope,
        &HttpCancel::default(),
        deadline,
        options,
        &|host, _, _, _| resolve(host),
    )
}

fn url(raw: &str) -> Url {
    Url::parse(raw).unwrap()
}

fn ep(raw: &str) -> ProxyEndpoint {
    parse_proxy_endpoint(raw).unwrap()
}

fn default_connect_opts() -> super::super::ConnectOptions {
    super::super::ConnectOptions {
        negotiate_tls: true,
        allow_http_forward_proxy: false,
    }
}

#[test]
fn parses_normalizes_and_redacts_http_and_socks5_proxy_urls() {
    for (raw, want) in [
        ("127.0.0.1:7890", "http://127.0.0.1:7890"),
        ("http://proxy.corp", "http://proxy.corp:80"),
        ("http://proxy.corp:80", "http://proxy.corp:80"),
        ("socks5h://127.0.0.1:7891/", "socks5://127.0.0.1:7891"),
    ] {
        assert_eq!(ep(raw).canonical_string(), want);
    }
    assert!(parse_proxy_endpoint("socks5://proxy.corp").is_none());
    let s = ep("socks5://alice:s3cret@192.168.1.2:1080");
    assert_eq!(
        (s.proto, s.host.as_str(), s.port),
        (ProxyProto::Socks5, "192.168.1.2", 1080)
    );
    assert_eq!(
        ep("http://alice:s3cret@127.0.0.1:7890").redacted_string(),
        "http://***@127.0.0.1:7890"
    );
    for bad in [
        "",
        "ftp://127.0.0.1:7890",
        "http://198.18.0.1:7890",
        "http://0.0.0.0:7890",
        "http://169.254.169.254:80",
        "http://127.0.0.1:0",
        "http://127.0.0.1:7890/pac",
        "http://127.0.0.1:7890?x=1",
        "http://al\u{202e}ice:secret@proxy.example:8080",
        "http://al%E2%80%AEice:secret@proxy.example:8080",
    ] {
        assert!(
            parse_proxy_endpoint(bad).is_none(),
            "expected {bad} to fail"
        );
    }
}

#[test]
fn no_proxy_and_private_targets_always_bypass_proxy() {
    for (host, port) in [
        ("localhost", 8080),
        ("api.localhost", 8080),
        ("nas.local", 5005),
        ("router.lan", 80),
        ("127.0.0.1", 8080),
        ("192.168.1.50", 8096),
        ("10.0.0.8", 443),
        ("100.64.1.9", 443),
        ("::1", 8080),
        ("intranet", 80),
    ] {
        assert!(
            matches_no_proxy(host, port, ""),
            "expected {host} to bypass"
        );
    }
    let rules = ".corp.example, 203.0.114.0/24, exact.org:8443";
    for (host, port, expected) in [
        ("git.corp.example", 443, true),
        ("corp.example", 80, true),
        ("203.0.114.42", 443, true),
        ("203.0.115.1", 443, false),
        ("exact.org", 8443, true),
        ("exact.org", 443, false),
        ("www.youtube.com", 443, false),
    ] {
        assert_eq!(matches_no_proxy(host, port, rules), expected);
    }
    let state = ProxyState::new();
    state.set_test_endpoint(Some(ep("http://127.0.0.1:7890")));
    for (raw, proxied) in [
        ("https://www.youtube.com/watch?v=1", true),
        ("http://192.168.1.88:3000/streams/1", false),
        ("http://127.0.0.1:19000/vtt", false),
    ] {
        assert_eq!(state.resolve_for_url(&url(raw)).is_some(), proxied);
    }
}

#[test]
fn http_connect_tunnel_preserves_domain_strips_proxy_auth_and_blocks_private_redirect() {
    let _guard = serial_proxy_guard();
    let (listener, proxy_addr) = loopback();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let hdr = read_http_head(&mut sock);
        assert!(hdr.starts_with("CONNECT media.youtube.example:8080 HTTP/1.1\r\n"));
        assert!(hdr.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
        sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .unwrap();
        let inner = read_http_head(&mut sock);
        assert!(inner.starts_with("GET /manifest.json HTTP/1.1\r\n"));
        assert!(!inner.to_ascii_lowercase().contains("proxy-authorization"));
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
            .unwrap();
    });
    set_test_proxy(Some(&format!(
        "http://user:pass@127.0.0.1:{}",
        proxy_addr.port()
    )));
    let target = url("http://media.youtube.example:8080/manifest.json");
    let scope = NetworkScope::new(target.clone());
    let cancel = HttpCancel::default();
    let (mut transport, _reg) = connect_transport(
        &target,
        &scope,
        &cancel,
        Some(Instant::now() + Duration::from_secs(5)),
    )
    .unwrap();
    assert!(matches!(transport, Transport::Plain(_)));
    transport
        .write_all(b"GET /manifest.json HTTP/1.1\r\nHost: media.youtube.example:8080\r\n\r\n")
        .unwrap();
    let mut resp = String::new();
    transport.read_to_string(&mut resp).unwrap();
    assert!(resp.ends_with("OK"));
    assert!(
        connect_transport(
            &url("http://127.0.0.1:8080/admin"),
            &scope,
            &cancel,
            Some(Instant::now() + Duration::from_secs(2)),
        )
        .is_err()
    );
    server.join().unwrap();
}

#[test]
fn closed_loopback_proxy_returns_none_for_direct_fallback_while_active_rejection_fails_closed() {
    let (closed_listener, closed_addr) = loopback();
    drop(closed_listener);
    let closed_ep = ep(&format!("http://{closed_addr}"));
    assert!(
        connect_proxy(
            &closed_ep,
            "api.bilibili.com",
            443,
            "https://api.bilibili.com/",
            3
        )
        .unwrap()
        .is_none()
    );

    let (reject_listener, reject_addr) = loopback();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = reject_listener.accept().unwrap();
        let _ = read_http_head(&mut sock);
        sock.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
    });
    let reject_ep = ep(&format!("http://{reject_addr}"));
    assert!(
        connect_proxy(
            &reject_ep,
            "api.bilibili.com",
            443,
            "https://api.bilibili.com/",
            3
        )
        .is_err()
    );
    server.join().unwrap();
}

#[test]
fn socks5h_tunnel_sends_domain_atyp_03_with_rfc1929_auth_without_local_dns() {
    let (listener, proxy_addr) = loopback();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let (mut greeting, mut auth_pkt) = ([0u8; 4], [0u8; 10]);
        sock.read_exact(&mut greeting).unwrap();
        assert_eq!(greeting, [0x05, 0x02, 0x00, 0x02]);
        sock.write_all(&[0x05, 0x02]).unwrap();
        sock.read_exact(&mut auth_pkt).unwrap();
        assert_eq!(&auth_pkt, b"\x01\x04iris\x03key");
        sock.write_all(&[0x01, 0x00]).unwrap();
        let domain = b"unresolvable.invalid";
        let mut cmd = vec![0u8; 5 + domain.len() + 2];
        sock.read_exact(&mut cmd).unwrap();
        assert_eq!(&cmd[..5], &[0x05, 0x01, 0x00, 0x03, domain.len() as u8]);
        assert_eq!(&cmd[5..5 + domain.len()], domain);
        assert_eq!(&cmd[5 + domain.len()..], &443u16.to_be_bytes());
        sock.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .unwrap();
        sock.write_all(b"TUNNELED").unwrap();
    });
    let proxy = ep(&format!("socks5h://iris:key@{proxy_addr}"));
    let (mut timed, _reg) = connect_proxy(
        &proxy,
        "unresolvable.invalid",
        443,
        "https://unresolvable.invalid/",
        5,
    )
    .unwrap()
    .unwrap();
    let mut out = Vec::new();
    timed.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"TUNNELED");
    server.join().unwrap();
}

use super::super::{ConnectionPolicy, HttpClientError, is_public_or_tun_domain_ip};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct PublicPolicy {
    cancel: HttpCancel,
    allowed: Option<SocketAddr>,
}

impl ConnectionPolicy for PublicPolicy {
    fn check_url(&self, _url: &Url) -> anyhow::Result<()> {
        Ok(())
    }

    fn check_address(&self, _url: &Url, addr: SocketAddr) -> anyhow::Result<()> {
        anyhow::ensure!(
            is_public_or_tun_domain_ip(addr.ip()) || self.allowed == Some(addr),
            "test policy denied address"
        );
        Ok(())
    }

    fn cancel(&self) -> &HttpCancel {
        &self.cancel
    }

    fn reserve_dns(&self) -> anyhow::Result<Box<dyn std::any::Any + Send + Sync>> {
        Ok(Box::new(()))
    }
}

struct ProxyReset;
impl Drop for ProxyReset {
    fn drop(&mut self) {
        set_test_proxy(None);
    }
}

fn public_scope(url: &Url) -> NetworkScope {
    NetworkScope::authorized(
        url.clone(),
        Arc::new(PublicPolicy {
            cancel: HttpCancel::default(),
            allowed: None,
        }),
    )
    .unwrap()
}

fn assert_no_connection(listener: &TcpListener) {
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn policy_proxy_denies_loopback_mixed_and_empty_dns_before_any_connection() {
    let _guard = serial_proxy_guard();
    for scheme in ["http", "socks5"] {
        for ips in [
            vec!["127.0.0.1"],
            vec!["93.184.216.34", "127.0.0.1"],
            vec!["93.184.216.34", "fe80::1"],
            vec![],
        ] {
            let (proxy, proxy_addr) = loopback();
            let (target, target_addr) = loopback();
            set_test_proxy(Some(&format!("{scheme}://{proxy_addr}")));
            let url =
                Url::parse(&format!("http://blocked.example:{}/", target_addr.port())).unwrap();
            let scope = public_scope(&url);
            let err = connect_with_dns(&url, &scope, None, default_connect_opts(), |host| {
                assert_eq!(host, "blocked.example");
                Ok(ips.iter().map(|ip| ip.parse().unwrap()).collect())
            })
            .err()
            .unwrap();
            assert_eq!(
                err.downcast_ref::<HttpClientError>(),
                Some(&HttpClientError::Denied)
            );
            assert_no_connection(&proxy);
            assert_no_connection(&target);
            assert!(scope.private_peers.get().is_none());
        }
    }
}

#[test]
fn policy_proxy_preserves_dns_errors_without_connecting() {
    let _guard = serial_proxy_guard();
    for scheme in ["http", "socks5"] {
        let (proxy, proxy_addr) = loopback();
        set_test_proxy(Some(&format!("{scheme}://{proxy_addr}")));
        let url = Url::parse("http://blocked.example:8080/").unwrap();
        let scope = public_scope(&url);
        let err = connect_with_dns(&url, &scope, None, default_connect_opts(), |_| {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "test DNS failure").into())
        })
        .err()
        .unwrap();
        assert!(err.downcast_ref::<HttpClientError>().is_none());
        assert_eq!(
            err.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_no_connection(&proxy);
    }
}

#[test]
fn policy_proxy_keeps_domain_and_unrestricted_proxy_skips_target_dns() {
    let _guard = serial_proxy_guard();
    for scheme in ["http", "socks5"] {
        for authorized in [true, false] {
            let (proxy, proxy_addr) = loopback();
            set_test_proxy(Some(&format!("{scheme}://{proxy_addr}")));
            let server = std::thread::spawn(move || {
                let (mut sock, _) = proxy.accept().unwrap();
                sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                if scheme == "http" {
                    assert!(
                        read_http_head(&mut sock)
                            .starts_with("CONNECT allowed.example:8080 HTTP/1.1\r\n")
                    );
                    sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .unwrap();
                } else {
                    let mut greeting = [0; 3];
                    sock.read_exact(&mut greeting).unwrap();
                    assert_eq!(greeting, [5, 1, 0]);
                    sock.write_all(&[5, 0]).unwrap();
                    let domain = b"allowed.example";
                    let mut req = vec![0; 5 + domain.len() + 2];
                    sock.read_exact(&mut req).unwrap();
                    assert_eq!(&req[..5], &[5, 1, 0, 3, domain.len() as u8]);
                    assert_eq!(&req[5..5 + domain.len()], domain);
                    assert_eq!(&req[5 + domain.len()..], &8080u16.to_be_bytes());
                    sock.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
                }
            });
            let url = Url::parse("http://allowed.example:8080/").unwrap();
            let scope = if authorized {
                public_scope(&url)
            } else {
                NetworkScope::new(url.clone())
            };
            let calls = Arc::new(AtomicUsize::new(0));
            let _connection = connect_with_dns(
                &url,
                &scope,
                Some(Instant::now() + Duration::from_secs(5)),
                default_connect_opts(),
                |_| {
                    assert!(authorized, "unrestricted proxy must not resolve target");
                    calls.fetch_add(1, Ordering::Relaxed);
                    Ok(vec!["93.184.216.34".parse().unwrap()])
                },
            )
            .unwrap();
            assert_eq!(calls.load(Ordering::Relaxed), usize::from(authorized));
            assert_eq!(scope.private_peers.get(), Some(&Vec::new()));
            server.join().unwrap();
        }
    }
}

#[test]
fn policy_proxy_fallback_reuses_checked_addresses() {
    let _guard = serial_proxy_guard();
    // Privileged port 1 avoids reuse by non-root parallel tests and normally has
    // no listener, so the proxy connection is refused immediately on macOS.
    set_test_proxy(Some("http://127.0.0.1:1"));
    let (target, addr) = loopback();
    let url = Url::parse(&format!("http://allowed.example:{}/", addr.port())).unwrap();
    let scope = NetworkScope::authorized(
        url.clone(),
        Arc::new(PublicPolicy {
            cancel: HttpCancel::default(),
            allowed: Some(addr),
        }),
    )
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let _connection = connect_with_dns(
        &url,
        &scope,
        Some(Instant::now() + Duration::from_secs(5)),
        default_connect_opts(),
        |_| {
            assert_eq!(calls.fetch_add(1, Ordering::Relaxed), 0);
            Ok(vec![addr.ip()])
        },
    )
    .unwrap();
    target.set_nonblocking(true).unwrap();
    let accept_deadline = Instant::now() + Duration::from_secs(1);
    let _accepted = loop {
        match target.accept() {
            Ok(accepted) => break accepted,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < accept_deadline,
                    "timed out waiting for the direct fallback connection"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(err) => panic!("accepting direct fallback connection: {err}"),
        }
    };
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(scope.private_peers.get(), Some(&vec![addr.ip()]));
}

#[test]
fn authorized_resolution_retains_direct_candidates_but_rejects_mixed_proxy_answers() {
    use super::super::resolve_authorized_addresses;
    let url = Url::parse("http://blocked.example:8080/").unwrap();
    let scope = public_scope(&url);
    let mixed = || {
        Ok(vec![
            "93.184.216.34".parse().unwrap(),
            "127.0.0.1".parse().unwrap(),
        ])
    };
    let direct =
        resolve_authorized_addresses(&url, &scope, "blocked.example", false, mixed).unwrap();
    assert_eq!(
        direct,
        vec!["93.184.216.34:8080".parse::<SocketAddr>().unwrap()]
    );
    let err =
        resolve_authorized_addresses(&url, &scope, "blocked.example", true, mixed).unwrap_err();
    assert_eq!(
        err.downcast_ref::<HttpClientError>(),
        Some(&HttpClientError::Denied)
    );
    let literal = resolve_authorized_addresses(&url, &scope, "93.184.216.34", true, || {
        panic!("literal must not resolve")
    })
    .unwrap();
    assert_eq!(literal, direct);
    for kind in [HttpClientError::Cancelled, HttpClientError::Timeout] {
        let err = resolve_authorized_addresses(&url, &scope, "blocked.example", true, || {
            Err(anyhow::Error::new(kind))
        })
        .unwrap_err();
        assert_eq!(err.downcast_ref::<HttpClientError>(), Some(&kind));
    }
    let err = resolve_authorized_addresses(&url, &scope, "blocked.example", true, || {
        Err(std::io::Error::other("DNS quota exhausted").into())
    })
    .unwrap_err();
    assert!(err.downcast_ref::<std::io::Error>().is_some());
}

#[test]
fn os_proxy_probe_singleflight_deduplicates_concurrent_cache_misses() {
    let state = Arc::new(ProxyState::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(std::sync::Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let state = state.clone();
        let calls = calls.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            state
                .cached_os_proxy_with(&HttpCancel::default(), None, |_, _| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(40));
                    super::os_probe::OsProbeOutcome::Ready(Arc::new(super::OsProxySnapshot {
                        http: parse_proxy_endpoint("http://proxy.corp"),
                        ..Default::default()
                    }))
                })
                .unwrap()
        }));
    }
    for h in handles {
        let snap = h.join().unwrap();
        assert_eq!(snap.http.as_ref().unwrap().port, 80);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn plain_http_falls_back_to_absolute_uri_proxy_forwarding_when_connect_is_rejected() {
    use crate::net::http_client::{Request, open_stream};
    use std::collections::BTreeMap;

    let _guard = serial_proxy_guard();
    let (listener, proxy_addr) = loopback();
    let server = std::thread::spawn(move || {
        // 1st connection: reject CONNECT :80 with 403 (typical Squid/corporate proxy).
        let (mut s1, _) = listener.accept().unwrap();
        assert!(read_http_head(&mut s1).starts_with("CONNECT media.corp.example:80 HTTP/1.1\r\n"));
        s1.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        drop(s1);

        // 2nd connection: accept RFC 9110 absolute-URI GET with Proxy-Authorization.
        let (mut s2, _) = listener.accept().unwrap();
        let s2_str = read_http_head(&mut s2);
        assert!(
            s2_str.starts_with("GET http://media.corp.example/clip.mp4?k=1 HTTP/1.1\r\n"),
            "unexpected forward-proxy request: {s2_str}"
        );
        assert!(s2_str.contains("Host: media.corp.example\r\n"));
        assert!(s2_str.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
        s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nHELLO")
            .unwrap();
    });

    set_test_proxy(Some(&format!("http://user:pass@{proxy_addr}")));
    let url = Url::parse("http://media.corp.example/clip.mp4?k=1").unwrap();
    let scope = NetworkScope::new(url.clone());
    let cancel = HttpCancel::default();
    let headers = BTreeMap::new();
    let mut stream = open_stream(
        Request {
            method: "GET",
            url,
            headers: &headers,
            body: None,
            range: None,
        },
        &scope,
        &cancel,
        Some(Instant::now() + Duration::from_secs(5)),
    )
    .unwrap();
    assert_eq!(stream.status, 200);
    let mut body = Vec::new();
    stream.body().read_to_end(&mut body).unwrap();
    assert_eq!(body, b"HELLO");
    server.join().unwrap();
}

#[test]
fn scutil_ipv6_literal_proxy_is_bracketed_and_parsed() {
    let scutil = "<dictionary> {\n  HTTPEnable : 1\n  HTTPProxy : ::1\n  HTTPPort : 7890\n  HTTPSEnable : 1\n  HTTPSProxy : fd00::1\n  HTTPSPort : 8443\n  SOCKSEnable : 1\n  SOCKSProxy : ::1\n  SOCKSPort : 7891\n  ExceptionsList : <array> {\n    0 : *.local\n    1 : 169.254/16\n  }\n}\n";
    let snap = super::os_probe::parse_macos_scutil_output(scutil);
    let (http, https, socks) = (snap.http.unwrap(), snap.https.unwrap(), snap.socks.unwrap());
    assert_eq!((http.host.as_str(), http.port), ("::1", 7890));
    assert_eq!((https.host.as_str(), https.port), ("fd00::1", 8443));
    assert_eq!(
        (socks.proto, socks.host.as_str(), socks.port),
        (ProxyProto::Socks5, "::1", 7891)
    );
    assert_eq!(snap.no_proxy, "*.local,169.254/16");
}

#[test]
fn socks5_only_exposes_transport_replies_as_io_failures() {
    use crate::net::http_client::HttpPhase;
    use std::io::{Error, ErrorKind};

    for (reply, expected) in [
        (0x02, None), // Request denied by proxy rules.
        (0x03, Some(ErrorKind::NetworkUnreachable)),
        (0x04, Some(ErrorKind::HostUnreachable)),
        (0x05, Some(ErrorKind::ConnectionRefused)),
        (0x06, Some(ErrorKind::TimedOut)),
        (0x07, None), // Unsupported command.
    ] {
        let (listener, addr) = loopback();
        let ep = parse_proxy_endpoint(&format!("socks5://{addr}")).unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            sock.read_exact(&mut [0; 3]).unwrap();
            sock.write_all(&[5, 0]).unwrap();
            sock.read_exact(&mut [0; 10]).unwrap();
            sock.write_all(&[5, reply, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
        });
        let error = connect_proxy(&ep, "93.184.216.34", 443, "https://93.184.216.34/", 5)
            .err()
            .unwrap();
        server.join().unwrap();
        assert_eq!(
            error.downcast_ref::<HttpPhase>(),
            Some(&HttpPhase::ProxyConnect)
        );
        assert_eq!(error.downcast_ref::<Error>().map(Error::kind), expected);
    }
}

#[test]
fn socks5_rfc1929_auth_rejects_invalid_subnegotiation_version() {
    let (listener, proxy_addr) = loopback();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut greeting = [0u8; 4];
        sock.read_exact(&mut greeting).unwrap();
        sock.write_all(&[0x05, 0x02]).unwrap();
        let mut auth_pkt = [0u8; 10];
        sock.read_exact(&mut auth_pkt).unwrap();
        // Wrong RFC 1929 version byte (0x05 instead of 0x01) even with status 0x00 must fail.
        sock.write_all(&[0x05, 0x00]).unwrap();
    });
    let ep = parse_proxy_endpoint(&format!("socks5h://iris:key@{proxy_addr}")).unwrap();
    assert!(connect_proxy(&ep, "example.com", 443, "https://example.com/", 5).is_err());
    server.join().unwrap();
}

#[test]
fn connect_http_transport_distinguishes_tunnel_route_from_loopback_proxy_direct_fallback() {
    use super::super::{ConnectOptions, HttpProxyMode, connect_http_transport};
    use super::route_key_for_url;

    let _guard = serial_proxy_guard();

    // 1. Live HTTP CONNECT tunnel must report `HttpProxyMode::Tunnel { route }` matching the proxy.
    let (proxy_listener, proxy_addr) = loopback();
    let proxy_thread = std::thread::spawn(move || {
        let (mut sock, _) = proxy_listener.accept().unwrap();
        let _ = read_http_head(&mut sock);
        sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .unwrap();
    });

    set_test_proxy(Some(&format!("http://{proxy_addr}")));
    let tunnel_url = Url::parse("http://media.example.com:8080/video.mp4").unwrap();
    let expected_route = route_key_for_url(&tunnel_url, false);
    assert!(!expected_route.is_direct());
    let cancel = HttpCancel::default();
    let (_transport, _reg, tunnel_mode) = connect_http_transport(
        &tunnel_url,
        &NetworkScope::new(tunnel_url.clone()),
        &cancel,
        Some(Instant::now() + Duration::from_secs(5)),
    )
    .unwrap();
    assert_eq!(
        tunnel_mode,
        HttpProxyMode::Tunnel {
            route: expected_route
        }
    );
    proxy_thread.join().unwrap();

    // 2. Closed loopback proxy falls back to direct TCP and MUST report `HttpProxyMode::Direct`
    //    so callers record the direct `peer_addr` and never poison the proxy pool key.
    let (closed_listener, closed_addr) = loopback();
    drop(closed_listener);

    let (origin_listener, origin_addr) = loopback();
    let origin_thread = std::thread::spawn(move || {
        let (_sock, _) = origin_listener.accept().unwrap();
    });

    set_test_proxy(Some(&format!("http://{closed_addr}")));
    let fallback_url = Url::parse(&format!(
        "http://media.example.com:{}/video.mp4",
        origin_addr.port()
    ))
    .unwrap();
    assert!(!route_key_for_url(&fallback_url, false).is_direct());
    let (transport, _reg, fallback_mode) = connect_with_dns(
        &fallback_url,
        &NetworkScope::new(fallback_url.clone()),
        Some(Instant::now() + Duration::from_secs(5)),
        ConnectOptions {
            negotiate_tls: false,
            allow_http_forward_proxy: true,
        },
        |_| Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
    )
    .unwrap();
    assert_eq!(fallback_mode, HttpProxyMode::Direct);
    assert_eq!(transport.peer_addr().unwrap(), origin_addr);
    drop(transport);
    origin_thread.join().unwrap();
}

#[test]
fn wininet_proxy_settings_support_nonzero_dword_whitespace_schemes_and_auth_equals() {
    use super::matches_no_proxy_rules;
    use super::os_probe::parse_wininet_proxy_settings;

    assert!(parse_wininet_proxy_settings(0, "127.0.0.1:7890", "").is_none());
    assert!(parse_wininet_proxy_settings(1, "   ", "").is_none());

    let single_auth = parse_wininet_proxy_settings(
        2,
        "http://user:p=1@127.0.0.1:7890",
        "*.corp <local>\t203.0.114.*",
    )
    .unwrap();
    for slot in [&single_auth.http, &single_auth.https] {
        assert_eq!(
            slot.as_ref().unwrap().canonical_string(),
            "http://user:p=1@127.0.0.1:7890"
        );
    }
    for list in [
        "http=http://u:p=1@127.0.0.1:7890;https=127.0.0.1:7891;socks=127.0.0.1:1080",
        "http=http://u:p=1@127.0.0.1:7890 https=127.0.0.1:7891\tsocks=127.0.0.1:1080",
    ] {
        let snap = parse_wininet_proxy_settings(1, list, "*.corp; <local> 198.51.100.*").unwrap();
        for (slot, want) in [
            (&snap.http, "http://u:p=1@127.0.0.1:7890"),
            (&snap.https, "http://127.0.0.1:7891"),
            (&snap.socks, "socks5://127.0.0.1:1080"),
        ] {
            assert_eq!(slot.as_ref().unwrap().canonical_string(), want);
        }
    }
    let bypass = "*.corp <local>; api-*.partner.example\t203.0.114.*";
    for (host, port, rules, want) in [
        ("git.corp", 443, bypass, true),
        ("intranet", 80, bypass, true),
        ("api-eu1.partner.example", 443, bypass, true),
        ("203.0.114.77", 443, bypass, true),
        ("evilcorp.com", 443, bypass, false),
        ("203.0.115.1", 443, bypass, false),
        ("2606:4700:4700::1111", 443, "<local>", false),
    ] {
        assert_eq!(matches_no_proxy_rules(host, port, rules), want);
    }
    #[cfg(target_os = "windows")]
    {
        let started = Instant::now();
        let _ = super::os_probe::probe_os_system_proxy(&HttpCancel::default(), None);
        assert!(started.elapsed() < Duration::from_millis(50));
    }
}

#[test]
fn no_proxy_ipv4_mapped_ipv6_cidr_adjusts_prefix_length() {
    for (host, rules, want) in [
        ("203.0.114.5", "::ffff:203.0.114.0/120", true),
        ("::ffff:203.0.114.5", "::ffff:203.0.114.0/120", true),
        ("203.0.115.5", "::ffff:203.0.114.0/120", false),
        ("::ffff:203.0.115.5", "::ffff:203.0.114.0/120", false),
        ("203.0.114.5", "::ffff:203.0.114.5/128", true),
        ("203.0.114.6", "::ffff:203.0.114.5/128", false),
        ("203.0.114.5", "::ffff:0.0.0.0/96", true),
        ("203.0.114.5", "::ffff:203.0.114.0/64", false),
        ("203.0.114.5", "::ffff:203.0.114.0/129", false),
    ] {
        assert_eq!(matches_no_proxy(host, 443, rules), want);
    }
}

#[test]
fn no_proxy_and_wininet_canonicalize_ipv6_and_mixed_case_schemes() {
    use super::matches_no_proxy_rules;
    use super::os_probe::parse_wininet_proxy_settings;

    assert!(matches_no_proxy_rules("2001:db8::1", 443, "2001:0db8::1"));
    assert!(matches_no_proxy_rules(
        "2001:0db8::1",
        8443,
        "[2001:db8::1]:8443"
    ));
    assert!(!matches_no_proxy_rules("2001:db8::2", 443, "2001:0db8::1"));
    let snap = parse_wininet_proxy_settings(
        1,
        "https=Https://127.0.0.1:7891;socks=Socks://127.0.0.1:1080",
        "",
    )
    .unwrap();
    assert_eq!(
        snap.https.unwrap().canonical_string(),
        "http://127.0.0.1:7891"
    );
    assert_eq!(
        snap.socks.unwrap().canonical_string(),
        "socks5://127.0.0.1:1080"
    );
}

#[test]
fn proxy_handshake_attaches_read_cancel_without_policy_and_cancels_blackhole_proxy() {
    for scheme in ["http", "socks5h"] {
        let (listener, proxy_addr) = loopback();
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            let _ = accepted_tx.send(());
            // Keep connection open as a silent blackhole until client drops/cancels.
            std::thread::sleep(Duration::from_millis(500));
            drop(sock);
        });
        let proxy = ep(&format!("{scheme}://{proxy_addr}"));
        let cancel = HttpCancel::default();
        let cancel_trigger = cancel.clone();
        let killer = std::thread::spawn(move || {
            accepted_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            std::thread::sleep(Duration::from_millis(40));
            cancel_trigger.cancel();
        });
        let scope = NetworkScope::new(url("https://blackhole.example/"));
        assert!(scope.policy.is_none());
        let started = Instant::now();
        let res = connect_via_proxy(
            &proxy,
            "blackhole.example",
            443,
            &ProxyConnectOptions {
                idle_timeout: Duration::from_secs(10),
                cancel: &cancel,
                connect_deadline: Some(Instant::now() + Duration::from_secs(10)),
                body_deadline: Some(Instant::now() + Duration::from_secs(10)),
                scope: &scope,
            },
        );
        let elapsed = started.elapsed();
        assert!(
            res.is_err(),
            "{scheme} blackhole handshake must abort on cancel"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "{scheme} proxy handshake took too long to cancel: {elapsed:?}"
        );
        killer.join().unwrap();
        server.join().unwrap();
    }
}

#[test]
fn os_proxy_singleflight_allows_waiter_cancel_and_hands_off_when_leader_cancels() {
    use super::os_probe::OsProbeOutcome;

    let state = Arc::new(ProxyState::new());
    let (leader_entered_tx, leader_entered_rx) = std::sync::mpsc::channel();
    let leader_cancel = HttpCancel::default();
    let leader_cancel_bg = leader_cancel.clone();
    let state_leader = state.clone();
    let leader = std::thread::spawn(move || {
        state_leader.cached_os_proxy_with(&leader_cancel_bg, None, |cancel, _| {
            leader_entered_tx.send(()).unwrap();
            while !cancel.is_cancelled() {
                std::thread::sleep(Duration::from_millis(10));
            }
            OsProbeOutcome::Cancelled
        })
    });
    leader_entered_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap();

    // Waiter 1 cancels while leader is still probing: must exit promptly without blocking.
    let waiter1_cancel = HttpCancel::default();
    let waiter1_trigger = waiter1_cancel.clone();
    let state_w1 = state.clone();
    let w1_killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        waiter1_trigger.cancel();
    });
    let t0 = Instant::now();
    let w1_err = state_w1
        .cached_os_proxy_with(&waiter1_cancel, None, |_, _| {
            panic!("waiter 1 should never run probe")
        })
        .unwrap_err();
    assert!(
        t0.elapsed() < Duration::from_millis(500),
        "cancelled waiter blocked on singleflight: {:?}",
        t0.elapsed()
    );
    assert_eq!(
        w1_err.downcast_ref::<HttpClientError>(),
        Some(&HttpClientError::Cancelled)
    );
    w1_killer.join().unwrap();

    // Waiter 2 stays active while leader cancels: must take over and succeed once leader exits.
    let state_w2 = state.clone();
    let waiter2 = std::thread::spawn(move || {
        state_w2.cached_os_proxy_with(&HttpCancel::default(), None, |_, _| {
            OsProbeOutcome::Ready(Arc::new(super::OsProxySnapshot {
                http: parse_proxy_endpoint("http://proxy.corp:8080"),
                ..Default::default()
            }))
        })
    });
    std::thread::sleep(Duration::from_millis(40));
    leader_cancel.cancel();

    let leader_err = leader.join().unwrap().unwrap_err();
    assert_eq!(
        leader_err.downcast_ref::<HttpClientError>(),
        Some(&HttpClientError::Cancelled)
    );
    let w2_snap = waiter2.join().unwrap().unwrap();
    assert_eq!(w2_snap.http.as_ref().unwrap().port, 8080);
}

#[test]
fn os_proxy_probe_timeout_falls_back_with_backoff_and_respects_caller_deadline() {
    use super::os_probe::OsProbeOutcome;

    let state = ProxyState::new();
    let calls = AtomicUsize::new(0);
    // Probe timeout before caller deadline: falls back to direct and caches short backoff.
    let fallback = state
        .cached_os_proxy_with(
            &HttpCancel::default(),
            Some(Instant::now() + Duration::from_secs(5)),
            |_, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                OsProbeOutcome::TimedOut
            },
        )
        .unwrap();
    assert!(fallback.http.is_none() && fallback.https.is_none() && fallback.socks.is_none());
    let cached = state
        .cached_os_proxy_with(&HttpCancel::default(), None, |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            OsProbeOutcome::TimedOut
        })
        .unwrap();
    assert!(cached.http.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Caller's own deadline expiring returns Timeout without poisoning cache.
    let state2 = ProxyState::new();
    let tight = Instant::now() + Duration::from_millis(20);
    let err = state2
        .cached_os_proxy_with(&HttpCancel::default(), Some(tight), |_, _| {
            std::thread::sleep(Duration::from_millis(40));
            OsProbeOutcome::TimedOut
        })
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<HttpClientError>(),
        Some(&HttpClientError::Timeout)
    );
    let recovered = state2
        .cached_os_proxy_with(&HttpCancel::default(), None, |_, _| {
            OsProbeOutcome::Ready(Arc::new(super::OsProxySnapshot {
                http: parse_proxy_endpoint("http://proxy.corp:8888"),
                ..Default::default()
            }))
        })
        .unwrap();
    assert_eq!(recovered.http.as_ref().unwrap().port, 8888);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_scutil_probe_aborts_on_cancel_and_timeout_and_parses_normal_output() {
    use super::os_probe::{OsProbeOutcome, probe_macos_scutil_command};
    use std::ffi::OsStr;

    // 1. Cancel aborts a hanging subprocess promptly (well below timeout).
    let cancel = HttpCancel::default();
    let trigger = cancel.clone();
    let killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        trigger.cancel();
    });
    let t0 = Instant::now();
    let outcome = probe_macos_scutil_command(
        OsStr::new("/bin/sleep"),
        &["30"],
        &cancel,
        Duration::from_secs(10),
    );
    killer.join().unwrap();
    assert_eq!(outcome, OsProbeOutcome::Cancelled);
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "cancel took too long: {:?}",
        t0.elapsed()
    );

    // 2. Bounded timeout aborts a hanging subprocess without waiting indefinitely.
    let t1 = Instant::now();
    let outcome = probe_macos_scutil_command(
        OsStr::new("/bin/sleep"),
        &["30"],
        &HttpCancel::default(),
        Duration::from_millis(120),
    );
    assert_eq!(outcome, OsProbeOutcome::TimedOut);
    assert!(
        t1.elapsed() < Duration::from_secs(1),
        "timeout took too long: {:?}",
        t1.elapsed()
    );

    // 3. Normal control parses scutil-formatted proxy dictionary output cleanly.
    let outcome = probe_macos_scutil_command(
        OsStr::new("/bin/sh"),
        &[
            "-c",
            "printf '<dictionary> {\\n  HTTPEnable : 1\\n  HTTPProxy : 127.0.0.1\\n  HTTPPort : 7890\\n}\\n'",
        ],
        &HttpCancel::default(),
        Duration::from_secs(2),
    );
    match outcome {
        OsProbeOutcome::Ready(snap) => {
            let http = snap.http.as_ref().expect("expected parsed HTTP proxy");
            assert_eq!((http.host.as_str(), http.port), ("127.0.0.1", 7890));
        }
        other => panic!("expected Ready snapshot, got {other:?}"),
    }
}
