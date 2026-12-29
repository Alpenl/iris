//! Exact-object HTTP reads. No speculative request or implicit fallback to a full GET.
mod cache;
mod response;

use std::{
    any::Any,
    collections::BTreeMap,
    net::SocketAddr,
    ops::Range,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use iris_base::net::{
    http_client::{
        AddressKind, ConnectionPolicy, HttpCancel, HttpClientError, NetworkScope, Request,
        address_kind, open_stream_once_checked, read_bounded, validate_header_pairs,
        validate_stream_url,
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
    /// Only sent on the exact approved HTTPS request.
    pub authorization: Option<&'a str>,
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

pub(super) struct Remote {
    scope: NetworkScope,
    destination: HttpDestination,
    headers: BTreeMap<String, String>,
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
    let literal = match target.host() {
        Some(Host::Ipv4(ip)) => Some(ip.into()),
        Some(Host::Ipv6(ip)) => Some(ip.into()),
        _ => None,
    };
    if let Some(ip) = literal {
        policy
            .check_address(&target, SocketAddr::new(ip, port))
            .map_err(|_| ReadError::Denied)?;
    }
    NetworkScope::authorized(target, Arc::new(policy)).map_err(|_| ReadError::Denied)
}

impl Remote {
    pub(super) fn new(selection: HttpSelection<'_>, cancel: HttpCancel) -> Result<Self, ReadError> {
        let scope = http_scope(selection.mode, selection.url, selection.destination, cancel)?;
        if !strong_http_revision(selection.etag)
            || (selection.authorization.is_some() && scope.source().scheme() != "https")
        {
            return Err(ReadError::Denied);
        }
        let pairs = std::iter::once(("If-Match", selection.etag)).chain(
            selection
                .authorization
                .map(|value| ("Authorization", value)),
        );
        validate_header_pairs(pairs.clone()).map_err(|_| ReadError::Denied)?;
        let headers = pairs
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        Ok(Self {
            scope,
            destination: selection.destination,
            headers,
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
        if self.headers.contains_key("Authorization")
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
            || self.headers.contains_key("Authorization")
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
            self.headers.get("If-Match")?.as_bytes(),
        ]))
    }

    pub(super) fn clear_cache(&self) {
        self.cache.clear();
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
        let mut stream = open_stream_once_checked(
            Request {
                method: "GET",
                url: self.scope.source().clone(),
                headers: &self.headers,
                body: None,
                range: Some(&range),
            },
            &self.scope,
            cancel,
            deadline,
            recheck,
        )
        .map_err(request_error)?;
        let ttl = response::fresh_for(&stream.headers);
        if !response::may_store(&stream.headers) {
            reader.source.cacheable.store(false, Ordering::Release);
        }
        if ttl.is_none() {
            self.cache.clear();
        }
        response::verify(
            stream.status,
            &stream.headers,
            requested,
            &self.headers["If-Match"],
        )?;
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
