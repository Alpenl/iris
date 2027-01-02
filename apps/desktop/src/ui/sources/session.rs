//! One host-controlled WebDAV browser session (anonymous or authenticated).
//! A directory listing conveys names and validators, never a reader.
//! Approval of a file is a separate step, and credentials never enter URLs,
//! logs, bookmarks, playlists, or viewer plugins.
#[cfg(test)]
use crate::platform::credentials::SystemVault;
use crate::{
    platform::credentials::{CredentialVault, MAX_SECRET_BYTES},
    ui::plugins::{SourceLease, SourceLifetime},
};
use iris_app::{
    account::{Authority, External, Id, Local, Retention, Slot, VaultError},
    resources::{
        HttpDestination, HttpSelection, ReadError, ReadPurpose, ReadSource, ResourceId,
        hls::MAX_VOD_BYTES,
        http_scope,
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
    webdav::{Entry, Error, Folder, Query, Target, WebDavAuth},
};
#[cfg(test)]
use std::time::Duration;
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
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
    installation: Id,
    origin: &str,
    endpoint_url: &str,
    account: u64,
    session_id: u64,
) -> Option<Slot> {
    let channel = Id::new(1)?;
    let profile_id = Id::new(profile.max(1))?;
    let device = Id::new(1)?;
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

pub(super) fn classify_url_destination(url: &url::Url) -> Option<HttpDestination> {
    let ip = match url.host()? {
        Host::Domain(_) => None,
        Host::Ipv4(ip) => Some(ip.into()),
        Host::Ipv6(ip) => Some(ip.into()),
    };
    match ip {
        Some(ip)
            if matches!(
                address_kind(ip),
                AddressKind::Private | AddressKind::Loopback
            ) =>
        {
            Some(HttpDestination::ConfirmedLocal(SocketAddr::new(
                ip,
                url.port_or_known_default()?,
            )))
        }
        _ if url.scheme() == "https" => Some(HttpDestination::Public),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct ListingIndex {
    pub leaf_rows: HashMap<Box<str>, Option<usize>>,
    pub audio_splits: Vec<(usize, u64)>,
    pub min_audio_split_bytes: Option<u64>,
    pub related_rows: Vec<usize>,
    pub has_album_photo: bool,
}

impl ListingIndex {
    fn build(folder_url: &str, rows: &[Entry], confirmed_local: bool) -> Self {
        let mut leaf_rows: HashMap<Box<str>, Option<usize>> = HashMap::with_capacity(rows.len());
        let mut audio_splits = Vec::new();
        let mut min_audio_split_bytes: Option<u64> = None;
        let mut related_rows = Vec::new();
        let mut has_album_photo = false;
        for (index, item) in rows.iter().enumerate() {
            let Target::File { url, size, etag } = &item.target else {
                continue;
            };
            let leaf = url.as_str().strip_prefix(folder_url);
            if let Some(leaf) = leaf {
                leaf_rows
                    .entry(leaf.into())
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(index));
            }
            let (Some(bytes), Some(tag)) = (*size, etag.as_deref()) else {
                continue;
            };
            if bytes == 0 || !strong_http_revision(tag) {
                continue;
            }
            if !has_album_photo && super::album::is_album_photo(url, bytes) {
                has_album_photo = true;
            }
            if related_rows.len() <= super::PAGE
                && bytes <= super::RELATED_MAX_BYTES as u64
                && super::sha256_stem(&item.name).is_some()
            {
                related_rows.push(index);
            }
            if confirmed_local
                && bytes < MAX_VOD_BYTES as u64
                && let Some(leaf) = leaf
                && iris_app::resources::hls::SplitTracks::digest(leaf, true).is_some()
            {
                min_audio_split_bytes =
                    Some(min_audio_split_bytes.map_or(bytes, |prev| prev.min(bytes)));
                audio_splits.push((index, bytes));
            }
        }
        Self {
            leaf_rows,
            audio_splits,
            min_audio_split_bytes,
            related_rows,
            has_album_photo,
        }
    }
}

pub(in crate::ui) struct Review {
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
        let destination = classify_url_destination(url).ok_or(Error::Address)?;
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
        let (zh, en) = match &self.auth {
            WebDavAuth::Anonymous => ("身份验证：匿名只读", "Authentication: Anonymous read-only"),
            WebDavAuth::Basic { .. } => (
                "身份验证：HTTP Basic（凭据已隐藏）",
                "Authentication: HTTP Basic (credentials hidden)",
            ),
            WebDavAuth::Digest { .. } => (
                "身份验证：HTTP Digest（凭据已隐藏）",
                "Authentication: HTTP Digest (credentials hidden)",
            ),
            WebDavAuth::Auto { .. } => (
                "身份验证：自动协商（优先 Digest，凭据已隐藏）",
                "Authentication: Auto (Digest preferred, credentials hidden)",
            ),
        };
        if english { en } else { zh }
    }

    pub fn warning(&self, english: bool) -> &'static str {
        let http = self.folder.url().scheme() == "http";
        let (zh, en) = match (self.auth.is_authenticated(), self.destination, http) {
            (true, HttpDestination::Public, _) => (
                "此地址只允许连接到公网 HTTPS 服务。凭据仅发送至此来源，不随重定向转发。",
                "This address may connect only to public HTTPS services. Credentials are sent only to this origin and never forwarded on redirect.",
            ),
            (true, _, true) => (
                "本地直连，HTTP 未加密。仅在可信网络中使用账号密码继续。",
                "Direct local HTTP connection (unencrypted). Use credentials only on a trusted network.",
            ),
            (true, _, false) => (
                "仅直连以上本地地址和端口，仍需有效的 HTTPS 证书。凭据仅限本次会话。",
                "Connects directly to this local address and port; valid HTTPS certificate required. Credentials stay scoped to this session.",
            ),
            (false, HttpDestination::Public, _) => (
                "此地址只允许连接到公网 HTTPS 服务。",
                "This address may connect only to public HTTPS services.",
            ),
            (false, _, true) => (
                "本地直连，HTTP 未加密。仅在可信网络中继续。",
                "Direct local HTTP connection (unencrypted). Continue only on a trusted network.",
            ),
            (false, _, false) => (
                "仅直连以上本地地址和端口，仍需有效的 HTTPS 证书。",
                "Connects directly to this local address and port; valid HTTPS certificate required.",
            ),
        };
        if english { en } else { zh }
    }

    pub(super) fn target(&self) -> (u64, u64) {
        let url = self.folder.url();
        let endpoint = opaque_id(b"iris-webdav-endpoint-v1", &[url.as_str().as_bytes()]).get();
        (
            endpoint,
            self.auth
                .account_fingerprint(&url.origin().ascii_serialization()),
        )
    }

    pub(super) fn prepare_connect(
        self,
        lease: &SourceLease,
        query: Query,
    ) -> Result<PendingConnection, Error> {
        let (endpoint, account) = self.target();
        let profile = lease.approved(endpoint, account).ok_or(Error::Denied)?;
        let installation = Id::new(lease.installation).ok_or(Error::Denied)?;
        Ok(PendingConnection {
            review: self,
            connection: Connection {
                profile,
                installation,
                lifetime: lease.lifetime.clone(),
                expires: lease.expires,
                query,
            },
        })
    }

    #[cfg(test)]
    pub(super) fn connect(
        self,
        lease: &SourceLease,
        query: Query,
        vault: Arc<dyn CredentialVault + Send + Sync>,
    ) -> Result<Session, Error> {
        self.prepare_connect(lease, query)?.connect(vault, None)
    }

    // Protocol-only fixtures use a synthetic grant and never enter desktop dispatch.
    #[cfg(test)]
    pub fn approve(self, profile: u64) -> Result<Session, Error> {
        self.approve_with_vault(profile, Arc::new(SystemVault::default()))
    }

    #[cfg(test)]
    pub(crate) fn approve_with_vault(
        self,
        profile: u64,
        vault: Arc<dyn CredentialVault + Send + Sync>,
    ) -> Result<Session, Error> {
        self.approve_with_vault_and_dispatcher(profile, vault, None)
    }

    #[cfg(test)]
    pub(crate) fn approve_with_vault_and_dispatcher(
        self,
        profile: u64,
        vault: Arc<dyn CredentialVault + Send + Sync>,
        dispatcher: Option<RevokeDispatcher>,
    ) -> Result<Session, Error> {
        let query = Query::try_from(serde_json::json!({
            "method":"PROPFIND", "depth":1,
            "properties":["displayname","resourcetype","getcontentlength","getetag"]
        }))
        .unwrap();
        self.open_connection(
            Connection {
                profile,
                installation: Id::new(1).unwrap(),
                lifetime: Arc::new(SourceLifetime(CancelToken::new())),
                expires: Instant::now() + Duration::from_secs(1800),
                query,
            },
            vault,
            dispatcher,
        )
    }

    /// Approve the session against an explicit `CredentialVault`.
    /// Anonymous sessions perform zero vault calls. Authenticated sessions
    /// store an opaque envelope under `Authority::External(External::Source { .. })`
    /// and fall back to session-only memory when the OS vault reports
    /// `VaultError::Unavailable` or `VaultError::SecretTooLong` (never writing
    /// plaintext files to disk).
    fn open_connection(
        self,
        connection: Connection,
        vault: Arc<dyn CredentialVault + Send + Sync>,
        dispatcher: Option<RevokeDispatcher>,
    ) -> Result<Session, Error> {
        let Connection {
            profile,
            installation,
            lifetime,
            expires,
            query,
        } = connection;
        let browsing = lifetime.0.child().map_err(|_| Error::Cancelled)?;
        let id = NEXT_SESSION
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|_| Error::Limit)?;
        let origin = self.folder.url().origin().ascii_serialization();
        let account = self.auth.account_fingerprint(&origin);
        let (retention, vault_binding) = if self.auth.is_authenticated() {
            if account == 0 {
                return Err(Error::Denied);
            }
            let slot = credential_slot(
                profile,
                installation,
                &origin,
                self.folder.url().as_str(),
                account,
                id,
            )
            .ok_or(Error::Denied)?;
            if let Some(mut payload) = encode_auth_payload(&self.auth) {
                let stored = vault.store_cancellable(slot, &payload, &browsing);
                iris_base::text::zeroize_bytes(&mut payload);
                match stored {
                    Ok(()) => {
                        if browsing.is_cancelled() || Instant::now() >= expires {
                            let _ = vault.remove_if_matches(slot);
                            return Err(Error::Cancelled);
                        }
                        (
                            Some(Retention::System),
                            Some(VaultBinding {
                                vault,
                                slot,
                                dispatcher,
                            }),
                        )
                    }
                    Err(VaultError::Unavailable | VaultError::SecretTooLong) => {
                        if browsing.is_cancelled() || Instant::now() >= expires {
                            return Err(Error::Cancelled);
                        }
                        (Some(Retention::SessionOnly), None)
                    }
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
            browsing,
            lifetime,
            query,
            expires,
            listing: 0,
            rows: Vec::new(),
            index: ListingIndex::default(),
            objects: HashMap::new(),
        })
    }
}

/// Pure UI-validated connection parameters handed off to a background worker so
/// OS credential vault writes never execute on the GPUI main thread.
pub(super) struct PendingConnection {
    review: Review,
    connection: Connection,
}

impl PendingConnection {
    pub(super) fn connect(
        self,
        vault: Arc<dyn CredentialVault + Send + Sync>,
        dispatcher: Option<RevokeDispatcher>,
    ) -> Result<Session, Error> {
        self.review
            .open_connection(self.connection, vault, dispatcher)
    }
}

struct Connection {
    profile: u64,
    installation: Id,
    lifetime: Arc<SourceLifetime>,
    expires: Instant,
    query: Query,
}

pub(super) type RevokeDispatcher = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

struct VaultBinding {
    vault: Arc<dyn CredentialVault + Send + Sync>,
    slot: Slot,
    dispatcher: Option<RevokeDispatcher>,
}

impl VaultBinding {
    fn remove(self) {
        let Self {
            vault,
            slot,
            dispatcher,
        } = self;
        let cleanup = move || {
            let _ = vault.remove_if_matches(slot);
        };
        if let Some(dispatch) = dispatcher {
            dispatch(Box::new(cleanup));
        } else {
            cleanup();
        }
    }
}

pub(in crate::ui) struct Session {
    profile: u64,
    id: u64,
    account: u64,
    destination: HttpDestination,
    auth: WebDavAuth,
    retention: Option<Retention>,
    vault_binding: Option<VaultBinding>,
    browsing: CancelToken,
    lifetime: Arc<SourceLifetime>,
    query: Query,
    pub expires: Instant,
    folder: Folder,
    listing: u64,
    rows: Vec<Entry>,
    pub(super) index: ListingIndex,
    objects: HashMap<String, identity::Object>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Explicitly queued anonymous files can outlive the browser. Only
        // their own grants keep the provider alive, never the listing.
        self.browsing.cancel();
        if self.is_authenticated() {
            self.revoke();
        }
    }
}

pub(in crate::ui) struct Request {
    cursor: (u64, u64),
    query: Query,
    folder: Folder,
    scope: NetworkScope,
    auth: WebDavAuth,
    allow_local_http_auth: bool,
    cancel: CancelToken,
    expires: Instant,
}

pub(in crate::ui) struct Listing(
    pub(in crate::ui::sources) Folder,
    pub(in crate::ui::sources) Vec<Entry>,
    pub(in crate::ui::sources) (u64, u64),
);

impl Request {
    pub fn run(self) -> Result<Listing, Error> {
        let mut rows = self.folder.list_with_query(
            self.query,
            &self.scope,
            &self.auth,
            self.allow_local_http_auth,
            &self.cancel,
            self.expires,
        )?;
        for item in &mut rows {
            if let Target::File { etag, .. } = &mut item.target
                && etag
                    .as_deref()
                    .is_some_and(|tag| !strong_http_revision(tag))
            {
                *etag = None;
            }
        }
        Ok(Listing(self.folder, rows, self.cursor))
    }
}

pub(in crate::ui) struct Selection {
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
        session.rebuild_index();
        *selected = None;
        true
    }
}

impl Session {
    /// Immediately cancel all active grants/readers, zero in-memory `SecretString`,
    /// clear auth state, and compare-and-delete this session's OS vault entry
    /// (asynchronously via the configured background dispatcher when present).
    pub fn revoke(&mut self) {
        self.browsing.cancel();
        self.lifetime.0.cancel();
        self.auth = WebDavAuth::Anonymous;
        self.account = 0;
        self.retention = None;
        if let Some(binding) = self.vault_binding.take() {
            binding.remove();
        }
    }

    pub(super) fn revoke_with_dispatcher(&mut self, dispatcher: RevokeDispatcher) {
        if let Some(binding) = self.vault_binding.as_mut()
            && binding.dispatcher.is_none()
        {
            binding.dispatcher = Some(dispatcher);
        }
        self.revoke();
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
        self.lifetime.0.clone()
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
        let (zh, en) = match self.retention() {
            Some(Retention::System) => (
                "已验证只读会话 · 系统凭据库（断开或到期即撤销）",
                "Authenticated read-only session · OS vault (revoked on disconnect or expiry)",
            ),
            _ => (
                "已验证只读会话 · 仅本会话内存（不明文落盘，断开即清除）",
                "Authenticated read-only session · session memory only (never plaintext on disk)",
            ),
        };
        Some(if english { en } else { zh })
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

    pub(super) fn unique_leaf_row(&self, leaf: &str) -> Option<usize> {
        self.index.leaf_rows.get(leaf).copied().flatten()
    }

    fn rebuild_index(&mut self) {
        self.index = ListingIndex::build(
            self.folder.url().as_str(),
            &self.rows,
            self.confirmed_local(),
        );
    }

    fn check(&self, folder: &Folder) -> Result<(), Error> {
        if !self.folder.same_collection(folder) {
            return Err(Error::Denied);
        }
        if self.browsing.is_cancelled() || Instant::now() >= self.expires {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    pub fn request(&self, folder: Folder) -> Result<Request, Error> {
        self.check(&folder)?;
        let cancel = self.browsing.clone();
        let scope = http_scope(
            ProfileMode::Normal,
            folder.url().as_str(),
            self.destination,
            cancel.clone(),
        )
        .map_err(|_| Error::Denied)?;
        Ok(Request {
            cursor: self.listing_id(),
            query: self.query,
            folder,
            scope,
            auth: self.auth.clone(),
            allow_local_http_auth: self.confirmed_local(),
            cancel,
            expires: self.expires,
        })
    }

    pub fn receive(&mut self, Listing(folder, rows, cursor): Listing) -> Result<(), Error> {
        self.check(&folder)?;
        if self.listing_id() != cursor {
            return Err(Error::Cancelled);
        }
        self.listing = self.listing.checked_add(1).ok_or(Error::Limit)?;
        self.folder = folder;
        self.rows = rows;
        self.rebuild_index();
        Ok(())
    }

    /// The index belongs to the exact still-mounted page. No URL, extension,
    /// display name or optional user-supplied path is accepted from the UI.
    pub fn open(&mut self, index: usize) -> Result<Selection, Error> {
        let mut selection = self.select(index)?;
        selection.source = selection.source.no_store();
        Ok(selection)
    }

    fn build_selection(&mut self, index: usize) -> Result<Selection, Error> {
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
        Ok(Selection {
            title: item.name.clone(),
            source,
            size: *size,
            expires: self.expires,
        })
    }

    /// An explicit queue grant belongs to this provider, not to a detached
    /// URL. Both withdrawing the provider and clearing the queue stop reads.
    pub fn open_with_cancel(
        &mut self,
        index: usize,
        cancel: &CancelToken,
    ) -> Result<Selection, Error> {
        let mut sel = self.build_selection(index)?;
        self.lifetime.0.link(cancel).map_err(|_| Error::Cancelled)?;
        sel.source = sel.source.no_store();
        sel.source
            .revoke_with(cancel)
            .map_err(|_| Error::Cancelled)?;
        Ok(sel)
    }

    /// The save worker retains this selection only for one approved output.
    /// Reuse and pausing remain subject to each response's cache directives.
    pub fn select(&mut self, index: usize) -> Result<Selection, Error> {
        let sel = self.build_selection(index)?;
        sel.source
            .revoke_with(&self.browsing)
            .map_err(|_| Error::Cancelled)?;
        Ok(sel)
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
