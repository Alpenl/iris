//! Exact-object HTTP reads. No speculative request or implicit fallback to a full GET.
mod cache;
mod response;

use std::{
    any::Any,
    collections::BTreeMap,
    net::SocketAddr,
    ops::Range,
    sync::{Arc, Mutex, PoisonError, atomic::Ordering},
    time::{Duration, Instant},
};

use iris_base::net::{
    http_auth::{DigestChallenge, HttpAuth, SecretString},
    http_client::{
        AddressKind, ConnectionPolicy, HttpCancel, HttpClientError, HttpProxyMode, NetworkScope,
        Request, address_kind, http_request_target, open_stream_once_checked, read_bounded,
        validate_header_pairs, validate_stream_url,
    },
    range::HttpRange,
};
use iris_core::ProfileMode;
use url::{Host, Url};

use super::{ReadError, ReadHandle};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpDestination {
    Public,
    /// Only the explicitly confirmed NAS or local service, including its port.
    ConfirmedLocal(SocketAddr),
}

/// Host-side transport binding. Never expose to a viewer.
pub struct HttpSelection<'a> {
    pub mode: ProfileMode,
    pub url: &'a str,
    pub destination: HttpDestination,
    pub size: u64,
    pub etag: &'a str,
    /// Host-owned authentication credentials. Permitted on `https://`, or on
    /// `http://` only for `HttpDestination::ConfirmedLocal`. Never forwarded
    /// across redirects or exposed to viewers.
    pub auth: HttpAuth,
}

/// Display clients may use this to avoid asking for an unusable approval.
/// Creating a source always repeats the check on the selected representation.
pub fn strong_http_revision(etag: &str) -> bool {
    response::strong_tag(etag)
}

struct DestinationPolicy {
    target: Url,
    destination: HttpDestination,
    cancel: HttpCancel,
}

enum AuthSession {
    Basic(SecretString),
    Digest {
        challenge: DigestChallenge,
        next_nc: u32,
    },
}

pub(super) struct Remote {
    scope: NetworkScope,
    destination: HttpDestination,
    etag: String,
    auth: HttpAuth,
    auth_session: Mutex<Option<AuthSession>>,
    cache: cache::Cache,
}

// Never expose the network client's context (which can include the request URL).
// A rejected redirect or malformed framing must not turn into a retryable outage.
fn request_error(error: anyhow::Error) -> ReadError {
    match error.downcast_ref::<HttpClientError>() {
        Some(HttpClientError::Denied) => ReadError::Denied,
        Some(HttpClientError::Cancelled | HttpClientError::Timeout) => ReadError::Transport,
        None if error.is::<std::io::Error>() => ReadError::Transport,
        None => ReadError::InvalidResponse,
    }
}

impl ConnectionPolicy for DestinationPolicy {
    fn check_url(&self, url: &Url) -> anyhow::Result<()> {
        if self.cancel.is_cancelled() || url != &self.target {
            return Err(HttpClientError::Denied.into());
        }
        Ok(())
    }

    fn check_address(&self, url: &Url, addr: SocketAddr) -> anyhow::Result<()> {
        self.check_url(url)?;
        let kind = address_kind(addr.ip());
        let approved = match self.destination {
            HttpDestination::Public => kind == AddressKind::Public,
            HttpDestination::ConfirmedLocal(peer) => {
                addr == peer
                    && match kind {
                        AddressKind::Private => true,
                        AddressKind::Loopback => peer.port() >= 1024,
                        _ => false,
                    }
            }
        };
        if url.port_or_known_default() != Some(addr.port()) || !approved {
            return Err(HttpClientError::Denied.into());
        }
        Ok(())
    }

    fn cancel(&self) -> &HttpCancel {
        &self.cancel
    }

    fn reserve_dns(&self) -> anyhow::Result<Box<dyn Any + Send + Sync>> {
        // iris-base deduplicates lookups and charges its process-wide DNS worker cap.
        self.check_url(&self.target)?;
        Ok(Box::new(()))
    }

    fn bypass_proxy(&self, _url: &Url) -> bool {
        matches!(self.destination, HttpDestination::ConfirmedLocal(_))
    }
}

/// Host-side connection policy for one explicit read or directory request.
/// This does not perform I/O, grant a reader, or allow a second request URL.
pub fn http_scope(
    mode: ProfileMode,
    url: &str,
    destination: HttpDestination,
    cancel: HttpCancel,
) -> Result<NetworkScope, ReadError> {
    if mode != ProfileMode::Normal {
        return Err(ReadError::Denied);
    }
    let target = validate_stream_url(url).map_err(|_| ReadError::Denied)?;
    if !target.username().is_empty() || target.password().is_some() || target.fragment().is_some() {
        return Err(ReadError::Denied);
    }
    let policy = DestinationPolicy {
        target: target.clone(),
        destination,
        cancel,
    };
    let port = target.port_or_known_default().ok_or(ReadError::Denied)?;
    if let HttpDestination::ConfirmedLocal(peer) = destination {
        policy
            .check_address(&target, peer)
            .map_err(|_| ReadError::Denied)?;
    }
    if let Some(ip) = match target.host() {
        Some(Host::Ipv4(ip)) => Some(std::net::IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => Some(std::net::IpAddr::V6(ip)),
        _ => None,
    } {
        policy
            .check_address(&target, SocketAddr::new(ip, port))
            .map_err(|_| ReadError::Denied)?;
    }
    NetworkScope::authorized(target, Arc::new(policy)).map_err(|_| ReadError::Denied)
}

fn validate_header(name: &str, value: &str) -> Result<(), ReadError> {
    validate_header_pairs(std::iter::once((name, value))).map_err(|_| ReadError::Denied)
}

impl Remote {
    pub(super) fn new(selection: HttpSelection<'_>, cancel: HttpCancel) -> Result<Self, ReadError> {
        let scope = http_scope(selection.mode, selection.url, selection.destination, cancel)?;
        let confirmed_local = matches!(selection.destination, HttpDestination::ConfirmedLocal(_));
        if !strong_http_revision(selection.etag)
            || !selection
                .auth
                .scheme_allowed(scope.source().scheme(), confirmed_local)
        {
            return Err(ReadError::Denied);
        }
        validate_header("If-Match", selection.etag)?;
        if let Some(preemptive) = selection
            .auth
            .preemptive_header()
            .map_err(|_| ReadError::Denied)?
        {
            validate_header("Authorization", &preemptive)?;
        }
        Ok(Self {
            scope,
            destination: selection.destination,
            etag: selection.etag.to_owned(),
            auth: selection.auth,
            auth_session: Mutex::new(None),
            cache: cache::Cache::default(),
        })
    }

    /// For a reviewed local VOD, compare already granted endpoints. This
    /// does not resolve an address or carry headers to another resource.
    pub(super) fn local_vod_target(&self) -> Result<(&Url, SocketAddr), ReadError> {
        let HttpDestination::ConfirmedLocal(peer) = self.destination else {
            return Err(ReadError::Denied);
        };
        let url = self.scope.source();
        if self.auth.is_authenticated()
            || url.query().is_some()
            || !matches!(url.host(), Some(Host::Ipv4(_) | Host::Ipv6(_)))
        {
            return Err(ReadError::Denied);
        }
        Ok((url, peer))
    }

    pub(super) fn resume_binding(&self, id: &super::ResourceId) -> Option<[u8; 32]> {
        let url = self.scope.source();
        if id.profile == 0
            || id.account != 0
            || self.auth.is_authenticated()
            || url.query().is_some()
        {
            return None;
        }
        // Session-local object/revision numbers are deliberately not stable.
        // Rebind the exact anonymous DAV resource and strong validator after
        // a new approval, without retaining a URL, validator or network grant.
        let peer = match self.destination {
            HttpDestination::Public => String::new(),
            HttpDestination::ConfirmedLocal(peer) => peer.to_string(),
        };
        Some(iris_base::fs_util::new_file::checkpoint_digest(&[
            b"anonymous-http-identity-v1",
            peer.as_bytes(),
            &id.profile.to_be_bytes(),
            &id.representation.to_be_bytes(),
            url.as_str().as_bytes(),
            self.etag.as_bytes(),
        ]))
    }

    fn auth_lock(&self) -> std::sync::MutexGuard<'_, Option<AuthSession>> {
        self.auth_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn set_auth_session(&self, session: Option<AuthSession>) {
        *self.auth_lock() = session;
    }

    pub(super) fn clear_cache(&self) {
        self.cache.clear();
        self.set_auth_session(None);
    }

    fn initial_headers(
        &self,
        request_uri: &str,
    ) -> Result<(BTreeMap<String, String>, bool), ReadError> {
        let mut headers = BTreeMap::from([("If-Match".to_owned(), self.etag.clone())]);
        let cached = {
            let mut guard = self.auth_lock();
            match guard.as_mut() {
                Some(AuthSession::Basic(header)) => Some((header.expose().to_owned(), true)),
                Some(AuthSession::Digest { challenge, next_nc }) => {
                    let nc = *next_nc;
                    if let Some(next) = nc.checked_add(1) {
                        *next_nc = next;
                        let challenge = challenge.clone();
                        drop(guard);
                        let value = self
                            .auth
                            .authorize_digest(&challenge, "GET", request_uri, nc)
                            .map_err(|_| ReadError::Denied)?;
                        Some((value, false))
                    } else {
                        *guard = None;
                        None
                    }
                }
                None => None,
            }
        };
        let (auth_header, sent_basic) = match cached {
            Some((value, sent_basic)) => (Some(value), sent_basic),
            None => {
                let preemptive = self
                    .auth
                    .preemptive_header()
                    .map_err(|_| ReadError::Denied)?;
                let sent_basic = preemptive.is_some();
                (preemptive, sent_basic)
            }
        };
        if let Some(value) = auth_header {
            validate_header("Authorization", &value)?;
            headers.insert("Authorization".to_owned(), value);
        }
        Ok((headers, sent_basic))
    }

    fn challenge_headers(
        &self,
        www_authenticate: &str,
        request_uri: &str,
    ) -> Result<BTreeMap<String, String>, ReadError> {
        let auth_value = if let Ok(challenge) = self.auth.parse_digest_challenge(www_authenticate) {
            let value = self
                .auth
                .authorize_digest(&challenge, "GET", request_uri, 1)
                .map_err(|_| ReadError::Denied)?;
            self.set_auth_session(Some(AuthSession::Digest {
                challenge,
                next_nc: 2,
            }));
            value
        } else {
            let value = self
                .auth
                .respond_to_challenge(www_authenticate, "GET", request_uri, 1)
                .map_err(|_| ReadError::Denied)?;
            if value.starts_with("Basic ")
                && let Ok(secret) = SecretString::new(value.clone())
            {
                self.set_auth_session(Some(AuthSession::Basic(secret)));
            }
            value
        };
        validate_header("Authorization", &auth_value)?;
        Ok(BTreeMap::from([
            ("If-Match".to_owned(), self.etag.clone()),
            ("Authorization".to_owned(), auth_value),
        ]))
    }

    pub(super) fn read(
        &self,
        bytes: Range<u64>,
        reader: &ReadHandle,
    ) -> Result<Vec<u8>, ReadError> {
        // ReadScope checked both bounds and the per-call budget before any I/O.
        let (ticket, hit) = self.cache.lookup(reader, &bytes);
        if let Some(hit) = hit
            && reader.cacheable()
        {
            return Ok(hit);
        }
        let cancel = &reader.cancel;
        let expires = reader.scope.expires();
        let size = reader.size();
        let len = bytes.end - bytes.start;
        let requested = HttpRange {
            offset: bytes.start,
            len: Some(len),
            partial: true,
            total: Some(size),
        };
        let range = format!("bytes={}-{}", bytes.start, bytes.end - 1);
        let started = Instant::now();
        let deadline = expires.min(started + Duration::from_secs(30));
        // The transfer may outlive the first grant, but only while the
        // longer one is live. Its earlier cancellation alone cannot wake
        // a silent peer at the remaining reader's subsequent expiry.
        let recheck = reader.members.as_ref().and_then(|[a, b]| {
            let (early, late) = if a.1 <= b.1 { (a, b) } else { (b, a) };
            (early.1 < deadline).then_some((early.1, &late.0))
        });
        let open = |mut headers: BTreeMap<String, String>| {
            let res = open_stream_once_checked(
                Request {
                    method: "GET",
                    url: self.scope.source().clone(),
                    headers: &headers,
                    body: None,
                    range: Some(&range),
                },
                &self.scope,
                cancel,
                deadline,
                recheck,
            )
            .map_err(request_error);
            if let Some(mut auth) = headers.remove("Authorization") {
                iris_base::text::zeroize_string(&mut auth);
            }
            res
        };
        let request_uri = http_request_target(self.scope.source(), &HttpProxyMode::Direct);
        let (headers, sent_basic) = self.initial_headers(&request_uri)?;
        let mut stream = open(headers)?;

        // Single-retry RFC 7616 Digest / Basic challenge-response on the exact
        // same approved NetworkScope (zero redirect following, zero retry loop).
        // Never resend identical Basic credentials that were just rejected.
        if stream.status == 401 && self.auth.is_authenticated() && !sent_basic {
            let www_auth = stream.headers.get("www-authenticate").cloned();
            drop(stream);
            // Clear any stale cached session immediately so a failed or absent
            // challenge cannot leave a rejected Digest nonce pinned in memory.
            self.set_auth_session(None);
            if cancel.is_cancelled() {
                return Err(ReadError::Revoked);
            }
            if Instant::now() >= deadline {
                return Err(ReadError::Expired);
            }
            let www_auth = www_auth.ok_or(ReadError::Denied)?;
            stream = open(self.challenge_headers(&www_auth, &request_uri)?)?;
        }

        if matches!(stream.status, 401 | 403) {
            self.set_auth_session(None);
        }

        let ttl = response::fresh_for(&stream.headers);
        if !response::may_store(&stream.headers) {
            reader.source.cacheable.store(false, Ordering::Release);
        }
        if ttl.is_none() {
            self.cache.clear();
        }
        response::verify(stream.status, &stream.headers, requested, &self.etag)?;
        let body = read_bounded(&mut stream, len as usize, false, cancel, deadline)
            .map_err(request_error)?;
        if body.len() as u64 != len {
            return Err(ReadError::InvalidResponse);
        }
        if let Some(ttl) = ttl {
            self.cache
                .remember(reader, &ticket, bytes.start, &body, started + ttl);
        }
        Ok(body)
    }
}

#[cfg(test)]
mod test_support {
    impl super::Remote {
        pub(in crate::resources) fn has_auth_session(&self) -> bool {
            self.auth_lock().is_some()
        }
    }
}
