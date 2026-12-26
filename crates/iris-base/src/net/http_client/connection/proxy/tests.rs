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

#[test]
fn parses_normalizes_and_redacts_http_and_socks5_proxy_urls() {
    assert_eq!(
        parse_proxy_endpoint("127.0.0.1:7890")
            .unwrap()
            .canonical_string(),
        "http://127.0.0.1:7890"
    );
    assert_eq!(
        parse_proxy_endpoint("http://proxy.corp")
            .unwrap()
            .canonical_string(),
        "http://proxy.corp:80"
    );
    assert_eq!(
        parse_proxy_endpoint("http://proxy.corp:80")
            .unwrap()
            .canonical_string(),
        "http://proxy.corp:80"
    );
    assert!(parse_proxy_endpoint("socks5://proxy.corp").is_none());
    assert_eq!(
        parse_proxy_endpoint("socks5h://127.0.0.1:7891/")
            .unwrap()
            .canonical_string(),
        "socks5://127.0.0.1:7891"
    );
    let ep = parse_proxy_endpoint("socks5://alice:s3cret@192.168.1.2:1080").unwrap();
    assert_eq!(ep.proto, ProxyProto::Socks5);
    assert_eq!(ep.host, "192.168.1.2");
    assert_eq!(ep.port, 1080);
    assert_eq!(
        parse_proxy_endpoint("http://alice:s3cret@127.0.0.1:7890")
            .unwrap()
            .redacted_string(),
        "http://***@127.0.0.1:7890"
    );

    // Rejects forbidden benchmark/link-local/unspecified hosts, bad schemes, and paths/queries.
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
    for direct in [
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
            matches_no_proxy(direct.0, direct.1, ""),
            "expected {} to bypass",
            direct.0
        );
    }

    let rules = ".corp.example, 203.0.114.0/24, exact.org:8443";
    assert!(matches_no_proxy("git.corp.example", 443, rules));
    assert!(matches_no_proxy("corp.example", 80, rules));
    assert!(matches_no_proxy("203.0.114.42", 443, rules));
    assert!(!matches_no_proxy("203.0.115.1", 443, rules));
    assert!(matches_no_proxy("exact.org", 8443, rules));
    assert!(!matches_no_proxy("exact.org", 443, rules));
    assert!(!matches_no_proxy("www.youtube.com", 443, rules));

    let state = ProxyState::new();
    state.set_test_endpoint(parse_proxy_endpoint("http://127.0.0.1:7890"));
    assert!(
        state
            .resolve_for_url(&Url::parse("https://www.youtube.com/watch?v=1").unwrap())
            .is_some()
    );
    assert!(
        state
            .resolve_for_url(&Url::parse("http://192.168.1.88:3000/streams/1").unwrap())
            .is_none()
    );
    assert!(
        state
            .resolve_for_url(&Url::parse("http://127.0.0.1:19000/vtt").unwrap())
            .is_none()
    );
}

#[test]
fn http_connect_tunnel_preserves_domain_strips_proxy_auth_and_blocks_private_redirect() {
    let _guard = SERIAL_PROXY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let proxy_addr = listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut req = Vec::new();
        let mut b = [0u8; 1];
        while !req.ends_with(b"\r\n\r\n") {
            sock.read_exact(&mut b).unwrap();
            req.push(b[0]);
        }
        let header_str = String::from_utf8(req).unwrap();
        assert!(header_str.starts_with("CONNECT media.youtube.example:8080 HTTP/1.1\r\n"));
        assert!(header_str.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
        sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .unwrap();

        // Read tunneled origin HTTP request and verify Proxy-Authorization is NOT leaked.
        let mut inner_req = Vec::new();
        while !inner_req.ends_with(b"\r\n\r\n") {
            sock.read_exact(&mut b).unwrap();
            inner_req.push(b[0]);
        }
        let inner_str = String::from_utf8(inner_req).unwrap();
        assert!(inner_str.starts_with("GET /manifest.json HTTP/1.1\r\n"));
        assert!(
            !inner_str
                .to_ascii_lowercase()
                .contains("proxy-authorization")
        );
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
            .unwrap();
    });

    set_test_proxy(Some(&format!(
        "http://user:pass@127.0.0.1:{}",
        proxy_addr.port()
    )));

    let url = Url::parse("http://media.youtube.example:8080/manifest.json").unwrap();
    let scope = NetworkScope::new(url.clone());
    let cancel = HttpCancel::default();
    let (mut transport, _reg) = connect_transport(
        &url,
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

    // Redirecting from a proxied public origin to a private/loopback peer must still be denied!
    let evil_redirect = Url::parse("http://127.0.0.1:8080/admin").unwrap();
    assert!(
        connect_transport(
            &evil_redirect,
            &scope,
            &cancel,
            Some(Instant::now() + Duration::from_secs(2)),
        )
        .is_err()
    );

    set_test_proxy(None);
    server.join().unwrap();
}

#[test]
fn closed_loopback_proxy_returns_none_for_direct_fallback_while_active_rejection_fails_closed() {
    let closed_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let closed_ep = parse_proxy_endpoint(&format!("http://127.0.0.1:{closed_port}")).unwrap();
    let cancel = HttpCancel::default();
    let deadline = Some(Instant::now() + Duration::from_secs(3));
    let scope = NetworkScope::new(Url::parse("https://api.bilibili.com/").unwrap());
    let opts = ProxyConnectOptions {
        idle_timeout: Duration::from_secs(3),
        cancel: &cancel,
        connect_deadline: deadline,
        body_deadline: deadline,
        scope: &scope,
    };
    assert!(
        connect_via_proxy(&closed_ep, "api.bilibili.com", 443, &opts)
            .unwrap()
            .is_none()
    );

    let reject_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let reject_port = reject_listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = reject_listener.accept().unwrap();
        let mut req = Vec::new();
        let mut b = [0u8; 1];
        while !req.ends_with(b"\r\n\r\n") {
            sock.read_exact(&mut b).unwrap();
            req.push(b[0]);
        }
        sock.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
    });
    let reject_ep = parse_proxy_endpoint(&format!("http://127.0.0.1:{reject_port}")).unwrap();
    assert!(connect_via_proxy(&reject_ep, "api.bilibili.com", 443, &opts).is_err());
    server.join().unwrap();
}

#[test]
fn socks5h_tunnel_sends_domain_atyp_03_with_rfc1929_auth_without_local_dns() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let proxy_addr = listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut greeting = [0u8; 4];
        sock.read_exact(&mut greeting).unwrap();
        assert_eq!(greeting, [0x05, 0x02, 0x00, 0x02]);
        sock.write_all(&[0x05, 0x02]).unwrap();

        // RFC 1929 username/password (`iris` / `key`)
        let mut auth_pkt = [0u8; 10];
        sock.read_exact(&mut auth_pkt).unwrap();
        assert_eq!(&auth_pkt, b"\x01\x04iris\x03key");
        sock.write_all(&[0x01, 0x00]).unwrap();

        // SOCKS5 CONNECT with ATYP=0x03 (`unresolvable.invalid`, port 443)
        let domain = b"unresolvable.invalid";
        let mut cmd = vec![0u8; 5 + domain.len() + 2];
        sock.read_exact(&mut cmd).unwrap();
        assert_eq!(&cmd[..4], &[0x05, 0x01, 0x00, 0x03]);
        assert_eq!(usize::from(cmd[4]), domain.len());
        assert_eq!(&cmd[5..5 + domain.len()], domain);
        assert_eq!(&cmd[5 + domain.len()..], &443u16.to_be_bytes());

        // Reply success with IPv4 BND.ADDR 0.0.0.0:0, then send tunneled payload.
        sock.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .unwrap();
        sock.write_all(b"TUNNELED").unwrap();
    });

    let ep = parse_proxy_endpoint(&format!(
        "socks5h://iris:key@127.0.0.1:{}",
        proxy_addr.port()
    ))
    .unwrap();
    let cancel = HttpCancel::default();
    let deadline = Some(Instant::now() + Duration::from_secs(5));
    let scope = NetworkScope::new(Url::parse("https://unresolvable.invalid/").unwrap());
    let (mut timed, _reg) = connect_via_proxy(
        &ep,
        "unresolvable.invalid",
        443,
        &ProxyConnectOptions {
            idle_timeout: Duration::from_secs(5),
            cancel: &cancel,
            connect_deadline: deadline,
            body_deadline: deadline,
            scope: &scope,
        },
    )
    .unwrap()
    .unwrap();
    let mut out = Vec::new();
    timed.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"TUNNELED");
    let _ = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let _ = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 80);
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
    let _guard = SERIAL_PROXY_TESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let _reset = ProxyReset;
    for scheme in ["http", "socks5"] {
        for ips in [
            vec!["127.0.0.1"],
            vec!["93.184.216.34", "127.0.0.1"],
            vec!["93.184.216.34", "fe80::1"],
            vec![],
        ] {
            let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let target = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            set_test_proxy(Some(&format!("{scheme}://{}", proxy.local_addr().unwrap())));
            let url = Url::parse(&format!(
                "http://blocked.example:{}/",
                target.local_addr().unwrap().port()
            ))
            .unwrap();
            let scope = public_scope(&url);
            let resolver = Box::new(move |host: &str| {
                assert_eq!(host, "blocked.example");
                Ok(ips.iter().map(|ip| ip.parse().unwrap()).collect())
            });
            let err = super::super::connect_authorized_with_resolver(
                &url,
                &scope,
                &HttpCancel::default(),
                None,
                super::super::ConnectOptions {
                    negotiate_tls: true,
                    allow_http_forward_proxy: false,
                },
                &|host, _, _, _| resolver(host),
            )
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
    let _guard = SERIAL_PROXY_TESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let _reset = ProxyReset;
    for scheme in ["http", "socks5"] {
        let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        set_test_proxy(Some(&format!("{scheme}://{}", proxy.local_addr().unwrap())));
        let url = Url::parse("http://blocked.example:8080/").unwrap();
        let scope = public_scope(&url);
        let resolver = Box::new(|_: &str| {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "test DNS failure").into())
        });
        let err = super::super::connect_authorized_with_resolver(
            &url,
            &scope,
            &HttpCancel::default(),
            None,
            super::super::ConnectOptions {
                negotiate_tls: true,
                allow_http_forward_proxy: false,
            },
            &|host, _, _, _| resolver(host),
        )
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
    let _guard = SERIAL_PROXY_TESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let _reset = ProxyReset;
    for scheme in ["http", "socks5"] {
        for authorized in [true, false] {
            let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            set_test_proxy(Some(&format!("{scheme}://{}", proxy.local_addr().unwrap())));
            let server = std::thread::spawn(move || {
                let (mut sock, _) = proxy.accept().unwrap();
                sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                if scheme == "http" {
                    let mut req = Vec::new();
                    let mut byte = [0];
                    while !req.ends_with(b"\r\n\r\n") {
                        sock.read_exact(&mut byte).unwrap();
                        req.push(byte[0]);
                    }
                    assert!(req.starts_with(b"CONNECT allowed.example:8080 HTTP/1.1\r\n"));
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
            let count = calls.clone();
            let resolver = Box::new(move |_: &str| {
                assert!(authorized, "unrestricted proxy must not resolve target");
                count.fetch_add(1, Ordering::Relaxed);
                Ok(vec!["93.184.216.34".parse().unwrap()])
            });
            let _connection = super::super::connect_authorized_with_resolver(
                &url,
                &scope,
                &HttpCancel::default(),
                Some(Instant::now() + Duration::from_secs(5)),
                super::super::ConnectOptions {
                    negotiate_tls: true,
                    allow_http_forward_proxy: false,
                },
                &|host, _, _, _| resolver(host),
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
    let _guard = SERIAL_PROXY_TESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let _reset = ProxyReset;
    // Privileged port 1 avoids reuse by non-root parallel tests and normally has
    // no listener, so the proxy connection is refused immediately on macOS.
    set_test_proxy(Some("http://127.0.0.1:1"));
    let target = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = target.local_addr().unwrap();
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
    let count = calls.clone();
    let resolver = Box::new(move |_: &str| {
        assert_eq!(count.fetch_add(1, Ordering::Relaxed), 0);
        Ok(vec![addr.ip()])
    });
    let _connection = super::super::connect_authorized_with_resolver(
        &url,
        &scope,
        &HttpCancel::default(),
        Some(Instant::now() + Duration::from_secs(5)),
        super::super::ConnectOptions {
            negotiate_tls: true,
            allow_http_forward_proxy: false,
        },
        &|host, _, _, _| resolver(host),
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
            state.cached_os_proxy_with(|| {
                calls.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(40));
                super::OsProxySnapshot {
                    http: parse_proxy_endpoint("http://proxy.corp"),
                    ..Default::default()
                }
            })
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

    let _guard = SERIAL_PROXY_TESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let _reset = ProxyReset;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        // 1st connection: reject CONNECT :80 with 403 (typical Squid/corporate proxy).
        let (mut s1, _) = listener.accept().unwrap();
        let mut req1 = Vec::new();
        let mut b = [0u8; 1];
        while !req1.ends_with(b"\r\n\r\n") {
            s1.read_exact(&mut b).unwrap();
            req1.push(b[0]);
        }
        let s1_str = String::from_utf8(req1).unwrap();
        assert!(s1_str.starts_with("CONNECT media.corp.example:80 HTTP/1.1\r\n"));
        s1.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        drop(s1);

        // 2nd connection: accept RFC 9110 absolute-URI GET with Proxy-Authorization.
        let (mut s2, _) = listener.accept().unwrap();
        let mut req2 = Vec::new();
        while !req2.ends_with(b"\r\n\r\n") {
            s2.read_exact(&mut b).unwrap();
            req2.push(b[0]);
        }
        let s2_str = String::from_utf8(req2).unwrap();
        assert!(
            s2_str.starts_with("GET http://media.corp.example/clip.mp4?k=1 HTTP/1.1\r\n"),
            "unexpected forward-proxy request: {s2_str}"
        );
        assert!(s2_str.contains("Host: media.corp.example\r\n"));
        assert!(s2_str.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
        s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nHELLO")
            .unwrap();
    });

    set_test_proxy(Some(&format!(
        "http://user:pass@127.0.0.1:{}",
        proxy_addr.port()
    )));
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
    let scutil = "\
<dictionary> {
  HTTPEnable : 1
  HTTPProxy : ::1
  HTTPPort : 7890
  HTTPSEnable : 1
  HTTPSProxy : fd00::1
  HTTPSPort : 8443
  SOCKSEnable : 1
  SOCKSProxy : ::1
  SOCKSPort : 7891
  ExceptionsList : <array> {
    0 : *.local
    1 : 169.254/16
  }
}
";
    let snap = super::os_probe::parse_macos_scutil_output(scutil);
    let http = snap.http.expect("IPv6 HTTP proxy");
    assert_eq!(http.host, "::1");
    assert_eq!(http.port, 7890);
    let https = snap.https.expect("IPv6 HTTPS proxy");
    assert_eq!(https.host, "fd00::1");
    assert_eq!(https.port, 8443);
    let socks = snap.socks.expect("IPv6 SOCKS5 proxy");
    assert_eq!(socks.proto, ProxyProto::Socks5);
    assert_eq!(socks.host, "::1");
    assert_eq!(socks.port, 7891);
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
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let ep =
            parse_proxy_endpoint(&format!("socks5://{}", listener.local_addr().unwrap())).unwrap();
        let timeout = Duration::from_secs(5);
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(timeout)).unwrap();
            sock.read_exact(&mut [0; 3]).unwrap();
            sock.write_all(&[5, 0]).unwrap();
            sock.read_exact(&mut [0; 10]).unwrap();
            sock.write_all(&[5, reply, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
        });
        let deadline = Some(Instant::now() + timeout);
        let cancel = HttpCancel::default();
        let scope = NetworkScope::new(Url::parse("https://93.184.216.34/").unwrap());
        let error = connect_via_proxy(
            &ep,
            "93.184.216.34",
            443,
            &ProxyConnectOptions {
                idle_timeout: timeout,
                cancel: &cancel,
                connect_deadline: deadline,
                body_deadline: deadline,
                scope: &scope,
            },
        )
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
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let proxy_addr = listener.local_addr().unwrap();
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
    let ep = parse_proxy_endpoint(&format!(
        "socks5h://iris:key@127.0.0.1:{}",
        proxy_addr.port()
    ))
    .unwrap();
    let cancel = HttpCancel::default();
    let deadline = Some(Instant::now() + Duration::from_secs(5));
    let scope = NetworkScope::new(Url::parse("https://example.com/").unwrap());
    assert!(
        connect_via_proxy(
            &ep,
            "example.com",
            443,
            &ProxyConnectOptions {
                idle_timeout: Duration::from_secs(5),
                cancel: &cancel,
                connect_deadline: deadline,
                body_deadline: deadline,
                scope: &scope,
            },
        )
        .is_err()
    );
    server.join().unwrap();
}

#[test]
fn connect_http_transport_distinguishes_tunnel_route_from_loopback_proxy_direct_fallback() {
    use super::super::{
        ConnectOptions, HttpProxyMode, connect_authorized_with_resolver, connect_http_transport,
    };
    use super::route_key_for_url;

    struct ResetProxy;
    impl Drop for ResetProxy {
        fn drop(&mut self) {
            set_test_proxy(None);
        }
    }

    let _guard = SERIAL_PROXY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = ResetProxy;

    // 1. Live HTTP CONNECT tunnel must report `HttpProxyMode::Tunnel { route }` matching the proxy.
    let proxy_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_thread = std::thread::spawn(move || {
        let (mut sock, _) = proxy_listener.accept().unwrap();
        let mut req = Vec::new();
        let mut b = [0u8; 1];
        while !req.ends_with(b"\r\n\r\n") {
            sock.read_exact(&mut b).unwrap();
            req.push(b[0]);
        }
        sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .unwrap();
    });

    set_test_proxy(Some(&format!("http://127.0.0.1:{}", proxy_addr.port())));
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
    let closed_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let origin_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let origin_addr = origin_listener.local_addr().unwrap();
    let origin_thread = std::thread::spawn(move || {
        let (_sock, _) = origin_listener.accept().unwrap();
    });

    set_test_proxy(Some(&format!("http://127.0.0.1:{closed_port}")));
    let fallback_url = Url::parse(&format!(
        "http://media.example.com:{}/video.mp4",
        origin_addr.port()
    ))
    .unwrap();
    assert!(!route_key_for_url(&fallback_url, false).is_direct());
    let (transport, _reg, fallback_mode) = connect_authorized_with_resolver(
        &fallback_url,
        &NetworkScope::new(fallback_url.clone()),
        &cancel,
        Some(Instant::now() + Duration::from_secs(5)),
        ConnectOptions {
            negotiate_tls: false,
            allow_http_forward_proxy: true,
        },
        &|_, _, _, _| Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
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

    // Any non-zero REG_DWORD (e.g. 2) is enabled, and `=` inside userinfo password
    // (`://` precedes `=`) must NOT be misparsed as a `scheme=endpoint` list.
    let single_auth = parse_wininet_proxy_settings(
        2,
        "http://user:p=1@127.0.0.1:7890",
        "*.corp <local>\t203.0.114.*",
    )
    .unwrap();
    assert_eq!(
        single_auth.http.as_ref().unwrap().canonical_string(),
        "http://user:p=1@127.0.0.1:7890"
    );
    assert_eq!(
        single_auth.https.as_ref().unwrap().canonical_string(),
        "http://user:p=1@127.0.0.1:7890"
    );

    // Semicolon- AND whitespace-delimited `scheme=endpoint` lists with `=` in credentials.
    for list in [
        "http=http://u:p=1@127.0.0.1:7890;https=127.0.0.1:7891;socks=127.0.0.1:1080",
        "http=http://u:p=1@127.0.0.1:7890 https=127.0.0.1:7891\tsocks=127.0.0.1:1080",
    ] {
        let snap = parse_wininet_proxy_settings(1, list, "*.corp; <local> 198.51.100.*").unwrap();
        assert_eq!(
            snap.http.as_ref().unwrap().canonical_string(),
            "http://u:p=1@127.0.0.1:7890"
        );
        assert_eq!(
            snap.https.as_ref().unwrap().canonical_string(),
            "http://127.0.0.1:7891"
        );
        assert_eq!(
            snap.socks.as_ref().unwrap().canonical_string(),
            "socks5://127.0.0.1:1080"
        );
    }

    // Whitespace- and `;`-delimited WinINET `ProxyOverride` tokens match properly,
    // and `<local>` does not falsely match public IPv6 literals (which contain no `.`).
    let wininet_bypass = "*.corp <local>; api-*.partner.example\t203.0.114.*";
    assert!(matches_no_proxy_rules("git.corp", 443, wininet_bypass));
    assert!(matches_no_proxy_rules("intranet", 80, wininet_bypass));
    assert!(matches_no_proxy_rules(
        "api-eu1.partner.example",
        443,
        wininet_bypass
    ));
    assert!(matches_no_proxy_rules("203.0.114.77", 443, wininet_bypass));
    assert!(!matches_no_proxy_rules("evilcorp.com", 443, wininet_bypass));
    assert!(!matches_no_proxy_rules("203.0.115.1", 443, wininet_bypass));
    assert!(!matches_no_proxy_rules(
        "2606:4700:4700::1111",
        443,
        "<local>"
    ));

    #[cfg(target_os = "windows")]
    {
        // Direct Win32 registry probe runs in-process in microseconds without spawning `reg.exe`.
        let started = Instant::now();
        let _ = super::os_probe::probe_os_system_proxy();
        assert!(started.elapsed() < Duration::from_millis(50));
    }
}

#[test]
fn no_proxy_ipv4_mapped_ipv6_cidr_adjusts_prefix_length() {
    let rules = "::ffff:203.0.114.0/120";
    assert!(matches_no_proxy("203.0.114.5", 443, rules));
    assert!(matches_no_proxy("::ffff:203.0.114.5", 443, rules));
    assert!(!matches_no_proxy("203.0.115.5", 443, rules));
    assert!(!matches_no_proxy("::ffff:203.0.115.5", 443, rules));

    // Exact /128 host match and /96 full IPv4-mapped space.
    assert!(matches_no_proxy(
        "203.0.114.5",
        443,
        "::ffff:203.0.114.5/128"
    ));
    assert!(!matches_no_proxy(
        "203.0.114.6",
        443,
        "::ffff:203.0.114.5/128"
    ));
    assert!(matches_no_proxy("203.0.114.5", 443, "::ffff:0.0.0.0/96"));

    // Invalid IPv4-mapped CIDR prefixes (< 96 or > 128) must not match.
    assert!(!matches_no_proxy(
        "203.0.114.5",
        443,
        "::ffff:203.0.114.0/64"
    ));
    assert!(!matches_no_proxy(
        "203.0.114.5",
        443,
        "::ffff:203.0.114.0/129"
    ));
}
