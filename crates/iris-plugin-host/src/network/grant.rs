use super::{AddressKind, address_kind};
use crate::instance::next_id;
use crate::ledger::{Activity, ActivityLease, Ledger, Reservation, Resource};
use crate::url_resolver::{
    Origin, TransportKind, is_non_public_transfer_host, is_public_host_str, matches_host,
    normalize_url, validate_declaration,
};
use iris_api::v2::{Capability, ErrorCode, Id, NetworkDeclaration};
use iris_base::net::http_client::{
    HttpCancel, Transport, is_public_or_tun_domain_ip, is_tun_or_nat64_domain_ip,
    proxy::ProxyRouteKey,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use url::{Host, Url};

pub(super) const MAX_CONFIRMED_ORIGINS: usize = 64;
const MAX_IDLE_CONNS_TOTAL: usize = 8;
const MAX_IDLE_CONNS_PER_KEY: usize = 4;
const MAX_BOUNDED_RANGE_ORIGINS: usize = 32;
const MAX_REDIRECT_ORIGINS: usize = 16;
const IDLE_CONN_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PoolKey {
    origin: Origin,
    confirmed_origin: Option<u64>,
    proxy: ProxyRouteKey,
}

struct IdleConn {
    transport: Transport,
    peer_addr: Option<SocketAddr>,
    idle_since: Instant,
}

#[derive(Default)]
struct KeepAlivePool {
    buckets: BTreeMap<PoolKey, VecDeque<IdleConn>>,
    total: usize,
}

impl KeepAlivePool {
    fn prune_expired(&mut self, now: Instant) {
        let mut removed = 0usize;
        self.buckets.retain(|_, q| {
            while let Some(front) = q.front() {
                if now.saturating_duration_since(front.idle_since) >= IDLE_CONN_TTL {
                    q.pop_front();
                    removed += 1;
                } else {
                    break;
                }
            }
            !q.is_empty()
        });
        self.total = self.total.saturating_sub(removed);
    }

    fn take(
        &mut self,
        key: &PoolKey,
        check_peer: impl Fn(SocketAddr) -> bool,
    ) -> Option<Transport> {
        self.prune_expired(Instant::now());
        let mut chosen = None;
        let remove_bucket = if let Some(q) = self.buckets.get_mut(key) {
            while let Some(mut conn) = q.pop_back() {
                self.total = self.total.saturating_sub(1);
                if conn.peer_addr.is_some_and(|addr| !check_peer(addr)) {
                    continue;
                }
                if !conn.transport.is_idle_reusable() {
                    continue;
                }
                chosen = Some(conn.transport);
                break;
            }
            q.is_empty()
        } else {
            false
        };
        if remove_bucket {
            self.buckets.remove(key);
        }
        chosen
    }

    fn put(&mut self, key: PoolKey, transport: Transport, peer_addr: Option<SocketAddr>) {
        let now = Instant::now();
        self.prune_expired(now);
        if let Some(q) = self.buckets.get_mut(&key)
            && q.len() >= MAX_IDLE_CONNS_PER_KEY
            && q.pop_front().is_some()
        {
            self.total = self.total.saturating_sub(1);
        }
        while self.total >= MAX_IDLE_CONNS_TOTAL {
            let oldest_key = self
                .buckets
                .iter()
                .filter_map(|(k, q)| q.front().map(|c| (c.idle_since, k.clone())))
                .min_by_key(|(ts, _)| *ts)
                .map(|(_, k)| k);
            let Some(oldest_key) = oldest_key else {
                self.total = 0;
                break;
            };
            let remove_bucket = if let Some(q) = self.buckets.get_mut(&oldest_key) {
                if q.pop_front().is_some() {
                    self.total = self.total.saturating_sub(1);
                }
                q.is_empty()
            } else {
                false
            };
            if remove_bucket {
                self.buckets.remove(&oldest_key);
            }
        }
        self.buckets.entry(key).or_default().push_back(IdleConn {
            transport,
            peer_addr,
            idle_since: now,
        });
        self.total += 1;
    }

    fn clear(&mut self) {
        self.buckets.clear();
        self.total = 0;
    }

    fn evict_origin(&mut self, origin_id: u64) {
        let mut removed = 0usize;
        self.buckets.retain(|k, q| {
            if k.confirmed_origin == Some(origin_id) {
                removed += q.len();
                false
            } else {
                true
            }
        });
        self.total = self.total.saturating_sub(removed);
    }
}

struct ConfirmedOrigin {
    id: u64,
    origin: Origin,
    ips: BTreeSet<IpAddr>,
    active: AtomicBool,
    cancel: HttpCancel,
    insecure_auth: AtomicBool,
    cookies: Arc<super::cookies::CookieJar>,
}
struct Granted {
    owner: String,
    version: u64,
    capabilities: BTreeSet<Capability>,
    declaration: NetworkDeclaration,
    origins: Mutex<BTreeMap<u64, Arc<ConfirmedOrigin>>>,
    pool: Mutex<KeepAlivePool>,
    bounded_range_origins: Mutex<BTreeSet<Origin>>,
    #[cfg(test)]
    test_redirect_targets: Mutex<BTreeSet<Origin>>,
    active: AtomicBool,
    cancel: HttpCancel,
    _memory: Reservation,
    ledger: Ledger,
}

#[derive(Clone)]
pub(crate) struct NetworkGrant(Arc<Granted>, Option<super::video::VideoPreloads>);

impl NetworkGrant {
    /// Call only with capabilities confirmed by the host, not the raw manifest.
    pub(crate) fn new(
        owner: String,
        capabilities: BTreeSet<Capability>,
        mut declaration: NetworkDeclaration,
        ledger: &Ledger,
    ) -> Result<Self, ErrorCode> {
        validate_declaration(&mut declaration)?;
        let memory = ledger.reserve(&owner, &[(Resource::HostBytes, 2 << 20)])?;
        Ok(Self(
            Arc::new(Granted {
                owner,
                version: next_id()?,
                capabilities,
                declaration,
                origins: Mutex::new(BTreeMap::new()),
                pool: Mutex::new(KeepAlivePool::default()),
                bounded_range_origins: Mutex::new(BTreeSet::new()),
                #[cfg(test)]
                test_redirect_targets: Mutex::new(BTreeSet::new()),
                active: AtomicBool::new(true),
                cancel: HttpCancel::default(),
                _memory: memory,
                ledger: ledger.clone(),
            }),
            None,
        ))
    }

    pub(crate) fn for_video_window(&self) -> Self {
        Self(self.0.clone(), Some(Default::default()))
    }

    pub(crate) fn for_video_preview(
        &self,
        entry: Arc<super::video::Entry>,
    ) -> Result<Self, ErrorCode> {
        let cache = self.videos().ok_or(ErrorCode::StaleHandle)?;
        Ok(Self(self.0.clone(), Some(cache.for_preview(entry))))
    }
    pub(crate) fn videos(&self) -> Option<&super::video::VideoPreloads> {
        self.1.as_ref()
    }

    pub(crate) fn owner(&self) -> &str {
        &self.0.owner
    }
    pub(crate) fn version(&self) -> Id {
        Id(self.0.version)
    }
    /// Canonical bucket identity, available only for a still-active host grant.
    /// No request URL can mint an Origin credential scope on its own.
    pub(crate) fn confirmed_origin(&self, id: Id) -> Result<Origin, ErrorCode> {
        self.check_live()?;
        self.0
            .origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id.0)
            .filter(|origin| origin.active.load(Ordering::Acquire))
            .map(|origin| origin.origin.clone())
            .ok_or(ErrorCode::StaleHandle)
    }
    pub(crate) fn validate_origins(&self, ids: &BTreeSet<Id>) -> Result<(), ErrorCode> {
        self.check_live()?;
        let origins = self.0.origins.lock().unwrap_or_else(|e| e.into_inner());
        if ids.iter().any(|id| {
            origins
                .get(&id.0)
                .is_none_or(|o| !o.active.load(Ordering::Acquire))
        }) {
            return Err(ErrorCode::Denied);
        }
        Ok(())
    }
    pub(crate) fn revoke(&self) {
        self.0.active.store(false, Ordering::Release);
        self.0.cancel.cancel();
        self.0
            .pool
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.0
            .bounded_range_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        for origin in self
            .0
            .origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            origin.active.store(false, Ordering::Release);
            origin.cancel.cancel();
        }
    }

    pub(super) fn has_capability(&self, capability: Capability) -> bool {
        self.0.capabilities.contains(&capability)
    }
    fn allows_origin(&self, kind: TransportKind) -> bool {
        match kind {
            TransportKind::Http => self.0.capabilities.iter().any(|c| {
                matches!(
                    c,
                    Capability::NetHttp | Capability::NetWs | Capability::NetTcp
                )
            }),
            TransportKind::WebSocket => {
                self.has_capability(Capability::NetWs) || self.has_capability(Capability::NetHttp)
            }
            TransportKind::Tcp { .. } => self.has_capability(Capability::NetTcp),
        }
    }

    /// The UI supplies the exact displayed Origin and resolved address set after
    /// confirmation. No discovery/redirect/plugin-form code may call this.
    pub(crate) fn confirm_origin(
        &self,
        raw: &str,
        kind: TransportKind,
        ips: &[IpAddr],
    ) -> Result<Id, ErrorCode> {
        self.check_live()?;
        if !self.allows_origin(kind) {
            return Err(ErrorCode::Denied);
        }
        let (origin, ips) = validate_pins(raw, kind, ips)?;
        let origin = origin.http_equivalent();
        let cookies = Arc::new(super::cookies::CookieJar::new(
            &self.0.owner,
            &self.0.ledger,
        )?);
        let mut origins = self.0.origins.lock().unwrap_or_else(|e| e.into_inner());
        origins.retain(|_, origin| origin.active.load(Ordering::Acquire));
        if origins.len() >= MAX_CONFIRMED_ORIGINS
            && !origins.values().any(|old| old.origin == origin)
        {
            return Err(ErrorCode::QuotaExceeded);
        }
        let id = next_id()?;
        // Reconfirmation replaces the exact Origin and cancels its old pins;
        // multiple live handles cannot preserve a previously revoked address.
        let mut evicted_ids = Vec::new();
        origins.retain(|_, old| {
            if old.origin == origin {
                old.active.store(false, Ordering::Release);
                old.cancel.cancel();
                evicted_ids.push(old.id);
                false
            } else {
                true
            }
        });
        if !evicted_ids.is_empty() {
            let mut pool = self.0.pool.lock().unwrap_or_else(|e| e.into_inner());
            for old_id in evicted_ids {
                pool.evict_origin(old_id);
            }
        }
        origins.insert(
            id,
            Arc::new(ConfirmedOrigin {
                id,
                origin,
                ips,
                active: AtomicBool::new(true),
                cancel: HttpCancel::default(),
                insecure_auth: AtomicBool::new(false),
                cookies,
            }),
        );
        Ok(Id(id))
    }

    /// A separate trusted-host confirmation for credentials over plaintext.
    pub(crate) fn confirm_insecure_auth(&self, id: Id) -> Result<(), ErrorCode> {
        self.check_live()?;
        let origins = self.0.origins.lock().unwrap_or_else(|e| e.into_inner());
        let origin = origins.get(&id.0).ok_or(ErrorCode::StaleHandle)?;
        origin.insecure_auth.store(true, Ordering::Release);
        Ok(())
    }

    pub(crate) fn request(
        &self,
        raw: &str,
        kind: TransportKind,
        origin: Option<Id>,
    ) -> Result<Arc<RequestGrant>, ErrorCode> {
        self.request_normalized(raw, kind, origin, Activity::default())
            .map(|(grant, _)| grant)
    }
    pub(crate) fn request_normalized(
        &self,
        raw: &str,
        kind: TransportKind,
        origin: Option<Id>,
        activity: Activity,
    ) -> Result<(Arc<RequestGrant>, Url), ErrorCode> {
        self.check_live()?;
        if !self.0.capabilities.contains(&kind.capability()) {
            return Err(ErrorCode::Denied);
        }
        let url = normalize_url(raw, kind)?;
        let origin = origin
            .map(|id| {
                self.0
                    .origins
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&id.0)
                    .cloned()
                    .ok_or(ErrorCode::StaleHandle)
            })
            .transpose()?;
        if origin.as_ref().is_some_and(|grant| {
            !grant.active.load(Ordering::Acquire)
                || Origin::of(&url).map(|o| o.http_equivalent()).as_ref() != Ok(&grant.origin)
        }) {
            return Err(ErrorCode::Denied);
        }
        let cancel = match &origin {
            Some(grant) => grant.cancel.child(),
            None => self.0.cancel.child(),
        }
        .map_err(|_| ErrorCode::Cancelled)?;
        Origin::of(&url)?;
        let request = Arc::new(RequestGrant {
            network: self.clone(),
            kind,
            origin,
            redirect_origins: Mutex::new(VecDeque::new()),
            cancel,
            activity,
        });
        request.check_url(&url)?;
        Ok((request, url))
    }
    pub(super) fn allows_public_cookie_domain(&self, domain: &str) -> bool {
        if self.check_live().is_err() {
            return false;
        }
        if !self.has_capability(Capability::NetHttp) && !self.has_capability(Capability::NetWs) {
            return false;
        }
        if !is_public_host_str(domain) {
            return false;
        }
        let declaration = &self.0.declaration;
        if declaration.net_public {
            return true;
        }
        declaration.net_hosts.iter().any(|rule| {
            rule.host
                .strip_prefix("*.")
                .is_some_and(|base| domain == base || matches_host(&rule.host, domain))
        })
    }

    fn is_private_confirmed_origin(&self, http_origin: &Origin) -> bool {
        self.0
            .origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|g| {
                g.active.load(Ordering::Acquire)
                    && g.origin == *http_origin
                    && g.ips.iter().any(|ip| !is_public_or_tun_domain_ip(*ip))
            })
    }

    #[cfg(test)]
    fn is_test_redirect_target(&self, origin: &Origin) -> bool {
        self.0
            .test_redirect_targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(origin)
    }

    pub(super) fn allows_public_url(&self, url: &Url) -> bool {
        if self.check_live().is_err() {
            return false;
        }
        let Ok(origin) = Origin::of(url) else {
            return false;
        };
        if is_non_public_transfer_host(url) {
            return false;
        }
        let http_origin = origin.http_equivalent();
        if self.is_private_confirmed_origin(&http_origin) {
            return false;
        }
        let declaration = &self.0.declaration;
        let public = declaration.net_public
            && (matches!(origin.port, 80 | 443) || declaration.public_ports.contains(&origin.port));
        let host = declaration.net_hosts.iter().any(|rule| {
            matches_host(&rule.host, &origin.host)
                && rule.ports.contains(&origin.port)
                && rule.schemes.contains(&origin.scheme)
        });
        public || host
    }

    pub(crate) fn check_live(&self) -> Result<(), ErrorCode> {
        if self.0.active.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err(ErrorCode::Denied)
        }
    }
}

impl NetworkGrant {
    pub(crate) fn lookup_origin(
        &self,
        raw: &str,
        kind: TransportKind,
    ) -> Result<iris_api::v2::task_result::OriginResult, ErrorCode> {
        self.check_live()?;
        if !self.allows_origin(kind) {
            return Err(ErrorCode::Denied);
        }
        let origin = Origin::of(&normalize_url(raw, kind)?)?;
        let target = origin.http_equivalent();
        let origins = self.0.origins.lock().unwrap_or_else(|e| e.into_inner());
        let (id, grant) = origins
            .iter()
            .find(|(_, g)| g.origin == target && g.active.load(Ordering::Acquire))
            .ok_or(ErrorCode::Denied)?;
        Ok(iris_api::v2::task_result::OriginResult {
            origin: target.display(),
            origin_grant: Id(*id),
            insecure_auth: grant.insecure_auth.load(Ordering::Acquire),
        })
    }
}

pub(crate) struct RequestGrant {
    network: NetworkGrant,
    pub kind: TransportKind,
    origin: Option<Arc<ConfirmedOrigin>>,
    redirect_origins: Mutex<VecDeque<Origin>>,
    cancel: HttpCancel,
    activity: Activity,
}
impl RequestGrant {
    pub(super) fn preload_only(&self) -> bool {
        self.network.videos().is_some_and(|cache| cache.offline)
    }
    pub(super) fn videos(&self) -> Option<&super::video::VideoPreloads> {
        if self.origin.is_some() {
            return None;
        }
        self.network.videos()
    }

    pub(crate) fn for_single_request(&self) -> Result<Arc<RequestGrant>, ErrorCode> {
        self.check_live()?;
        let cancel = self.cancel.child().map_err(|_| ErrorCode::Cancelled)?;
        Ok(Arc::new(RequestGrant {
            network: self.network.clone(),
            kind: self.kind,
            origin: self.origin.clone(),
            redirect_origins: Mutex::new(VecDeque::new()),
            cancel,
            activity: self.activity.clone(),
        }))
    }
    fn has_redirect_origin(&self, origin: &Origin) -> bool {
        self.redirect_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(origin)
    }

    fn allow_redirect_origin(&self, origin: Origin) {
        let mut set = self
            .redirect_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if set.contains(&origin) {
            return;
        }
        if set.len() >= MAX_REDIRECT_ORIGINS {
            set.pop_front();
        }
        set.push_back(origin);
    }
    pub(crate) fn cookies(&self) -> Option<Arc<super::cookies::CookieJar>> {
        self.origin.as_ref().map(|o| o.cookies.clone())
    }
    pub(crate) fn check_credentials(
        &self,
        url: &Url,
        headers: &[(String, String)],
    ) -> Result<(), ErrorCode> {
        if matches!(url.scheme(), "https" | "wss") {
            return Ok(());
        }
        let sensitive = headers.iter().any(|(name, _)| {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "authorization" | "cookie"
            )
        });
        if sensitive
            && !self.origin.as_ref().is_some_and(|origin| {
                Origin::of(url).map(|o| o.http_equivalent()).as_ref() == Ok(&origin.origin)
                    && origin.insecure_auth.load(Ordering::Acquire)
            })
        {
            return Err(ErrorCode::Denied);
        }
        Ok(())
    }
    pub(crate) fn reserve_dns(&self) -> Result<(Reservation, ActivityLease), ErrorCode> {
        self.check_live()?;
        let reservation = self.network.0.ledger.reserve(
            self.owner(),
            &[(Resource::Dns, 1), (Resource::HostBytes, 8192)],
        )?;
        Ok((reservation, self.activity.start()))
    }
    pub(crate) fn background(&self) -> ActivityLease {
        self.activity.start()
    }
    pub(crate) fn cancel(&self) -> &HttpCancel {
        &self.cancel
    }
    pub(crate) fn owner(&self) -> &str {
        self.network.owner()
    }
    pub(crate) fn check_live(&self) -> Result<(), ErrorCode> {
        self.network.check_live()?;
        if self
            .origin
            .as_ref()
            .is_some_and(|o| !o.active.load(Ordering::Acquire))
        {
            return Err(ErrorCode::Denied);
        }
        crate::check_cancelled(&self.cancel)
    }
    pub(crate) fn check_url(&self, url: &Url) -> Result<(), ErrorCode> {
        self.check_live()?;
        let url = normalize_url(url.as_str(), self.kind)?;
        let origin = Origin::of(&url)?;
        let http_origin = origin.http_equivalent();
        let declaration = &self.network.0.declaration;
        let confirmed = self
            .origin
            .as_ref()
            .is_some_and(|grant| grant.origin == http_origin);
        #[cfg(test)]
        if !confirmed
            && self.kind == TransportKind::Http
            && self.network.is_test_redirect_target(&origin)
            && self.has_redirect_origin(&origin)
        {
            return Ok(());
        }
        if !confirmed && is_non_public_transfer_host(&url) {
            return Err(ErrorCode::Denied);
        }
        if let TransportKind::Tcp { tls } = self.kind {
            if confirmed && http_origin.scheme == if tls { "https" } else { "http" } {
                return Ok(());
            }
            let scheme = if tls { "tls" } else { "tcp" };
            return if declaration.tcp_targets.iter().any(|r| {
                r.host == origin.host
                    && r.ports.contains(&origin.port)
                    && r.schemes.iter().any(|s| s == scheme)
            }) {
                Ok(())
            } else {
                Err(ErrorCode::Denied)
            };
        }
        if confirmed {
            return Ok(());
        }
        if self.kind == TransportKind::Http
            && origin.scheme == "https"
            && origin.port == 443
            && self.has_redirect_origin(&origin)
        {
            return Ok(());
        }
        let public = declaration.net_public
            && (matches!(origin.port, 80 | 443) || declaration.public_ports.contains(&origin.port));
        let host = declaration.net_hosts.iter().any(|rule| {
            matches_host(&rule.host, &origin.host)
                && rule.ports.contains(&origin.port)
                && rule.schemes.contains(&origin.scheme)
        });
        if public || host {
            Ok(())
        } else {
            Err(ErrorCode::Denied)
        }
    }
    pub(crate) fn check_address(&self, url: &Url, address: SocketAddr) -> Result<(), ErrorCode> {
        self.check_url(url)?;
        let origin = Origin::of(url)?;
        let http_origin = origin.http_equivalent();
        if address.port() != origin.port {
            return Err(ErrorCode::Denied);
        }
        let ip = address.ip().to_canonical();
        let is_domain = matches!(url.host(), Some(Host::Domain(_)));
        if let Some(grant) = &self.origin
            && grant.origin == http_origin
        {
            if grant.ips.contains(&ip)
                || (is_domain
                    && is_tun_or_nat64_domain_ip(ip)
                    && grant
                        .ips
                        .iter()
                        .all(|pinned| is_public_or_tun_domain_ip(*pinned)))
            {
                return Ok(());
            }
            return Err(ErrorCode::Denied);
        }
        // Redirects off a confirmed origin may only reach separately allowed
        // public/TUN addresses; they never expand a private IP/origin set.
        if address_kind(ip) == AddressKind::Public || (is_domain && is_tun_or_nat64_domain_ip(ip)) {
            return Ok(());
        }
        #[cfg(test)]
        if self.kind == TransportKind::Http
            && self.network.is_test_redirect_target(&origin)
            && self.has_redirect_origin(&origin)
            && ip.is_loopback()
        {
            return Ok(());
        }
        Err(ErrorCode::Denied)
    }
    pub(crate) fn check_redirect(
        &self,
        previous: &Url,
        next: &Url,
        allow_public_cross_origin: bool,
    ) -> Result<(), ErrorCode> {
        self.check_live()?;
        let previous = normalize_url(previous.as_str(), self.kind)?;
        let next = normalize_url(next.as_str(), self.kind)?;
        if matches!(previous.scheme(), "https" | "wss") && !matches!(next.scheme(), "https" | "wss")
        {
            return Err(ErrorCode::Denied);
        }
        let prev_http = Origin::of(&previous)?.http_equivalent();
        let next_origin = Origin::of(&next)?;
        let next_http = next_origin.http_equivalent();
        // Once redirected off a private confirmed origin, external hosts may
        // never bounce the request back into that private origin.
        if let Some(grant) = &self.origin
            && grant.origin == next_http
            && grant.origin != prev_http
            && grant.ips.iter().any(|ip| !is_public_or_tun_domain_ip(*ip))
        {
            return Err(ErrorCode::Denied);
        }
        if self.check_url(&next).is_ok() {
            return Ok(());
        }
        if !allow_public_cross_origin || self.kind != TransportKind::Http || self.origin.is_none() {
            return Err(ErrorCode::Denied);
        }
        self.check_url(&previous)?;
        if !matches!(previous.scheme(), "http" | "https") {
            return Err(ErrorCode::Denied);
        }
        let allowed_public_https = next_origin.scheme == "https"
            && next_origin.port == 443
            && !is_non_public_transfer_host(&next)
            && !self.network.is_private_confirmed_origin(&next_http);
        #[cfg(test)]
        let allowed = allowed_public_https || self.network.is_test_redirect_target(&next_origin);
        #[cfg(not(test))]
        let allowed = allowed_public_https;
        if !allowed {
            return Err(ErrorCode::Denied);
        }
        self.allow_redirect_origin(next_origin);
        Ok(())
    }
    pub(crate) fn bypass_proxy(&self, url: &Url) -> bool {
        let Ok(http_origin) = Origin::of(url).map(|o| o.http_equivalent()) else {
            return false;
        };
        self.origin.as_ref().is_some_and(|grant| {
            grant.origin == http_origin
                && grant.ips.iter().any(|ip| !is_public_or_tun_domain_ip(*ip))
        })
    }

    fn active_confirmed_origin_id(&self) -> Option<u64> {
        self.origin
            .as_ref()
            .filter(|grant| grant.active.load(Ordering::Acquire))
            .map(|grant| grant.id)
    }

    /// Checks out a live idle HTTP/1.1 keep-alive connection scoped to this plugin's
    /// `NetworkGrant`, verified against current URL, origin, proxy, and peer-address policy.
    pub(crate) fn checkout_pooled(
        &self,
        url: &Url,
        proxy: &ProxyRouteKey,
    ) -> Result<Option<Transport>, ErrorCode> {
        self.check_url(url)?;
        let origin = Origin::of(url)?;
        let key = PoolKey {
            confirmed_origin: self.active_confirmed_origin_id(),
            origin,
            proxy: proxy.clone(),
        };
        let mut pool = self
            .network
            .0
            .pool
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Ok(pool.take(&key, |addr| self.check_address(url, addr).is_ok()))
    }

    /// Returns a cleanly drained HTTP/1.1 keep-alive connection to this plugin's pool.
    /// Drops the connection if the grant or origin was revoked concurrently.
    pub(crate) fn return_pooled(
        &self,
        url: &Url,
        proxy: ProxyRouteKey,
        transport: Transport,
        peer_addr: Option<SocketAddr>,
    ) {
        if self.check_url(url).is_err() {
            return;
        }
        let Ok(origin) = Origin::of(url) else {
            return;
        };
        if proxy.is_direct() && peer_addr.is_none() {
            return;
        }
        if let Some(addr) = peer_addr
            && self.check_address(url, addr).is_err()
        {
            return;
        }
        let key = PoolKey {
            confirmed_origin: self.active_confirmed_origin_id(),
            origin,
            proxy,
        };
        let mut pool = self
            .network
            .0
            .pool
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.check_live().is_err() {
            return;
        }
        pool.put(key, transport, peer_addr);
    }

    pub(crate) fn prefers_bounded_probe(&self, url: &Url) -> bool {
        let Ok(origin) = Origin::of(url) else {
            return false;
        };
        self.network
            .0
            .bounded_range_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&origin)
    }

    pub(crate) fn mark_prefers_bounded_probe(&self, url: &Url) {
        let Ok(origin) = Origin::of(url) else {
            return;
        };
        let mut set = self
            .network
            .0
            .bounded_range_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if set.len() >= MAX_BOUNDED_RANGE_ORIGINS && !set.contains(&origin) {
            set.pop_first();
        }
        set.insert(origin);
    }
}

impl iris_base::net::http_client::ConnectionPolicy for RequestGrant {
    fn check_url(&self, url: &Url) -> anyhow::Result<()> {
        RequestGrant::check_url(self, url).map_err(anyhow::Error::new)
    }
    fn check_address(&self, url: &Url, addr: SocketAddr) -> anyhow::Result<()> {
        RequestGrant::check_address(self, url, addr).map_err(anyhow::Error::new)
    }
    fn cancel(&self) -> &HttpCancel {
        RequestGrant::cancel(self)
    }
    fn reserve_dns(&self) -> anyhow::Result<Box<dyn std::any::Any + Send + Sync>> {
        let lease = RequestGrant::reserve_dns(self).map_err(anyhow::Error::new)?;
        Ok(Box::new(lease))
    }
    fn bypass_proxy(&self, url: &Url) -> bool {
        RequestGrant::bypass_proxy(self, url)
    }
}

pub(super) fn validate_pins(
    raw: &str,
    kind: TransportKind,
    ips: &[IpAddr],
) -> Result<(Origin, BTreeSet<IpAddr>), ErrorCode> {
    let url = normalize_url(raw, kind)?;
    if ips.is_empty() || ips.len() > 32 {
        return Err(ErrorCode::InvalidArgument);
    }
    let literal = match url.host() {
        Some(Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => Some(IpAddr::V6(ip).to_canonical()),
        _ => None,
    };
    let is_domain = literal.is_none();
    let ips: BTreeSet<_> = ips.iter().map(|ip| ip.to_canonical()).collect();
    if ips.iter().any(|ip| {
        address_kind(*ip) == AddressKind::Forbidden
            && !(is_domain && is_tun_or_nat64_domain_ip(*ip))
    }) {
        return Err(ErrorCode::Denied);
    }
    if literal.is_some_and(|ip| ips != BTreeSet::from([ip])) {
        return Err(ErrorCode::Denied);
    }
    let is_public_like = |ip: IpAddr| {
        address_kind(ip) == AddressKind::Public || (is_domain && is_tun_or_nat64_domain_ip(ip))
    };
    let private = ips.iter().any(|ip| !is_public_like(*ip));
    if private && ips.iter().any(|ip| is_public_like(*ip)) {
        return Err(ErrorCode::Denied);
    }
    Ok((Origin::of(&url)?, ips))
}

#[cfg(test)]
mod tests {
    use super::{ErrorCode, Id, NetworkGrant, Ordering, Origin, TransportKind, normalize_url};

    impl NetworkGrant {
        pub(crate) fn revoke_origin(&self, id: Id) -> Result<(), ErrorCode> {
            let mut origins = self.0.origins.lock().unwrap_or_else(|e| e.into_inner());
            let origin = origins.remove(&id.0).ok_or(ErrorCode::StaleHandle)?;
            origin.active.store(false, Ordering::Release);
            origin.cancel.cancel();
            self.0
                .pool
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .evict_origin(id.0);
            Ok(())
        }

        /// Registers a local loopback mock CDN origin as a permitted cross-origin
        /// redirect target for offline integration tests without mutating `NetworkGrant`
        /// direct-request authorization.
        pub(crate) fn allow_test_redirect_target(&self, raw: &str) {
            let url = normalize_url(raw, TransportKind::Http).unwrap();
            let origin = Origin::of(&url).unwrap();
            self.0
                .test_redirect_targets
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(origin);
        }
    }
}
