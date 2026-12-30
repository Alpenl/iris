//! One anonymous, memory-only browser session. A directory listing conveys
//! names and validators, never a reader. Approval of a file is a separate step.
use iris_app::resources::{
    HttpDestination, HttpSelection, ReadError, ReadPurpose, ReadSource, ResourceId, http_scope,
    related::{RelatedMember, RelatedSelection},
    strong_http_revision,
};
use iris_base::{
    net::http_client::{AddressKind, NetworkScope, address_kind},
    rt::CancelToken,
};
use iris_plugin_host::{
    ProfileMode,
    webdav::{Entry, Error, Folder, Target},
};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use url::Host;

mod identity;
#[cfg(test)]
pub(super) mod tests;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

pub(super) struct Review {
    pub folder: Folder,
    destination: HttpDestination,
}

impl Review {
    /// No lookup or service contact before confirming the normalized target.
    pub fn new(raw: &str) -> Result<Self, Error> {
        let folder = Folder::review(ProfileMode::Normal, raw)?;
        let url = folder.url();
        let ip = match url.host().ok_or(Error::Address)? {
            Host::Domain(_) => None,
            Host::Ipv4(ip) => Some(ip.into()),
            Host::Ipv6(ip) => Some(ip.into()),
        };
        let destination = match ip {
            Some(ip)
                if matches!(
                    address_kind(ip),
                    AddressKind::Private | AddressKind::Loopback
                ) =>
            {
                let port = url.port_or_known_default().ok_or(Error::Address)?;
                HttpDestination::ConfirmedLocal(SocketAddr::new(ip, port))
            }
            _ if url.scheme() == "https" => HttpDestination::Public,
            _ => return Err(Error::Address),
        };
        Ok(Self {
            folder,
            destination,
        })
    }

    pub fn warning(&self, english: bool) -> &'static str {
        match (self.destination, english) {
            (HttpDestination::Public, false) => "此地址只允许连接到公网 HTTPS 服务。",
            (HttpDestination::Public, true) => {
                "This address may connect only to public HTTPS services."
            }
            (_, false) if self.folder.url().scheme() == "http" => {
                "本地直连，HTTP 未加密。仅在可信网络中继续。"
            }
            (_, true) if self.folder.url().scheme() == "http" => {
                "Direct local HTTP connection (unencrypted). Continue only on a trusted network."
            }
            (_, false) => "仅直连以上本地地址和端口，仍需有效的 HTTPS 证书。",
            (_, true) => {
                "Connects directly to this local address and port; valid HTTPS certificate required."
            }
        }
    }

    pub fn approve(self, profile: u64) -> Result<Session, Error> {
        let id = NEXT_SESSION
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|_| Error::Limit)?;
        Ok(Session {
            profile,
            id,
            destination: self.destination,
            folder: self.folder,
            cancel: CancelToken::new(),
            expires: Instant::now() + Duration::from_secs(30 * 60),
            listing: 0,
            rows: Vec::new(),
            objects: HashMap::new(),
        })
    }
}

pub(super) struct Session {
    profile: u64,
    id: u64,
    destination: HttpDestination,
    cancel: CancelToken,
    pub expires: Instant,
    folder: Folder,
    listing: u64,
    rows: Vec<Entry>,
    objects: HashMap<String, identity::Object>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(super) struct Request {
    folder: Folder,
    scope: NetworkScope,
    cancel: CancelToken,
    expires: Instant,
}

pub(super) struct Listing(Folder, Vec<Entry>);

impl Request {
    pub fn run(self) -> Result<Listing, Error> {
        let mut rows = self.folder.list(&self.scope, &self.cancel, self.expires)?;
        for item in &mut rows {
            if let Target::File { etag, .. } = &mut item.target
                && etag
                    .as_deref()
                    .is_some_and(|tag| !strong_http_revision(tag))
            {
                *etag = None;
            }
        }
        Ok(Listing(self.folder, rows))
    }
}

pub(super) struct Selection {
    pub title: String,
    pub source: ReadSource,
    pub size: u64,
    pub expires: Instant,
}

/// A row number is meaningful only for this approved listing. A refresh,
/// even at the same URL and length, requires another explicit selection.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SelectionKey {
    listing: (u64, u64),
    row: usize,
}

impl SelectionKey {
    pub(super) fn current(self, session: Option<&Session>, selected: Option<usize>) -> bool {
        selected == Some(self.row)
            && session.is_some_and(|s| {
                s.listing_id() == self.listing
                    && s.check(&s.folder).is_ok()
                    && matches!(
                        s.rows.get(self.row).map(|item| &item.target),
                        Some(Target::File {
                            size: Some(1..),
                            etag: Some(_),
                            ..
                        })
                    )
            })
    }

    /// Retire only this row. A fresh PROPFIND can make it selectable
    /// again, but a failed GET never starts a refresh or opens a new grant.
    pub(super) fn invalidate(self, session: &mut Session, selected: &mut Option<usize>) -> bool {
        if !self.current(Some(session), *selected) {
            return false;
        }
        let Target::File { etag, .. } = &mut session.rows[self.row].target else {
            return false;
        };
        *etag = None;
        *selected = None;
        true
    }
}

impl Session {
    pub(super) fn selection_key(&self, row: usize) -> SelectionKey {
        SelectionKey {
            listing: self.listing_id(),
            row,
        }
    }

    pub(super) fn confirmed_local(&self) -> bool {
        matches!(self.destination, HttpDestination::ConfirmedLocal(_))
    }

    pub(super) fn cancellation(&self) -> CancelToken {
        self.cancel.clone()
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// An approval involving multiple rows expires on any new listing,
    /// including refreshes where the same row numbers still exist.
    pub(super) fn listing_id(&self) -> (u64, u64) {
        (self.id, self.listing)
    }

    pub fn rows(&self) -> &[Entry] {
        &self.rows
    }

    pub fn folder(&self) -> &Folder {
        &self.folder
    }

    fn check(&self, folder: &Folder) -> Result<(), Error> {
        if !self.folder.same_collection(folder) {
            return Err(Error::Denied);
        }
        if self.cancel.is_cancelled() || Instant::now() >= self.expires {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    pub fn request(&self, folder: Folder) -> Result<Request, Error> {
        self.check(&folder)?;
        let cancel = self.cancel.clone();
        let scope = http_scope(
            ProfileMode::Normal,
            folder.url().as_str(),
            self.destination,
            cancel.clone(),
        )
        .map_err(|_| Error::Denied)?;
        Ok(Request {
            folder,
            scope,
            cancel,
            expires: self.expires,
        })
    }

    pub fn receive(&mut self, Listing(folder, rows): Listing) -> Result<(), Error> {
        self.check(&folder)?;
        self.listing = self.listing.checked_add(1).ok_or(Error::Limit)?;
        self.folder = folder;
        self.rows = rows;
        Ok(())
    }

    /// The index belongs to the exact still-mounted page. No URL, extension,
    /// display name or optional user-supplied path is accepted from the UI.
    pub fn open(&mut self, index: usize) -> Result<Selection, Error> {
        let mut selection = self.select(index)?;
        selection.source = selection.source.no_store();
        Ok(selection)
    }

    /// Issue a `.no_store()` selection bound to an explicit revocation token
    /// owned by the window's remote queue, independent of dialog dismissal.
    pub fn open_with_cancel(
        &mut self,
        index: usize,
        cancel: &CancelToken,
    ) -> Result<Selection, Error> {
        self.check(&self.folder)?;
        let item = self.rows.get(index).ok_or(Error::Denied)?;
        let Target::File {
            url,
            size: Some(size),
            etag: Some(tag),
        } = &item.target
        else {
            return Err(Error::Response);
        };
        let (object, revision) =
            identity::bind(&mut self.objects, url.as_str(), *size, tag).ok_or(Error::Limit)?;
        let source = ReadSource::from_http(
            ResourceId {
                profile: self.profile,
                account: 0,
                source: self.id,
                object,
                revision,
                representation: 0,
            },
            HttpSelection {
                mode: ProfileMode::Normal,
                destination: self.destination,
                url: url.as_str(),
                size: *size,
                etag: tag,
                authorization: None,
            },
        )
        .map_err(|_| Error::Response)?
        .no_store();
        source.revoke_with(cancel).map_err(|_| Error::Cancelled)?;
        Ok(Selection {
            title: item.name.clone(),
            source,
            size: *size,
            expires: self.expires,
        })
    }

    /// The save worker retains this selection only for one approved output.
    /// Reuse and pausing remain subject to each response's cache directives.
    pub fn select(&mut self, index: usize) -> Result<Selection, Error> {
        self.check(&self.folder)?;
        let item = self.rows.get(index).ok_or(Error::Denied)?;
        let Target::File {
            url,
            size: Some(size),
            etag: Some(tag),
        } = &item.target
        else {
            return Err(Error::Response);
        };
        let (object, revision) =
            identity::bind(&mut self.objects, url.as_str(), *size, tag).ok_or(Error::Limit)?;
        let source = ReadSource::from_http(
            ResourceId {
                profile: self.profile,
                account: 0,
                source: self.id,
                object,
                revision,
                representation: 0,
            },
            HttpSelection {
                mode: ProfileMode::Normal,
                destination: self.destination,
                url: url.as_str(),
                size: *size,
                etag: tag,
                authorization: None,
            },
        )
        .map_err(|_| Error::Response)?;
        source
            .revoke_with(&self.cancel)
            .map_err(|_| Error::Cancelled)?;
        Ok(Selection {
            title: item.name.clone(),
            source,
            size: *size,
            expires: self.expires,
        })
    }

    /// Explicitly authorize a reviewed root file and a caller-approved subset
    /// of listed dependency rows (e.g. model textures). Declined entries carry
    /// `None` and never grant directory-wide or sibling access.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn open_related(
        &mut self,
        root_index: usize,
        dependencies: &[(Option<usize>, String)],
        limit: usize,
    ) -> Result<RelatedSelection, ReadError> {
        let root_file = self.open(root_index).map_err(|_| ReadError::Denied)?;
        let root_handle =
            root_file
                .source
                .grant(ReadPurpose::Open, 0..root_file.size, root_file.expires)?;
        let mut members = Vec::with_capacity(dependencies.len());
        for (row, expected_digest) in dependencies {
            let handle = match *row {
                Some(index) => {
                    let dep = self.open(index).map_err(|_| ReadError::Denied)?;
                    Some(
                        dep.source
                            .grant(ReadPurpose::Open, 0..dep.size, dep.expires)?,
                    )
                }
                None => None,
            };
            members.push(RelatedMember {
                expected_digest: expected_digest.clone(),
                handle,
            });
        }
        RelatedSelection::approve(root_handle, members, limit)
    }
}
