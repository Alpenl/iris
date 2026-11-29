use super::{
    DEFAULT_PROXY, ProxyEndpoint, ProxyProto, ProxyState, connect_via_proxy, matches_no_proxy,
    parse_proxy_endpoint,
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
    assert!(
        connect_via_proxy(
            &closed_ep,
            "api.bilibili.com",
            443,
            Duration::from_secs(3),
            &cancel,
            deadline,
            deadline,
        )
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
    assert!(
        connect_via_proxy(
            &reject_ep,
            "api.bilibili.com",
            443,
            Duration::from_secs(3),
            &cancel,
            deadline,
            deadline,
        )
        .is_err()
    );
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
    let (mut timed, _reg) = connect_via_proxy(
        &ep,
        "unresolvable.invalid",
        443,
        Duration::from_secs(5),
        &cancel,
        deadline,
        deadline,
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
