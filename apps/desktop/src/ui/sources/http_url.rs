//! Controlled single-URL HTTP(S) playback entry.
//! Validates canonical origin+path before any network I/O, verifies each
//! redirect hop through `http_scope` (preventing public->private SSRF and
//! HTTPS->HTTP downgrades), strips credentials across origins, requires
//! explicit user approval when an origin changes, and hands only a bounded
//! `.no_store()` `ReadSource` to the verified temporary-stage playback path.
use super::media::MAX_BYTES;
use iris_app::resources::{
    HttpAuth, HttpDestination, HttpSelection, ReadError, ReadHandle, ReadPurpose, ReadSource,
    ResourceId, http_scope, strong_http_revision,
};
use iris_base::{
    net::http_client::{
        Request, open_stream_hop, open_stream_once, parse_decimal_u64, validate_parsed_stream_url,
        validate_stream_url,
    },
    rt::CancelToken,
};
use iris_plugin_host::ProfileMode;
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use url::Url;

const MAX_URL_BYTES: usize = 2048;
const MAX_REDIRECTS: usize = 3;
const LEASE_SECS: u64 = 30 * 60;
const PROBE_TIMEOUT_SECS: u64 = 15;

static NEXT_DIRECT_SOURCE: AtomicU64 = AtomicU64::new(1 << 48);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectError {
    Address,
    RedirectBlocked,
    TooManyRedirects,
    Denied,
    Cancelled,
    Transport,
    Oversize,
    Response,
}

impl DirectError {
    pub(super) fn message(self, english: bool) -> &'static str {
        if english {
            match self {
                Self::Address => {
                    "Enter a valid HTTPS media URL (without credentials or fragment). Use IP and port for local addresses."
                }
                Self::RedirectBlocked => {
                    "Blocked an unsafe redirect (no HTTPS downgrade or public-to-private jump)."
                }
                Self::TooManyRedirects => "Too many redirects. Connection stopped.",
                Self::Denied => {
                    "Access denied. Direct URL playback supports anonymous read-only media only."
                }
                Self::Cancelled => "Direct URL authorization expired or was cancelled.",
                Self::Transport => {
                    "Connection failed. Check the address, certificate, and network."
                }
                Self::Oversize => {
                    "Media is empty or exceeds 32 MiB and cannot be played temporarily."
                }
                Self::Response => {
                    "Source did not provide an exact length, strong ETag, or byte range. Stopped."
                }
            }
        } else {
            match self {
                Self::Address => {
                    "请填写有效的 HTTPS 媒体地址（不含账号密码或片段）。内网请填写 IP 和端口。"
                }
                Self::RedirectBlocked => {
                    "已拦截不安全的重定向（拒绝降级到 HTTP 或跳往内网/不同本地目标）。"
                }
                Self::TooManyRedirects => "重定向次数过多，已停止连接。",
                Self::Denied => "来源拒绝访问。直链点播仅支持匿名只读媒体。",
                Self::Cancelled => "直链授权已过期或已取消。",
                Self::Transport => "连接失败，请检查地址、证书和网络。",
                Self::Oversize => "媒体超过 32 MiB 或为空，无法临时点播。",
                Self::Response => "来源未提供明确大小、强版本标识或精确字节范围。已停止读取。",
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirectReview {
    url: Url,
    destination: HttpDestination,
    redirected_from: Option<String>,
}

fn classify_destination(url: &Url) -> Result<HttpDestination, DirectError> {
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(DirectError::Address);
    }
    let destination = super::session::classify_url_destination(url).ok_or(DirectError::Address)?;
    // Verify with http_scope now so private/loopback/port rules stay unified.
    http_scope(
        ProfileMode::Normal,
        url.as_str(),
        destination,
        CancelToken::new(),
    )
    .map_err(|_| DirectError::Address)?;
    Ok(destination)
}

impl DirectReview {
    /// Normalize and classify a direct HTTP(S) URL with zero network I/O.
    pub(super) fn new(raw: &str) -> Result<Self, DirectError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES {
            return Err(DirectError::Address);
        }
        let url = validate_stream_url(trimmed).map_err(|_| DirectError::Address)?;
        let destination = classify_destination(&url)?;
        Ok(Self {
            url,
            destination,
            redirected_from: None,
        })
    }

    pub(super) fn canonical_origin_path(&self) -> String {
        let mut out = format!(
            "{}://{}",
            self.url.scheme(),
            self.url.host_str().unwrap_or("")
        );
        if let Some(port) = self.url.port() {
            out.push(':');
            out.push_str(&port.to_string());
        }
        out.push_str(self.url.path());
        out
    }

    pub(super) fn redirected_from(&self) -> Option<&str> {
        self.redirected_from.as_deref()
    }

    #[cfg(feature = "devtools")]
    pub(super) fn allows_archive(&self) -> bool {
        matches!(self.destination, HttpDestination::ConfirmedLocal(_))
            && self.redirected_from.is_none()
            && self.url.query().is_none()
    }

    /// Review metadata only. No range, redirected object, directory listing
    /// or temporary playback file is authorized by this first gesture.
    #[cfg(feature = "devtools")]
    pub(super) fn archive(
        self,
        profile: u64,
        cancel: CancelToken,
        expires: Instant,
    ) -> Result<super::session::Selection, ReadError> {
        if profile == 0 || !self.allows_archive() || Instant::now() >= expires {
            return Err(ReadError::Denied);
        }
        let title = self.canonical_origin_path();
        let outcome = probe_with_headers(self, profile, cancel, BTreeMap::new(), Probe::Archive)
            .map_err(|error| match error {
                DirectError::Oversize => ReadError::LimitExceeded,
                DirectError::Transport => ReadError::Transport,
                DirectError::Cancelled => ReadError::Revoked,
                DirectError::Response => ReadError::InvalidResponse,
                _ => ReadError::Denied,
            })?;
        let ProbeOutcome::Ready(media) = outcome else {
            return Err(ReadError::Denied);
        };
        if media.cancel.is_cancelled() || Instant::now() >= expires || expires > media.expires {
            return Err(ReadError::Revoked);
        }
        Ok(super::session::Selection {
            source: media.source,
            title,
            size: media.size,
            expires,
        })
    }

    pub(super) fn warning(&self, english: bool) -> &'static str {
        let (zh, en) = match (self.destination, self.url.scheme() == "http") {
            (HttpDestination::Public, _) => (
                "此直链只允许连接到公网 HTTPS 服务，拒绝跳往内网。",
                "This direct URL may connect only to public HTTPS hosts; private-network redirects are blocked.",
            ),
            (_, true) => (
                "本地直连，HTTP 未加密。仅在可信网络中继续。",
                "Direct local HTTP connection (unencrypted). Continue only on a trusted network.",
            ),
            (_, false) => (
                "仅直连以上本地地址和端口，仍需有效的 HTTPS 证书。",
                "Connects directly to this local address and port; valid HTTPS certificate required.",
            ),
        };
        if english { en } else { zh }
    }
}

pub(super) struct DirectMedia {
    pub(super) source: ReadSource,
    pub(super) size: u64,
    pub(super) expires: Instant,
    pub(super) cancel: CancelToken,
    pub(super) title: String,
}

impl DirectMedia {
    pub(super) fn grant(&self) -> Result<ReadHandle, ReadError> {
        self.source
            .grant(ReadPurpose::Open, 0..self.size, self.expires)
    }
}

pub(super) enum ProbeOutcome {
    /// Cross-origin redirect detected (already checked against SSRF/downgrade
    /// and with credentials stripped). User must explicitly approve the new
    /// canonical origin + path before any bytes are fetched.
    NeedsApproval(DirectReview),
    /// Bounded metadata verified on the approved origin; ready for `media::prepare`.
    Ready(DirectMedia),
}

fn parse_total_from_content_range(header: &str) -> Option<u64> {
    let rest = header.strip_prefix("bytes 0-0/")?;
    parse_decimal_u64(rest)
}

fn safe_title(url: &Url) -> String {
    url.path_segments()
        .and_then(|mut s| s.rfind(|seg| !seg.is_empty()))
        .filter(|seg| {
            !seg.is_empty() && seg.len() <= 128 && !iris_base::text::has_control_or_bidi(seg)
        })
        .unwrap_or("Direct media")
        .to_owned()
}

fn check_redirect_hop(
    current_url: &Url,
    initial_destination: HttpDestination,
    location: &str,
) -> Result<(Url, HttpDestination), DirectError> {
    let joined = current_url
        .join(location)
        .map_err(|_| DirectError::RedirectBlocked)?;
    let next_url = validate_parsed_stream_url(joined).map_err(|_| DirectError::RedirectBlocked)?;
    if current_url.scheme() == "https" && next_url.scheme() != "https" {
        return Err(DirectError::RedirectBlocked);
    }
    let next_dest = classify_destination(&next_url).map_err(|_| DirectError::RedirectBlocked)?;
    // Public origins may NEVER jump into private or loopback networks.
    if initial_destination == HttpDestination::Public && next_dest != HttpDestination::Public {
        return Err(DirectError::RedirectBlocked);
    }
    Ok((next_url, next_dest))
}

fn strip_cross_origin_headers(
    headers: &mut BTreeMap<String, String>,
    initial_origin: &url::Origin,
    current_origin: &url::Origin,
) {
    if current_origin != initial_origin {
        headers.retain(|k, _| {
            !k.eq_ignore_ascii_case("authorization")
                && !k.eq_ignore_ascii_case("cookie")
                && !k.eq_ignore_ascii_case("proxy-authorization")
        });
    }
}

/// Probe an explicitly reviewed direct URL on a background worker.
/// Follows at most `MAX_REDIRECTS` same-origin hops, stopping for fresh user
/// approval whenever the origin changes, and enforces `http_scope` at every hop.
pub(super) fn probe(
    review: DirectReview,
    profile: u64,
    cancel: CancelToken,
) -> Result<ProbeOutcome, DirectError> {
    probe_with_headers(review, profile, cancel, BTreeMap::new(), Probe::Playback)
}

#[derive(Clone, Copy)]
enum Probe {
    Playback,
    #[cfg(feature = "devtools")]
    Archive,
    #[cfg(test)]
    FollowCrossOrigin,
}

fn probe_with_headers(
    review: DirectReview,
    profile: u64,
    cancel: CancelToken,
    mut headers: BTreeMap<String, String>,
    purpose: Probe,
) -> Result<ProbeOutcome, DirectError> {
    let (head_only, limit, allow_cross_origin) = match purpose {
        Probe::Playback => (false, MAX_BYTES, false),
        #[cfg(feature = "devtools")]
        Probe::Archive => (true, u64::from(u32::MAX), false),
        #[cfg(test)]
        Probe::FollowCrossOrigin => (false, MAX_BYTES, true),
    };
    if cancel.is_cancelled() {
        return Err(DirectError::Cancelled);
    }
    let initial_origin = review.url.origin();
    let initial_destination = review.destination;
    let mut cur_url = review.url.clone();
    let mut cur_dest = review.destination;
    let expires = Instant::now() + Duration::from_secs(LEASE_SECS);
    let probe_deadline = expires.min(Instant::now() + Duration::from_secs(PROBE_TIMEOUT_SECS));

    for hop in 0..=MAX_REDIRECTS {
        if cancel.is_cancelled() {
            return Err(DirectError::Cancelled);
        }
        strip_cross_origin_headers(&mut headers, &initial_origin, &cur_url.origin());
        let scope = http_scope(
            ProfileMode::Normal,
            cur_url.as_str(),
            cur_dest,
            cancel.clone(),
        )
        .map_err(|_| DirectError::RedirectBlocked)?;
        let stream = open_stream_hop(
            Request {
                method: "HEAD",
                url: cur_url.clone(),
                headers: &headers,
                body: None,
                range: None,
            },
            &scope,
            &cancel,
            probe_deadline,
        )
        .map_err(|_| {
            if cancel.is_cancelled() {
                DirectError::Cancelled
            } else {
                DirectError::Transport
            }
        })?;

        if matches!(stream.status, 301 | 302 | 303 | 307 | 308) {
            if head_only {
                return Err(DirectError::RedirectBlocked);
            }
            let Some(loc) = stream.headers.get("location").filter(|s| !s.is_empty()) else {
                return Err(DirectError::Response);
            };
            if hop == MAX_REDIRECTS {
                return Err(DirectError::TooManyRedirects);
            }
            let (next_url, next_dest) = check_redirect_hop(&cur_url, initial_destination, loc)?;
            let origin_changed = next_url.origin() != cur_url.origin();
            if origin_changed {
                strip_cross_origin_headers(&mut headers, &initial_origin, &next_url.origin());
                if !allow_cross_origin {
                    return Ok(ProbeOutcome::NeedsApproval(DirectReview {
                        url: next_url,
                        destination: next_dest,
                        redirected_from: Some(review.canonical_origin_path()),
                    }));
                }
            }
            cur_url = next_url;
            cur_dest = next_dest;
            continue;
        }

        let (size, etag) = match stream.status {
            200 => {
                let size = stream
                    .headers
                    .get("content-length")
                    .and_then(|v| parse_decimal_u64(v))
                    .ok_or(DirectError::Response)?;
                let etag = stream
                    .headers
                    .get("etag")
                    .filter(|t| strong_http_revision(t))
                    .cloned()
                    .ok_or(DirectError::Response)?;
                (size, etag)
            }
            405 | 501 if !head_only => {
                // Server disallows HEAD: fall back to a strictly bounded 1-byte
                // range probe and refuse any non-206 full-body response.
                let range_stream = open_stream_once(
                    Request {
                        method: "GET",
                        url: cur_url.clone(),
                        headers: &headers,
                        body: None,
                        range: Some("bytes=0-0"),
                    },
                    &scope,
                    &cancel,
                    probe_deadline,
                )
                .map_err(|_| DirectError::Transport)?;
                if range_stream.status != 206 {
                    return Err(DirectError::Response);
                }
                let size = range_stream
                    .headers
                    .get("content-range")
                    .and_then(|v| parse_total_from_content_range(v))
                    .ok_or(DirectError::Response)?;
                let etag = range_stream
                    .headers
                    .get("etag")
                    .filter(|t| strong_http_revision(t))
                    .cloned()
                    .ok_or(DirectError::Response)?;
                (size, etag)
            }
            401 | 403 => return Err(DirectError::Denied),
            _ => return Err(DirectError::Response),
        };

        if size == 0 || size > limit {
            return Err(DirectError::Oversize);
        }
        let source_id = NEXT_DIRECT_SOURCE
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| DirectError::Denied)?;
        let source = ReadSource::from_http(
            ResourceId {
                profile,
                account: 0,
                source: source_id,
                object: 1,
                revision: 1,
                representation: 0,
            },
            HttpSelection {
                mode: ProfileMode::Normal,
                url: cur_url.as_str(),
                destination: cur_dest,
                size,
                etag: &etag,
                auth: HttpAuth::Anonymous,
            },
        )
        .map_err(|_| DirectError::Response)?
        .no_store();
        source
            .revoke_with(&cancel)
            .map_err(|_| DirectError::Cancelled)?;
        return Ok(ProbeOutcome::Ready(DirectMedia {
            source,
            size,
            expires,
            cancel,
            title: safe_title(&cur_url),
        }));
    }
    Err(DirectError::TooManyRedirects)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{startup::Mode, ui::sources::media};
    use std::{
        io::{BufRead, BufReader, ErrorKind, Write},
        net::{Ipv4Addr, SocketAddr, TcpListener},
    };

    fn bind_loopback() -> (TcpListener, SocketAddr) {
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        server.set_nonblocking(true).unwrap();
        let addr = server.local_addr().unwrap();
        (server, addr)
    }

    pub(in crate::ui::sources) fn read_http_request(
        server: &TcpListener,
    ) -> (std::net::TcpStream, String) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let stream = loop {
            match server.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for HTTP request"
                    );
                    std::thread::park_timeout(Duration::from_millis(2));
                }
                Err(err) => panic!("accept failed: {err}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut req = String::new();
        while !req.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut req).unwrap() > 0);
        }
        (stream, req)
    }

    fn tiny_wav() -> Vec<u8> {
        let mut pcm = b"RIFF".to_vec();
        pcm.extend_from_slice(&44u32.to_le_bytes());
        pcm.extend_from_slice(
            b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data",
        );
        pcm.extend_from_slice(&8u32.to_le_bytes());
        pcm.extend_from_slice(&[0u8; 8]);
        pcm
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn archive_head_uses_the_zip32_limit_without_starting_a_download() {
        let (server, addr) = bind_loopback();
        let size = 512u64 << 20;
        let review = DirectReview::new(&format!("http://{addr}/book.cbz")).unwrap();
        let cancel = CancelToken::new();
        let media = std::thread::scope(|s| {
            let probe = s.spawn(|| {
                review.archive(7, cancel.clone(), Instant::now() + Duration::from_secs(60))
            });
            let (mut socket, request) = read_http_request(&server);
            assert!(request.starts_with("HEAD /book.cbz HTTP/1.1\r\n"));
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nETag: \"book\"\r\n\r\n"
            )
            .unwrap();
            probe.join().unwrap().unwrap()
        });
        assert_eq!(media.size, size);
        let grant = media
            .source
            .grant(ReadPurpose::Open, 0..size, media.expires)
            .unwrap();
        assert!(!grant.cacheable());
        cancel.cancel();
        assert_eq!(grant.check(), Err(ReadError::Revoked));
        assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn no_profile_cannot_probe_an_archive_even_on_an_allowed_local_address() {
        let (server, addr) = bind_loopback();
        let review = DirectReview::new(&format!("http://{addr}/book.cbz")).unwrap();
        let expires = Instant::now() + Duration::from_secs(60);
        let result = super::super::session::tests::save::local(&server, || {
            review.archive(0, CancelToken::new(), expires)
        });
        assert_eq!(result.err(), Some(ReadError::Denied));
        assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn archive_never_follows_redirects_or_falls_back_when_head_or_revision_is_missing() {
        let (server, addr) = bind_loopback();
        let expires = Instant::now() + Duration::from_secs(60);
        let review = DirectReview::new(&format!("http://{addr}/book.cbz")).unwrap();
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert!(review.clone().archive(7, cancelled, expires).is_err());
        for url in [
            "https://cdn.example.invalid/book.cbz".to_owned(),
            format!("http://{addr}/book.cbz?token=private"),
        ] {
            let review = DirectReview::new(&url).unwrap();
            assert!(!review.allows_archive());
            assert_eq!(
                review.archive(7, CancelToken::new(), expires).err(),
                Some(ReadError::Denied)
            );
        }
        assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        for response in [
            "302 Found\r\nLocation: /different.cbz\r\nContent-Length: 0",
            "405 Method Not Allowed\r\nContent-Length: 0",
            "200 OK\r\nETag: W/\"weak\"\r\nContent-Length: 409",
            "200 OK\r\nETag: \"v1\"\r\nContent-Length: 4294967296",
        ] {
            std::thread::scope(|s| {
                let check = s.spawn(|| review.clone().archive(7, CancelToken::new(), expires));
                let (mut socket, request) = read_http_request(&server);
                assert!(request.starts_with("HEAD /book.cbz HTTP/1.1\r\n"));
                write!(socket, "HTTP/1.1 {response}\r\n\r\n").unwrap();
                assert!(check.join().unwrap().is_err());
            });
            assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        }
    }

    #[test]
    fn direct_review_rejects_public_http_credentials_fragments_and_reserved_loopback_ports() {
        for bad in [
            "",
            "http://example.invalid/clip.wav",
            "https://user:pass@example.invalid/clip.wav",
            "https://example.invalid/clip.wav#frag",
            "http://127.0.0.1:80/clip.wav",
            "http://169.254.169.254/latest/meta-data/",
        ] {
            assert_eq!(DirectReview::new(bad), Err(DirectError::Address));
        }
        let public = DirectReview::new("https://cdn.example.invalid/media/clip.wav?tok=1").unwrap();
        assert_eq!(public.destination, HttpDestination::Public);
        assert_eq!(
            public.canonical_origin_path(),
            "https://cdn.example.invalid/media/clip.wav"
        );
        assert!(
            public.warning(false).contains("公网 HTTPS")
                && public.warning(true).contains("public HTTPS")
        );
    }

    #[test]
    fn public_to_private_and_https_to_http_redirects_are_blocked() {
        let public_url = Url::parse("https://cdn.example.invalid/start.wav").unwrap();
        for blocked in [
            "http://cdn.example.invalid/start.wav",
            "https://127.0.0.1:8443/internal.wav",
            "https://10.0.0.5:8443/internal.wav",
            "https://[::1]:8443/internal.wav",
        ] {
            assert_eq!(
                check_redirect_hop(&public_url, HttpDestination::Public, blocked),
                Err(DirectError::RedirectBlocked)
            );
        }
        let (ok_url, ok_dest) = check_redirect_hop(
            &public_url,
            HttpDestination::Public,
            "https://media.example.invalid/final.wav",
        )
        .unwrap();
        assert_eq!(
            (ok_url.as_str(), ok_dest),
            (
                "https://media.example.invalid/final.wav",
                HttpDestination::Public
            )
        );
    }

    #[test]
    fn cross_origin_redirect_strips_credentials_and_requires_explicit_user_approval() {
        let (origin_a, addr_a) = bind_loopback();
        let (origin_b, addr_b) = bind_loopback();

        let review = DirectReview::new(&format!("http://{addr_a}/short")).unwrap();
        let mut auth = BTreeMap::new();
        auth.insert("Authorization".into(), "Bearer secret-token".into());
        auth.insert("Cookie".into(), "sid=topsecret".into());

        // First: default behavior stops at the cross-origin hop and asks for explicit approval
        // without contacting origin B at all.
        let outcome = std::thread::scope(|s| {
            let server = s.spawn(|| {
                let (mut stream, req) = read_http_request(&origin_a);
                assert!(req.starts_with("HEAD /short HTTP/1.1\r\n"));
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{addr_b}/clip.wav\r\nContent-Length: 0\r\n\r\n"
                );
                stream.write_all(resp.as_bytes()).unwrap();
            });
            let result = probe_with_headers(review.clone(), 7, CancelToken::new(), auth.clone(), Probe::Playback);
            server.join().unwrap();
            result
        })
        .unwrap();

        assert_eq!(origin_b.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        let ProbeOutcome::NeedsApproval(next_review) = outcome else {
            panic!("expected explicit approval prompt on cross-origin redirect");
        };
        assert_eq!(
            next_review.canonical_origin_path(),
            format!("http://{addr_b}/clip.wav")
        );
        assert_eq!(
            next_review.redirected_from(),
            Some(format!("http://{addr_a}/short").as_str())
        );

        // Second: even if following across origins, Authorization and Cookie are stripped
        // before contacting origin B.
        let wav = tiny_wav();
        let outcome = std::thread::scope(|s| {
            let sa = s.spawn(|| {
                let (mut stream, req) = read_http_request(&origin_a);
                assert!(req.contains("Authorization: Bearer secret-token"));
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{addr_b}/clip.wav\r\nContent-Length: 0\r\n\r\n"
                );
                stream.write_all(resp.as_bytes()).unwrap();
            });
            let sb = s.spawn(|| {
                let (mut stream, req) = read_http_request(&origin_b);
                assert!(req.starts_with("HEAD /clip.wav HTTP/1.1\r\n"));
                assert!(!req.to_ascii_lowercase().contains("authorization:"));
                assert!(!req.to_ascii_lowercase().contains("cookie:"));
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\n\r\n",
                    wav.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
            });
            let result = probe_with_headers(review, 7, CancelToken::new(), auth, Probe::FollowCrossOrigin);
            sa.join().unwrap();
            sb.join().unwrap();
            result
        })
        .unwrap();
        assert!(matches!(outcome, ProbeOutcome::Ready(_)));
    }

    #[test]
    fn same_origin_redirect_stages_verified_wav_and_rejects_oversize_or_full_200_fallback() {
        let (server, addr) = bind_loopback();
        let wav = tiny_wav();
        let review = DirectReview::new(&format!("http://{addr}/short")).unwrap();
        let scope = crate::startup::Scope::acquire(Mode::Normal).unwrap();
        let root = media::SourceRoot::capture(&scope)
            .for_window(Mode::Normal)
            .unwrap();

        let ready = std::thread::scope(|s| {
            let srv = s.spawn(|| {
                let (mut s1, req1) = read_http_request(&server);
                assert!(req1.starts_with("HEAD /short HTTP/1.1\r\n"));
                s1.write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /audio/clip.wav\r\nContent-Length: 0\r\n\r\n",
                )
                .unwrap();
                let (mut s2, req2) = read_http_request(&server);
                assert!(req2.starts_with("HEAD /audio/clip.wav HTTP/1.1\r\n"));
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\n\r\n",
                    wav.len()
                );
                s2.write_all(resp.as_bytes()).unwrap();
            });
            let res = probe(review, 7, CancelToken::new());
            srv.join().unwrap();
            res
        })
        .unwrap();

        let ProbeOutcome::Ready(media_item) = ready else {
            panic!("expected ready media after same-origin redirect");
        };
        assert_eq!(media_item.title, "clip.wav");
        let grant = media_item.grant().unwrap();
        assert!(!grant.cacheable());
        let staged = std::thread::scope(|s| {
            let srv = s.spawn(|| {
                let (mut s3, req3) = read_http_request(&server);
                assert!(req3.starts_with("GET /audio/clip.wav HTTP/1.1\r\n"));
                let range = format!("0-{}", wav.len() - 1);
                let mut wire = format!(
                    "HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes {range}/{}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n",
                    wav.len(),
                    wav.len()
                )
                .into_bytes();
                wire.extend_from_slice(&wav);
                s3.write_all(&wire).unwrap();
            });
            let res = media::prepare_direct(root, grant);
            srv.join().unwrap();
            res
        })
        .unwrap();
        assert_eq!(std::fs::read(&staged.path).unwrap(), wav);
        drop(staged);

        // Oversize HEAD is rejected without ever issuing a GET.
        let oversize = DirectReview::new(&format!("http://{addr}/huge.wav")).unwrap();
        let err = std::thread::scope(|s| {
            let srv = s.spawn(|| {
                let (mut s1, _) = read_http_request(&server);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\n\r\n",
                    MAX_BYTES + 1
                );
                s1.write_all(resp.as_bytes()).unwrap();
            });
            let res = probe(oversize, 7, CancelToken::new());
            srv.join().unwrap();
            res
        })
        .err();
        assert_eq!(err, Some(DirectError::Oversize));

        // 405 HEAD -> 1-byte range GET returning 200 full body is rejected.
        let bad_range = DirectReview::new(&format!("http://{addr}/nohead.wav")).unwrap();
        let err = std::thread::scope(|s| {
            let srv = s.spawn(|| {
                let (mut s1, _) = read_http_request(&server);
                s1.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
                    .unwrap();
                let (mut s2, req2) = read_http_request(&server);
                assert!(req2.contains("Range: bytes=0-0\r\n"));
                s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 52\r\nETag: \"v1\"\r\n\r\n")
                    .unwrap();
            });
            let res = probe(bad_range, 7, CancelToken::new());
            srv.join().unwrap();
            res
        })
        .err();
        assert_eq!(err, Some(DirectError::Response));
        scope.finish().unwrap();
    }

    #[test]
    fn direct_error_messages_are_localized_without_url_leaks() {
        for err in [
            DirectError::Address,
            DirectError::RedirectBlocked,
            DirectError::TooManyRedirects,
            DirectError::Denied,
            DirectError::Cancelled,
            DirectError::Transport,
            DirectError::Oversize,
            DirectError::Response,
        ] {
            assert!(!err.message(false).is_empty());
            assert!(err.message(true).is_ascii());
            assert!(!err.message(true).contains("://"));
        }
    }
}
