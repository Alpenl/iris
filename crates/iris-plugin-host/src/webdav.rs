//! Read-only host adapter for a user-reviewed collection. It receives an exact
//! connection scope from desktop assembly. No plugin receives that scope,
//! credentials or a way to choose a request method or arbitrary child URL.
mod listing;
#[cfg(test)]
mod tests;

pub use iris_base::net::http_auth::{AuthError, HttpAuth as WebDavAuth, SecretString};
use iris_base::net::http_client::{
    HttpCancel, HttpClientError, HttpProxyMode, NetworkScope, Request, http_request_target,
    open_stream_hop, read_bounded, validate_header_pairs,
};
use iris_core::ProfileMode;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;

const PROPERTIES: &[u8] = br#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:displayname/><d:resourcetype/><d:getcontentlength/><d:getetag/></d:prop></d:propfind>"#;
const MAX_XML_BYTES: usize = 32 << 20;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Error {
    Address,
    AuthRequired,
    Denied,
    Limit,
    Response,
    Transport,
    Cancelled,
}

/// The origin and root cannot change on a directory refresh or a parent step.
#[derive(Clone)]
pub struct Folder {
    root: Arc<Url>,
    url: Url,
}

/// Names are display-only. A selected file retains its validated href and the
/// server's validator. Files with missing properties still appear in the list.
pub struct Entry {
    pub name: String,
    pub target: Target,
}

pub enum Target {
    Folder(Folder),
    File {
        url: Url,
        size: Option<u64>,
        etag: Option<String>,
    },
}

impl Folder {
    /// Parse for review without DNS, I/O, ambient credentials or an active grant.
    pub fn review(mode: ProfileMode, raw: &str) -> Result<Self, Error> {
        if mode != ProfileMode::Normal {
            return Err(Error::Denied);
        }
        let url = listing::collection_url(raw).ok_or(Error::Address)?;
        Ok(Self {
            root: Arc::new(url.clone()),
            url,
        })
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    /// The directories of this address by name, outermost first. Only for
    /// display: consent always shows the address itself.
    pub fn names(&self) -> Vec<String> {
        self.url
            .path_segments()
            .into_iter()
            .flatten()
            .filter_map(listing::segment)
            .collect()
    }

    /// Equal URLs approved on separate occasions are separate grants.
    pub fn same_collection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.root, &other.root)
    }

    pub fn parent(&self) -> Option<Self> {
        if self.url == *self.root {
            return None;
        }
        let mut url = self.url.clone();
        let (prefix, _) = self.url.path().strip_suffix('/')?.rsplit_once('/')?;
        url.set_path(&format!("{prefix}/"));
        url.path().starts_with(self.root.path()).then(|| Self {
            root: self.root.clone(),
            url,
        })
    }

    /// Worker only. Anonymous Depth 1 exchange; delegates to [`Self::list_authenticated`].
    pub fn list(
        &self,
        scope: &NetworkScope,
        cancel: &HttpCancel,
        expires: Instant,
    ) -> Result<Vec<Entry>, Error> {
        self.list_authenticated(scope, &WebDavAuth::Anonymous, false, cancel, expires)
    }

    /// Worker only. A single Depth 1 exchange (plus at most one RFC 7616 Digest
    /// or Basic `401` challenge-response retry on the exact same approved scope).
    /// No fallback to a broader collection, no redirect, cookies, credential
    /// discovery, suffix filtering, or partial page.
    pub fn list_authenticated(
        &self,
        scope: &NetworkScope,
        auth: &WebDavAuth,
        allow_local_http_auth: bool,
        cancel: &HttpCancel,
        expires: Instant,
    ) -> Result<Vec<Entry>, Error> {
        if scope.source() != &self.url
            || !auth.scheme_allowed(self.url.scheme(), allow_local_http_auth)
        {
            return Err(Error::Denied);
        }
        let deadline = expires.min(Instant::now() + Duration::from_secs(60));
        let live = || {
            if cancel.is_cancelled() || Instant::now() >= deadline {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        live()?;
        let mut headers = BTreeMap::from([
            ("Depth".into(), "1".into()),
            (
                "Content-Type".into(),
                "application/xml; charset=utf-8".into(),
            ),
        ]);
        let preemptive = auth.preemptive_header().map_err(|_| Error::Denied)?;
        let sent_basic = preemptive.is_some();
        if let Some(preemptive) = preemptive {
            validate_header_pairs(std::iter::once(("Authorization", preemptive.as_str())))
                .map_err(|_| Error::Denied)?;
            headers.insert("Authorization".into(), preemptive);
        }
        let mut stream = open_stream_hop(
            Request {
                method: "PROPFIND",
                url: self.url.clone(),
                headers: &headers,
                body: Some(PROPERTIES),
                range: None,
            },
            scope,
            cancel,
            deadline,
        )
        .map_err(|err| match err.downcast_ref::<HttpClientError>() {
            Some(HttpClientError::Cancelled) => Error::Cancelled,
            Some(HttpClientError::Denied) => Error::Denied,
            _ => Error::Transport,
        })?;

        if stream.status == 401 && auth.is_authenticated() && !sent_basic {
            let www_auth = stream.headers.get("www-authenticate").cloned();
            drop(stream);
            live()?;
            let Some(www_auth) = www_auth else {
                return Err(Error::AuthRequired);
            };
            let request_uri = http_request_target(&self.url, &HttpProxyMode::Direct);
            let retry_auth = auth
                .respond_to_challenge(&www_auth, "PROPFIND", &request_uri, 1)
                .map_err(|_| Error::AuthRequired)?;
            validate_header_pairs(std::iter::once(("Authorization", retry_auth.as_str())))
                .map_err(|_| Error::Denied)?;
            headers.insert("Authorization".into(), retry_auth);
            stream = open_stream_hop(
                Request {
                    method: "PROPFIND",
                    url: self.url.clone(),
                    headers: &headers,
                    body: Some(PROPERTIES),
                    range: None,
                },
                scope,
                cancel,
                deadline,
            )
            .map_err(|err| match err.downcast_ref::<HttpClientError>() {
                Some(HttpClientError::Cancelled) => Error::Cancelled,
                Some(HttpClientError::Denied) => Error::Denied,
                _ => Error::Transport,
            })?;
        }

        match stream.status {
            207 => {}
            401 => return Err(Error::AuthRequired),
            403 | 300..=399 => return Err(Error::Denied),
            _ => return Err(Error::Response),
        }
        if stream.headers.get("content-length").is_some_and(|value| {
            value
                .parse::<usize>()
                .ok()
                .is_none_or(|n| n > MAX_XML_BYTES)
        }) {
            return Err(Error::Limit);
        }
        // Budget one overflow byte for chunked/close-framed replies. Never
        // parse the prefix of an oversized listing as a complete directory.
        let body = read_bounded(&mut stream, MAX_XML_BYTES + 1, true, cancel, deadline)
            .map_err(|_| Error::Response)?;
        live()?;
        let entries = listing::parse(self, &body)?;
        live()?;
        Ok(entries)
    }
}
