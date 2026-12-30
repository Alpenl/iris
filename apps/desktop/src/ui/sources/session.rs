//! One host-controlled WebDAV browser session (anonymous or authenticated).
//! A directory listing conveys names and validators, never a reader.
//! Approval of a file is a separate step, and credentials never enter URLs,
//! logs, bookmarks, playlists, or viewer plugins.
use crate::platform::credentials::{CredentialVault, MAX_SECRET_BYTES, SystemVault};
use iris_app::{
    account::{Authority, External, Id, Local, Retention, Slot, VaultError},
    resources::{
        HttpDestination, HttpSelection, ReadError, ReadPurpose, ReadSource, ResourceId, http_scope,
        related::{RelatedMember, RelatedSelection},
        strong_http_revision,
    },
};
use iris_base::{
    fs_util::new_file::checkpoint_digest,
    net::http_client::{AddressKind, NetworkScope, address_kind},
    rt::CancelToken,
};
use iris_plugin_host::{
    ProfileMode,
    webdav::{Entry, Error, Folder, Target, WebDavAuth},
};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use url::Host;

mod identity;
#[cfg(test)]
pub(super) mod tests;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

fn opaque_id(domain: &[u8], parts: &[&[u8]]) -> Id {
    let mut input = Vec::with_capacity(parts.len() + 1);
    input.push(domain);
    input.extend_from_slice(parts);
    let digest = checkpoint_digest(&input);
    let raw = u64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ]);
    Id::new(raw).unwrap_or_else(|| Id::new(1).expect("1 is nonzero"))
}

fn credential_slot(
    profile: u64,
    origin: &str,
    endpoint_url: &str,
    account: u64,
    session_id: u64,
) -> Option<Slot> {
    let channel = Id::new(1)?;
    let profile_id = Id::new(profile.max(1))?;
    let device = Id::new(1)?;
    let installation = opaque_id(b"iris-webdav-installation-v1", &[&profile.to_be_bytes()]);
    let service = opaque_id(b"iris-webdav-service-v1", &[origin.as_bytes()]);
    let account_id = Id::new(account)?;
    let endpoint = opaque_id(b"iris-webdav-endpoint-v1", &[endpoint_url.as_bytes()]);
    let credential = Id::new(session_id)?;
    Some(Slot {
        local: Local {
            channel,
            profile: profile_id,
            device,
        },
        authority: Authority::External(External::Source {
            installation,
            service,
            account: account_id,
            endpoint,
        }),
        credential,
    })
}

fn encode_auth_payload(auth: &WebDavAuth) -> Option<Vec<u8>> {
    let (tag, username, password) = match auth {
        WebDavAuth::Anonymous => return None,
        WebDavAuth::Basic { username, password } => {
            (1u8, username.as_bytes(), password.expose().as_bytes())
        }
        WebDavAuth::Digest { username, password } => {
            (2u8, username.as_bytes(), password.expose().as_bytes())
        }
        WebDavAuth::Auto { username, password } => {
            (3u8, username.as_bytes(), password.expose().as_bytes())
        }
    };
    let user_len = u32::try_from(username.len()).ok()?;
    let total = 1usize
        .checked_add(4)?
        .checked_add(username.len())?
        .checked_add(password.len())?;
    if total > MAX_SECRET_BYTES {
        return None;
    }
    let mut buf = Vec::with_capacity(total);
    buf.push(tag);
    buf.extend_from_slice(&user_len.to_be_bytes());
    buf.extend_from_slice(username);
    buf.extend_from_slice(password);
    Some(buf)
}

#[cfg(test)]
pub(in crate::ui) struct Review {
    pub folder: Folder,
    destination: HttpDestination,
    auth: WebDavAuth,
}

#[cfg(not(test))]
pub(super) struct Review {
    pub folder: Folder,
    destination: HttpDestination,
    auth: WebDavAuth,
}

impl Review {
    /// No lookup or service contact before confirming the normalized target.
    pub fn new(raw: &str) -> Result<Self, Error> {
        Self::with_auth(raw, WebDavAuth::Anonymous)
    }

    /// Review a WebDAV folder URL together with an explicit authentication mode.
    /// Rejects plaintext HTTP on public hosts and embedded URL credentials
    /// before any network I/O or OS credential vault contact.
    pub fn with_auth(raw: &str, auth: WebDavAuth) -> Result<Self, Error> {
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
        let confirmed_local = matches!(destination, HttpDestination::ConfirmedLocal(_));
        if !auth.scheme_allowed(url.scheme(), confirmed_local) {
            return Err(Error::Address);
        }
        Ok(Self {
            folder,
            destination,
            auth,
        })
    }

    pub fn is_authenticated(&self) -> bool {
        self.auth.is_authenticated()
    }

    pub fn auth_label(&self, english: bool) -> &'static str {
        match (&self.auth, english) {
            (WebDavAuth::Anonymous, false) => "身份验证：匿名只读",
            (WebDavAuth::Anonymous, true) => "Authentication: Anonymous read-only",
            (WebDavAuth::Basic { .. }, false) => "身份验证：HTTP Basic（凭据已隐藏）",
            (WebDavAuth::Basic { .. }, true) => "Authentication: HTTP Basic (credentials hidden)",
            (WebDavAuth::Digest { .. }, false) => "身份验证：HTTP Digest（凭据已隐藏）",
            (WebDavAuth::Digest { .. }, true) => "Authentication: HTTP Digest (credentials hidden)",
            (WebDavAuth::Auto { .. }, false) => "身份验证：自动协商（优先 Digest，凭据已隐藏）",
            (WebDavAuth::Auto { .. }, true) => {
                "Authentication: Auto (Digest preferred, credentials hidden)"
            }
        }
    }

    pub fn warning(&self, english: bool) -> &'static str {
        if self.auth.is_authenticated() {
            return match (self.destination, english) {
                (HttpDestination::Public, false) => {
                    "此地址只允许连接到公网 HTTPS 服务。凭据仅发送至此来源，不随重定向转发。"
                }
                (HttpDestination::Public, true) => {
                    "This address may connect only to public HTTPS services. Credentials are sent only to this origin and never forwarded on redirect."
                }
                (_, false) if self.folder.url().scheme() == "http" => {
                    "本地直连，HTTP 未加密。仅在可信网络中使用账号密码继续。"
                }
                (_, true) if self.folder.url().scheme() == "http" => {
                    "Direct local HTTP connection (unencrypted). Use credentials only on a trusted network."
                }
                (_, false) => "仅直连以上本地地址和端口，仍需有效的 HTTPS 证书。凭据仅限本次会话。",
                (_, true) => {
                    "Connects directly to this local address and port; valid HTTPS certificate required. Credentials stay scoped to this session."
                }
            };
        }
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
        self.approve_with_vault(profile, Arc::new(SystemVault::default()))
    }

    /// Approve the session against an explicit `CredentialVault`.
    /// Anonymous sessions perform zero vault calls. Authenticated sessions
    /// store an opaque envelope under `Authority::External(External::Source { .. })`
    /// and fall back to session-only memory ONLY when the OS vault reports
    /// `VaultError::Unavailable` (never writing plaintext files to disk).
    pub(crate) fn approve_with_vault(
        self,
        profile: u64,
        vault: Arc<dyn CredentialVault + Send + Sync>,
    ) -> Result<Session, Error> {
        let id = NEXT_SESSION
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|_| Error::Limit)?;
        let origin = self.folder.url().origin().ascii_serialization();
        let account = self.auth.account_fingerprint(&origin);
        let (retention, vault_binding) = if self.auth.is_authenticated() {
            if account == 0 {
                return Err(Error::Denied);
            }
            let slot = credential_slot(profile, &origin, self.folder.url().as_str(), account, id)
                .ok_or(Error::Denied)?;
            if let Some(mut payload) = encode_auth_payload(&self.auth) {
                let stored = vault.store(slot, &payload);
                payload.fill(0);
                payload.clear();
                match stored {
                    Ok(()) => (Some(Retention::System), Some(VaultBinding { vault, slot })),
                    Err(VaultError::Unavailable) => (Some(Retention::SessionOnly), None),
                    Err(VaultError::ChangedOrUnreadable) => return Err(Error::Denied),
                }
            } else {
                (Some(Retention::SessionOnly), None)
            }
        } else {
            (None, None)
        };
        Ok(Session {
            profile,
            id,
            account,
            destination: self.destination,
            auth: self.auth,
            retention,
            vault_binding,
            folder: self.folder,
            cancel: CancelToken::new(),
            expires: Instant::now() + Duration::from_secs(30 * 60),
            listing: 0,
            rows: Vec::new(),
            objects: HashMap::new(),
        })
    }
}

struct VaultBinding {
    vault: Arc<dyn CredentialVault + Send + Sync>,
    slot: Slot,
}

#[cfg(test)]
pub(in crate::ui) struct Session {
    profile: u64,
    id: u64,
    account: u64,
    destination: HttpDestination,
    auth: WebDavAuth,
    retention: Option<Retention>,
    vault_binding: Option<VaultBinding>,
    cancel: CancelToken,
    pub expires: Instant,
    folder: Folder,
    listing: u64,
    rows: Vec<Entry>,
    objects: HashMap<String, identity::Object>,
}

#[cfg(not(test))]
pub(super) struct Session {
    profile: u64,
    id: u64,
    account: u64,
    destination: HttpDestination,
    auth: WebDavAuth,
    retention: Option<Retention>,
    vault_binding: Option<VaultBinding>,
    cancel: CancelToken,
    pub expires: Instant,
    folder: Folder,
    listing: u64,
    rows: Vec<Entry>,
    objects: HashMap<String, identity::Object>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.revoke();
    }
}

#[cfg(test)]
pub(in crate::ui) struct Request {
    folder: Folder,
    scope: NetworkScope,
    auth: WebDavAuth,
    allow_local_http_auth: bool,
    cancel: CancelToken,
    expires: Instant,
}

#[cfg(not(test))]
pub(super) struct Request {
    folder: Folder,
    scope: NetworkScope,
    auth: WebDavAuth,
    allow_local_http_auth: bool,
    cancel: CancelToken,
    expires: Instant,
}

#[cfg(test)]
pub(in crate::ui) struct Listing(Folder, Vec<Entry>);

#[cfg(not(test))]
pub(super) struct Listing(Folder, Vec<Entry>);

impl Request {
    pub fn run(self) -> Result<Listing, Error> {
        let mut rows = if self.auth.is_authenticated() {
            self.folder.list_authenticated(
                &self.scope,
                &self.auth,
                self.allow_local_http_auth,
                &self.cancel,
                self.expires,
            )?
        } else {
            self.folder.list(&self.scope, &self.cancel, self.expires)?
        };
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

#[cfg(test)]
pub(in crate::ui) struct Selection {
    pub title: String,
    pub source: ReadSource,
    pub size: u64,
    pub expires: Instant,
}

#[cfg(not(test))]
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
    /// Immediately cancel all active grants/readers, zero in-memory `SecretString`,
    /// clear auth state, and compare-and-delete this session's OS vault entry.
    pub fn revoke(&mut self) {
        self.cancel.cancel();
        self.auth = WebDavAuth::Anonymous;
        self.account = 0;
        self.retention = None;
        if let Some(binding) = self.vault_binding.take() {
            let _ = binding.vault.remove_if_matches(binding.slot);
        }
    }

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

    pub fn account(&self) -> u64 {
        self.account
    }

    pub fn is_authenticated(&self) -> bool {
        self.auth.is_authenticated()
    }

    pub fn retention(&self) -> Option<Retention> {
        self.retention
    }

    #[cfg(test)]
    pub(super) fn vault_slot(&self) -> Option<Slot> {
        self.vault_binding.as_ref().map(|b| b.slot)
    }

    pub(super) fn status_badge(&self, english: bool) -> Option<&'static str> {
        if !self.is_authenticated() || self.account() == 0 {
            return None;
        }
        Some(match (self.retention(), english) {
            (Some(Retention::System), false) => "已验证只读会话 · 系统凭据库（断开或到期即撤销）",
            (Some(Retention::System), true) => {
                "Authenticated read-only session · OS vault (revoked on disconnect or expiry)"
            }
            (_, false) => "已验证只读会话 · 仅本会话内存（不明文落盘，断开即清除）",
            (_, true) => {
                "Authenticated read-only session · session memory only (never plaintext on disk)"
            }
        })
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
            auth: self.auth.clone(),
            allow_local_http_auth: self.confirmed_local(),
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
    /// owned by the window's remote queue. Authenticated selections remain
    /// strictly bound to `self.cancel` as well so disconnect, account switch,
    /// or session drop revokes every authenticated reader immediately.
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
                account: self.account,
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
                auth: self.auth.clone(),
            },
        )
        .map_err(|_| Error::Response)?
        .no_store();
        source.revoke_with(cancel).map_err(|_| Error::Cancelled)?;
        if self.is_authenticated() {
            source
                .revoke_with(&self.cancel)
                .map_err(|_| Error::Cancelled)?;
        }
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
                account: self.account,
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
                auth: self.auth.clone(),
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
