//! Read-only host adapter for a user-reviewed collection. It receives an exact
//! connection scope from desktop assembly. No plugin receives that scope,
//! credentials or a way to choose a request method or arbitrary child URL.
mod listing;
#[cfg(test)]
mod tests;

use iris_base::net::http_client::{
    HttpCancel, NetworkScope, Request, open_stream_once, read_bounded,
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

    /// Worker only. A single Depth 1 exchange. No fallback to a broader
    /// collection, no redirect, cookies, credential discovery or partial page.
    pub fn list(
        &self,
        scope: &NetworkScope,
        cancel: &HttpCancel,
        expires: Instant,
    ) -> Result<Vec<Entry>, Error> {
        if scope.source() != &self.url {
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
        let headers = BTreeMap::from([
            ("Depth".into(), "1".into()),
            (
                "Content-Type".into(),
                "application/xml; charset=utf-8".into(),
            ),
        ]);
        let mut stream = open_stream_once(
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
        .map_err(|_| Error::Transport)?;
        match stream.status {
            207 => {}
            401 | 403 | 300..=399 => return Err(Error::Denied),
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
