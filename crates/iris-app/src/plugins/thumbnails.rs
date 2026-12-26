//! Bounded remote plugin thumbnail cache and quota-cooldown scheduler
//! owned alongside [`super::PluginController`], shared between `SourcePage`
//! entries, visible playback covers and `Widget::ListItem` thumbnails.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures::channel::oneshot::Canceled;
use iris_api::RemoteResource;
use iris_api::v2::source::{MediaDetails, PlaylistEntry};
use iris_api::v2::{Capability, ErrorCode, Generation, Id};
use iris_base::net::http_client::HttpCancel;
use iris_core::media_uri::MediaUri;
use iris_plugin_host::{
    BackgroundResult, Binding, PluginStatus, RetainedThumbnail, ThumbnailReceiver,
};

use super::sources::PairKey;
use super::{CatalogEntryKey, PluginController};

pub const MAX_REMOTE_THUMB_CONCURRENT: usize = 3;
pub const QUOTA_RETRY_COOLDOWN: Duration = Duration::from_secs(2);
pub(super) const MAX_CACHED_REMOTE_THUMBS: usize = 96;

pub type ThumbKey = (String, String);

/// A live cover lookup, derived from an authorized stream or a visible row.
/// Only its opaque cache key survives the UI frame.
pub struct CoverRequest<'a> {
    window: Id,
    key: ThumbKey,
    binding: &'a Arc<Binding>,
    resource: &'a RemoteResource,
}

impl CoverRequest<'_> {
    pub fn key(&self) -> &ThumbKey {
        &self.key
    }
}

fn media_cover(details: &MediaDetails) -> Option<&RemoteResource> {
    details
        .cover
        .as_ref()
        .filter(|_| details.unavailable_reason.is_none())
}

fn is_cover_key(key: &ThumbKey) -> bool {
    key.0 == "\0cover"
}

fn is_directory_key(key: &ThumbKey) -> bool {
    !is_widget_key(key) && !is_cover_key(key)
}

/// Monotonically fenced thumbnail fetch key returned inside [`StartedThumbnailFetch`]
/// and passed back into [`ThumbnailCache::finish_fetch`] / [`ThumbnailCache::finish_widget_fetch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThumbnailFetchKey {
    key: ThumbKey,
    fetch_id: u64,
}

impl ThumbnailFetchKey {
    pub fn fetch_id(&self) -> u64 {
        self.fetch_id
    }

    pub fn thumb_key(&self) -> &ThumbKey {
        &self.key
    }
}

/// In-flight background thumbnail fetch handle returned by [`ThumbnailCache::begin_fetch`]
/// and [`ThumbnailCache::begin_widget_fetch`].
pub struct StartedThumbnailFetch<T> {
    pub plugin_id: String,
    pub view: Id,
    pub binding: Arc<Binding>,
    pub generation: Generation,
    pub key: ThumbnailFetchKey,
    pub rx: ThumbnailReceiver<T>,
}

struct CachedThumbnail<T> {
    binding: Arc<Binding>,
    retained: RetainedThumbnail<T>,
    last_access: AtomicU64,
}

fn widget_key_prefix(plugin_id: &str) -> String {
    format!("\0w:{}:{plugin_id}:", plugin_id.len())
}

fn is_widget_key(key: &ThumbKey) -> bool {
    key.0.starts_with("\0w:")
}

/// FNV-1a 64-bit hash over request headers so sensitive header values (e.g. Cookie /
/// Authorization) are never stored in plaintext inside cache keys.
fn hash_headers(headers: &[(String, String)]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (k, v) in headers {
        for &byte in k.as_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        for &byte in v.as_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xfe;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn format_widget_scope(
    dst: &mut impl std::fmt::Write,
    plugin_id: &str,
    installation_id: &str,
) -> std::fmt::Result {
    write!(dst, "\0w:{}:{plugin_id}:{installation_id}", plugin_id.len())
}

fn format_widget_item(
    dst: &mut impl std::fmt::Write,
    resource: &RemoteResource,
) -> std::fmt::Result {
    let grant = resource.origin_grant.map_or(0, |id| id.0);
    let hdr_hash = hash_headers(&resource.headers);
    write!(dst, "{hdr_hash:016x}:{grant}:{}", resource.url)
}

fn widget_thumb_key(plugin_id: &str, installation_id: &str, resource: &RemoteResource) -> ThumbKey {
    let mut scope = String::with_capacity(plugin_id.len() + installation_id.len() + 16);
    let _ = format_widget_scope(&mut scope, plugin_id, installation_id);
    let mut item = String::with_capacity(resource.url.len() + 32);
    let _ = format_widget_item(&mut item, resource);
    (scope, item)
}

/// Fixed-capacity stack UTF-8 buffer for zero-allocation widget thumbnail lookups.
struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackBuf<N> {
    fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or_default()
    }
}

impl<const N: usize> std::fmt::Write for StackBuf<N> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        if self.len + bytes.len() > N {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

fn with_widget_key<R>(
    plugin_id: &str,
    installation_id: &str,
    resource: &RemoteResource,
    f: impl FnOnce(&str, &str) -> R,
) -> R {
    let mut scope = StackBuf::<160>::new();
    let mut item = StackBuf::<512>::new();
    if format_widget_scope(&mut scope, plugin_id, installation_id).is_ok()
        && format_widget_item(&mut item, resource).is_ok()
    {
        return f(scope.as_str(), item.as_str());
    }
    let (scope, item) = widget_thumb_key(plugin_id, installation_id, resource);
    f(&scope, &item)
}

struct PendingThumbnailFetch {
    cancel: Option<HttpCancel>,
    fetch_id: u64,
    plugin_id: String,
}

impl Drop for PendingThumbnailFetch {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }
}

struct ThumbnailCooldownEntry {
    until: Instant,
    plugin_id: Option<String>,
}

/// Generic LRU cache + concurrency/cooldown tracker for decoded remote plugin thumbnails.
pub struct ThumbnailCache<T> {
    cache: HashMap<ThumbKey, CachedThumbnail<T>>,
    access_clock: AtomicU64,
    pending: HashMap<ThumbKey, PendingThumbnailFetch>,
    next_fetch_id: u64,
    cooldown: HashMap<ThumbKey, ThumbnailCooldownEntry>,
    cover_hash: RandomState,
    source_cancel: HttpCancel,
    widget_cancels: HashMap<String, HttpCancel>,
}

impl<T> Default for ThumbnailCache<T> {
    fn default() -> Self {
        Self {
            cache: HashMap::new(),
            access_clock: AtomicU64::new(0),
            pending: HashMap::new(),
            next_fetch_id: 0,
            cooldown: HashMap::new(),
            cover_hash: RandomState::new(),
            source_cancel: HttpCancel::default(),
            widget_cancels: HashMap::new(),
        }
    }
}

impl<T> Drop for ThumbnailCache<T> {
    fn drop(&mut self) {
        self.source_cancel.cancel();
        for cancel in self.widget_cancels.values() {
            cancel.cancel();
        }
    }
}

impl<T> ThumbnailCache<T> {
    pub fn reset(&mut self) {
        // Keep `next_fetch_id` strictly monotonic across resets so stale in-flight completions
        // from before `reset()` can never collide with a newly started fetch.
        let next_fetch_id = self.next_fetch_id;
        *self = Self::default();
        self.next_fetch_id = next_fetch_id;
    }

    /// Cancels and drops only `SourcePage` thumbnails while retaining live widget thumbnails.
    pub fn reset_source_entries(&mut self) {
        self.source_cancel.cancel();
        self.source_cancel = HttpCancel::default();
        self.cache.retain(|k, _| !is_directory_key(k));
        self.pending.retain(|k, _| !is_directory_key(k));
        self.cooldown.retain(|k, _| !is_directory_key(k));
    }

    /// Drops cached entries whose owning plugin `Binding` is no longer live, releasing
    /// their `Ledger` `HostBytes` leases immediately.
    pub fn prune_dead(&mut self) {
        self.cache.retain(|_, entry| entry.binding.is_live());
    }

    /// Evicts all cached, pending, and cooled-down thumbnail entries (both `SourcePage` and
    /// widget fetches) for `plugin_id` and cancels its in-flight fetch tokens.
    pub fn evict_plugin(&mut self, plugin_id: &str) {
        let prefix = widget_key_prefix(plugin_id);
        if let Some(cancel) = self.widget_cancels.remove(plugin_id) {
            cancel.cancel();
        }
        let had_source_pending = self
            .pending
            .iter()
            .any(|(k, entry)| is_directory_key(k) && entry.plugin_id == plugin_id);
        if had_source_pending {
            self.source_cancel.cancel();
            self.source_cancel = HttpCancel::default();
        }
        self.cache.retain(|k, entry| {
            entry.binding.installed.plugin_id != plugin_id && !k.0.starts_with(&prefix)
        });
        self.pending
            .retain(|k, entry| entry.plugin_id != plugin_id && !k.0.starts_with(&prefix));
        self.cooldown.retain(|k, entry| {
            entry.plugin_id.as_deref() != Some(plugin_id) && !k.0.starts_with(&prefix)
        });
    }

    fn alloc_fetch_id(&mut self) -> u64 {
        self.next_fetch_id = self.next_fetch_id.wrapping_add(1);
        if self.next_fetch_id == 0 {
            self.next_fetch_id = 1;
        }
        self.next_fetch_id
    }

    fn has_live_cached(&self, lookup: &dyn PairKey, binding: &Arc<Binding>) -> bool {
        self.cache
            .get(lookup)
            .is_some_and(|e| e.binding.is_live() && Arc::ptr_eq(&e.binding, binding))
    }

    fn can_start_pair(&self, first: &str, second: &str, now: Instant) -> bool {
        let lookup: &dyn PairKey = &(first, second);
        self.pending.len() < MAX_REMOTE_THUMB_CONCURRENT
            && !self.pending.contains_key(lookup)
            && self
                .cooldown
                .get(lookup)
                .is_none_or(|entry| now >= entry.until)
    }

    pub fn can_start(&self, key: &ThumbKey, now: Instant) -> bool {
        self.can_start_pair(&key.0, &key.1, now)
    }

    pub fn record_cooldown(&mut self, key: ThumbKey, now: Instant) {
        self.record_cooldown_for_plugin(key, None, now);
    }

    fn record_cooldown_for_plugin(
        &mut self,
        key: ThumbKey,
        plugin_id: Option<String>,
        now: Instant,
    ) {
        if self.cooldown.len() >= 128 {
            self.cooldown.retain(|_, entry| now < entry.until);
            if self.cooldown.len() >= 128
                && let Some(first) = self.cooldown.keys().next().cloned()
            {
                self.cooldown.remove(&first);
            }
        }
        self.cooldown.insert(
            key,
            ThumbnailCooldownEntry {
                until: now + QUOTA_RETRY_COOLDOWN,
                plugin_id,
            },
        );
    }

    fn live_widget_binding<'a>(
        ctrl: &'a PluginController,
        plugin_id: &str,
    ) -> Option<&'a Arc<Binding>> {
        if !ctrl.is_ready(plugin_id) {
            return None;
        }
        ctrl.list()
            .iter()
            .find(|p| p.id == plugin_id && p.enabled && p.status == PluginStatus::Ready)
            .and_then(|p| p.binding.as_ref())
            .filter(|b| {
                b.is_live()
                    && b.installed.grants.contains(&Capability::NetHttp)
                    && (b.installed.grants.contains(&Capability::UiSidebar)
                        || b.installed.grants.contains(&Capability::UiModal))
            })
    }

    fn next_access_stamp(&self) -> u64 {
        self.access_clock.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn insert_lru(&mut self, key: ThumbKey, binding: Arc<Binding>, retained: RetainedThumbnail<T>) {
        let already_present = self.cache.contains_key(&key);
        evict_lru_for_insert(
            &mut self.cache,
            already_present,
            MAX_CACHED_REMOTE_THUMBS,
            |e| e.last_access.load(Ordering::Relaxed),
        );
        let stamp = self.next_access_stamp();
        self.cache.insert(
            key,
            CachedThumbnail {
                binding,
                retained,
                last_access: AtomicU64::new(stamp),
            },
        );
    }

    #[allow(clippy::type_complexity)]
    fn register_spawned_fetch(
        &mut self,
        plugin_id: String,
        view: Id,
        binding: Arc<Binding>,
        key: ThumbKey,
        now: Instant,
        spawned: Result<Option<(Generation, ThumbnailReceiver<T>)>, ErrorCode>,
    ) -> Option<StartedThumbnailFetch<T>> {
        let (generation, rx) = match spawned {
            Ok(Some(started)) => started,
            Ok(None) => return None,
            Err(ErrorCode::QuotaExceeded | ErrorCode::Backpressure) => {
                self.record_cooldown_for_plugin(key, Some(plugin_id), now);
                return None;
            }
            Err(_) => return None,
        };
        let fetch_id = self.alloc_fetch_id();
        self.pending.insert(
            key.clone(),
            PendingThumbnailFetch {
                cancel: None,
                fetch_id,
                plugin_id: plugin_id.clone(),
            },
        );
        Some(StartedThumbnailFetch {
            plugin_id,
            view,
            binding,
            generation,
            key: ThumbnailFetchKey { key, fetch_id },
            rx,
        })
    }

    #[allow(clippy::type_complexity)]
    fn apply_fetch_completion(
        &mut self,
        binding: &Arc<Binding>,
        ticket: ThumbnailFetchKey,
        still_valid: bool,
        outcome: Result<Result<BackgroundResult<RetainedThumbnail<T>>, ErrorCode>, Canceled>,
        now: Instant,
    ) -> bool {
        if self
            .pending
            .get(&ticket.key)
            .is_none_or(|p| p.fetch_id != ticket.fetch_id)
        {
            return false;
        }
        let pending = self.pending.remove(&ticket.key);
        self.prune_dead();
        if !still_valid {
            return false;
        }
        match outcome {
            Ok(Ok(result)) => {
                self.cooldown.remove(&ticket.key);
                let retained = result.value;
                // A failed cover decode is also terminal; the next visible
                // row can now use this bounded worker slot.
                let changed = retained.image.is_some() || is_cover_key(&ticket.key);
                self.insert_lru(ticket.key, binding.clone(), retained);
                changed
            }
            Ok(Err(ErrorCode::QuotaExceeded | ErrorCode::Backpressure)) => {
                let owner = pending.map(|p| p.plugin_id.clone());
                self.record_cooldown_for_plugin(ticket.key, owner, now);
                false
            }
            Ok(Err(_)) | Err(_) => false,
        }
    }

    pub fn playback_cover<'a>(
        &self,
        ctrl: &'a PluginController,
        index: Option<usize>,
        privacy_epoch: u64,
    ) -> Option<CoverRequest<'a>> {
        let stream = &ctrl.stream;
        let (binding, source, entry, details) = if let Some(index) = index {
            let item = stream.playlist.get(index)?;
            (
                stream.playlist_binding.as_ref()?,
                item.source_id.as_str(),
                item.entry_id.as_str(),
                item.details.as_ref()?,
            )
        } else {
            let meta = ctrl.active_stream_meta()?;
            let binding = stream.current_binding()?;
            if meta.plugin_id.as_deref() != Some(binding.installed.plugin_id.as_str()) {
                return None;
            }
            let (source, entry) = match &meta.resolved_child {
                Some((source, entry)) => (source.as_str(), entry.as_str()),
                None => (meta.source_id.as_deref()?, meta.entry_id.as_deref()?),
            };
            (binding, source, entry, meta.details.as_ref()?)
        };
        let snapshot = stream.playlist_snapshot.as_deref().filter(|_| {
            stream
                .playlist_binding
                .as_ref()
                .is_some_and(|b| Arc::ptr_eq(binding, b))
                && (index.is_some()
                    || stream
                        .playlist_current
                        .and_then(|i| stream.playlist.get(i))
                        .is_some_and(|row| row.source_id == source && row.entry_id == entry))
        });
        self.cover(
            ctrl,
            binding,
            (source, entry),
            media_cover(details)?,
            details.cover_revision.as_deref().or(snapshot),
            privacy_epoch,
        )
    }

    pub fn queue_cover<'a>(
        &self,
        ctrl: &'a PluginController,
        uri: &MediaUri,
        item: &'a PlaylistEntry,
        privacy_epoch: u64,
    ) -> Option<CoverRequest<'a>> {
        let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = uri
        else {
            return None;
        };
        if item.source_id != *source_id || item.entry_id != *entry_id {
            return None;
        }
        let binding = ctrl
            .list()
            .iter()
            .find(|p| p.id == *plugin_id && p.enabled)?
            .binding
            .as_ref()?;
        let details = item.details.as_ref()?;
        self.cover(
            ctrl,
            binding,
            (source_id, entry_id),
            media_cover(details)?,
            details.cover_revision.as_deref(),
            privacy_epoch,
        )
    }

    /// A workbench row belongs to its own visit, independent of the native
    /// browser's current page. Resolve it again on completion and on every draw.
    pub fn visit_cover<'a>(
        &self,
        ctrl: &'a PluginController,
        visit_id: u64,
        key: &CatalogEntryKey,
        privacy_epoch: u64,
    ) -> Option<CoverRequest<'a>> {
        let visit = ctrl.catalog_visits.visit(visit_id)?;
        let entry = &visit.find_entry(key)?.entry;
        let details = entry.details.as_ref();
        let resource = entry.thumbnail.as_ref().or_else(|| media_cover(details?))?;
        self.cover(
            ctrl,
            visit.binding(ctrl)?,
            (&visit.source_id, entry.playback_id()),
            resource,
            details
                .and_then(|d| d.cover_revision.as_deref())
                .or(visit.revision.as_deref()),
            privacy_epoch,
        )
    }

    fn cover<'a>(
        &self,
        ctrl: &'a PluginController,
        binding: &'a Arc<Binding>,
        media: (&str, &str),
        resource: &'a RemoteResource,
        revision: Option<&str>,
        privacy_epoch: u64,
    ) -> Option<CoverRequest<'a>> {
        let installed = &binding.installed;
        let window = ctrl.window.cover_window(binding, resource)?;
        if !ctrl
            .window
            .media_sources()
            .iter()
            .any(|(pid, _, s)| *pid == installed.plugin_id && s.id == media.0)
        {
            return None;
        }
        // Keep URLs, headers and grants out of cache keys. A process-local keyed
        // hash also separates recycled URLs across provider or privacy changes.
        let fingerprint = self.cover_hash.hash_one((
            window,
            (&installed.installation_id, installed.digest),
            media,
            revision,
            160u32,
            (&resource.url, &resource.headers, resource.origin_grant),
            ctrl.generation().context,
            privacy_epoch,
        ));
        Some(CoverRequest {
            window,
            key: ("\0cover".into(), format!("{fingerprint:016x}")),
            binding,
            resource,
        })
    }

    pub fn cached_cover(&self, request: &CoverRequest<'_>) -> Option<&T> {
        let entry = self.cache.get(&request.key).filter(|entry| {
            entry.binding.is_live() && Arc::ptr_eq(&entry.binding, request.binding)
        })?;
        entry
            .last_access
            .store(self.next_access_stamp(), Ordering::Relaxed);
        entry.retained.image.as_ref()
    }

    /// Keep one demand per resource in caller priority order. A dense grid can
    /// exceed the LRU, in which case fetching every poster would evict visible
    /// entries and reschedule them on every completion.
    pub fn select_visible_covers<'a>(
        &mut self,
        mut requests: Vec<CoverRequest<'a>>,
    ) -> Vec<CoverRequest<'a>> {
        let mut visible = HashSet::new();
        requests
            .retain(|r| visible.len() < MAX_CACHED_REMOTE_THUMBS && visible.insert(r.key.clone()));
        let keep = |key: &ThumbKey| !is_cover_key(key) || visible.contains(key);
        self.pending.retain(|key, _| keep(key));
        self.cache.retain(|key, _| keep(key));
        requests
    }

    pub fn begin_cover_fetch(
        &mut self,
        ctrl: &PluginController,
        request: CoverRequest<'_>,
        now: Instant,
        decode: impl FnOnce(&[u8], &mut dyn FnMut(u64) -> bool) -> Option<T> + Send + 'static,
    ) -> Option<StartedThumbnailFetch<T>>
    where
        T: Send + 'static,
    {
        if !self.cooldown.is_empty() {
            self.cooldown.retain(|_, entry| now < entry.until);
        }
        let CoverRequest {
            window,
            key,
            binding,
            resource,
        } = request;
        if self.has_live_cached(&key, binding)
            || !self.can_start(&key, now)
            || ctrl.window.cover_window(binding, resource) != Some(window)
        {
            return None;
        }
        let plugin_id = &binding.installed.plugin_id;
        let cancel = HttpCancel::default();
        let spawned = ctrl.window().spawn_thumbnail_fetch(
            plugin_id,
            binding.clone(),
            resource.clone(),
            &cancel,
            decode,
        );
        let started = self.register_spawned_fetch(
            plugin_id.clone(),
            Id(0),
            binding.clone(),
            key,
            now,
            spawned,
        )?;
        self.pending.get_mut(started.key.thumb_key())?.cancel = Some(cancel);
        Some(started)
    }

    #[allow(clippy::type_complexity)]
    pub fn finish_cover_fetch(
        &mut self,
        current: Option<&CoverRequest<'_>>,
        binding: &Arc<Binding>,
        ticket: ThumbnailFetchKey,
        outcome: Result<Result<BackgroundResult<RetainedThumbnail<T>>, ErrorCode>, Canceled>,
        now: Instant,
    ) -> bool {
        let valid = current.is_some_and(|r| r.key == ticket.key && Arc::ptr_eq(binding, r.binding))
            && binding.is_live();
        self.apply_fetch_completion(binding, ticket, valid, outcome, now)
    }

    pub fn cached(&self, ctrl: &PluginController, uri: &MediaUri) -> Option<&T> {
        let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = uri
        else {
            return None;
        };
        let binding = ctrl.page_binding()?;
        if !binding.is_live() || binding.installed.plugin_id != *plugin_id {
            return None;
        }
        let lookup: &dyn PairKey = &(source_id.as_str(), entry_id.as_str());
        let entry = self
            .cache
            .get(lookup)
            .filter(|e| e.binding.is_live() && Arc::ptr_eq(&e.binding, binding))?;
        entry
            .last_access
            .store(self.next_access_stamp(), Ordering::Relaxed);
        entry.retained.image.as_ref()
    }

    pub fn needs_fetch(&self, ctrl: &PluginController, uri: &MediaUri, now: Instant) -> bool {
        let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = uri
        else {
            return false;
        };
        let Some(binding) = ctrl.page_binding() else {
            return false;
        };
        if !binding.is_live() || binding.installed.plugin_id != *plugin_id {
            return false;
        }
        let lookup: &dyn PairKey = &(source_id.as_str(), entry_id.as_str());
        if self.has_live_cached(lookup, binding) || !self.can_start_pair(source_id, entry_id, now) {
            return false;
        }
        ctrl.source_entry_for_plugin(plugin_id, source_id, entry_id)
            .is_some_and(|e| e.thumbnail.is_some())
    }

    pub fn begin_fetch(
        &mut self,
        ctrl: &PluginController,
        uri: &MediaUri,
        now: Instant,
        decode: impl FnOnce(&[u8], &mut dyn FnMut(u64) -> bool) -> Option<T> + Send + 'static,
    ) -> Option<StartedThumbnailFetch<T>>
    where
        T: Send + 'static,
    {
        self.prune_dead();
        let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = uri
        else {
            return None;
        };
        let binding = ctrl.page_binding()?;
        if !binding.is_live() || binding.installed.plugin_id != *plugin_id {
            return None;
        }
        let lookup: &dyn PairKey = &(source_id.as_str(), entry_id.as_str());
        if self.has_live_cached(lookup, binding) || !self.can_start_pair(source_id, entry_id, now) {
            return None;
        }
        let (owner, view) = ctrl.active_browse_view()?;
        if owner != plugin_id {
            return None;
        }
        let resource = ctrl
            .source_entry_for_plugin(plugin_id, source_id, entry_id)
            .and_then(|e| e.thumbnail.clone())?;
        let binding = binding.clone();
        let owner = owner.clone();
        let view = *view;
        let key = (source_id.clone(), entry_id.clone());
        let spawned = ctrl.window().spawn_thumbnail_fetch(
            plugin_id,
            binding.clone(),
            resource,
            &self.source_cancel,
            decode,
        );
        self.register_spawned_fetch(owner, view, binding, key, now, spawned)
    }

    /// Completes a background `SourcePage` thumbnail fetch, returning `true` when the view changed.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn finish_fetch(
        &mut self,
        ctrl: &PluginController,
        plugin_id: &str,
        view: Id,
        binding: &Arc<Binding>,
        generation: Generation,
        key: ThumbnailFetchKey,
        outcome: Result<Result<BackgroundResult<RetainedThumbnail<T>>, ErrorCode>, Canceled>,
        now: Instant,
    ) -> bool {
        let view_live = ctrl
            .active_browse_view()
            .is_some_and(|(cur_owner, cur_view)| cur_owner == plugin_id && *cur_view == view);
        let still_valid =
            binding.is_live() && view_live && ctrl.generation().context == generation.context;
        self.apply_fetch_completion(binding, key, still_valid, outcome, now)
    }

    /// Side-effect-free lookup of a cached `Widget::ListItem` thumbnail for a live plugin.
    pub fn cached_widget(
        &self,
        ctrl: &PluginController,
        plugin_id: &str,
        resource: &RemoteResource,
    ) -> Option<&T> {
        let binding = Self::live_widget_binding(ctrl, plugin_id)?;
        with_widget_key(
            plugin_id,
            &binding.installed.installation_id,
            resource,
            |scope, item| {
                let lookup: &dyn PairKey = &(scope, item);
                let entry = self
                    .cache
                    .get(lookup)
                    .filter(|e| e.binding.is_live() && Arc::ptr_eq(&e.binding, binding))?;
                entry
                    .last_access
                    .store(self.next_access_stamp(), Ordering::Relaxed);
                entry.retained.image.as_ref()
            },
        )
    }

    /// Side-effect-free check whether a `Widget::ListItem` thumbnail should be fetched.
    pub fn needs_widget_fetch(
        &self,
        ctrl: &PluginController,
        plugin_id: &str,
        resource: &RemoteResource,
        now: Instant,
    ) -> bool {
        let Some(binding) = Self::live_widget_binding(ctrl, plugin_id) else {
            return false;
        };
        with_widget_key(
            plugin_id,
            &binding.installed.installation_id,
            resource,
            |scope, item| {
                let lookup: &dyn PairKey = &(scope, item);
                !self.has_live_cached(lookup, binding) && self.can_start_pair(scope, item, now)
            },
        )
    }

    /// Starts a bounded background fetch for a `Widget::ListItem` thumbnail under the
    /// plugin's own `NetworkGrant` and shared concurrency/cooldown/LRU limits.
    pub fn begin_widget_fetch(
        &mut self,
        ctrl: &PluginController,
        plugin_id: &str,
        resource: RemoteResource,
        now: Instant,
        decode: impl FnOnce(&[u8], &mut dyn FnMut(u64) -> bool) -> Option<T> + Send + 'static,
    ) -> Option<StartedThumbnailFetch<T>>
    where
        T: Send + 'static,
    {
        self.prune_dead();
        let binding = Self::live_widget_binding(ctrl, plugin_id)?;
        let should_skip = with_widget_key(
            plugin_id,
            &binding.installed.installation_id,
            &resource,
            |scope, item| {
                let lookup: &dyn PairKey = &(scope, item);
                self.has_live_cached(lookup, binding) || !self.can_start_pair(scope, item, now)
            },
        );
        if should_skip {
            return None;
        }
        let binding = binding.clone();
        let key = widget_thumb_key(plugin_id, &binding.installed.installation_id, &resource);
        let cancel = self
            .widget_cancels
            .entry(plugin_id.to_owned())
            .or_default()
            .clone();
        let spawned = ctrl.window().spawn_widget_thumbnail_fetch(
            plugin_id,
            binding.clone(),
            resource,
            &cancel,
            decode,
        );
        self.register_spawned_fetch(plugin_id.to_owned(), Id(0), binding, key, now, spawned)
    }

    /// Completes a background `Widget::ListItem` thumbnail fetch, returning `true` if UI should repaint.
    #[allow(clippy::type_complexity)]
    pub fn finish_widget_fetch(
        &mut self,
        ctrl: &PluginController,
        binding: &Arc<Binding>,
        generation: Generation,
        key: ThumbnailFetchKey,
        outcome: Result<Result<BackgroundResult<RetainedThumbnail<T>>, ErrorCode>, Canceled>,
        now: Instant,
    ) -> bool {
        let still_valid = binding.is_live() && ctrl.generation().context == generation.context;
        self.apply_fetch_completion(binding, key, still_valid, outcome, now)
    }
}

fn evict_lru_for_insert<V>(
    cache: &mut HashMap<ThumbKey, V>,
    already_present: bool,
    max_entries: usize,
    access_of: impl Fn(&V) -> u64,
) {
    if !already_present {
        while cache.len() >= max_entries {
            let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, entry)| access_of(entry))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            cache.remove(&oldest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_thumb_keys_isolate_plugins_grants_and_headers_without_leaking_secrets() {
        let secret = "Bearer super-secret-token-xyz";
        let res_a = RemoteResource {
            url: "https://cdn.example.com/cover.jpg".into(),
            headers: vec![("Authorization".into(), secret.into())],
            origin_grant: Some(Id(1)),
        };
        let res_b = RemoteResource {
            url: "https://cdn.example.com/cover.jpg".into(),
            headers: vec![("Authorization".into(), "Bearer other".into())],
            origin_grant: Some(Id(1)),
        };
        let res_c = RemoteResource {
            url: "https://cdn.example.com/cover.jpg".into(),
            headers: vec![("Authorization".into(), secret.into())],
            origin_grant: Some(Id(2)),
        };

        let ka = widget_thumb_key("demo.bili", "inst-1", &res_a);
        let kb = widget_thumb_key("demo.bili", "inst-1", &res_b);
        let kc = widget_thumb_key("demo.bili", "inst-1", &res_c);
        let kd = widget_thumb_key("demo.bili", "inst-2", &res_a);
        let ke = widget_thumb_key("demo.other", "inst-1", &res_a);

        assert!(is_widget_key(&ka));
        assert!(!is_widget_key(&("source_a".into(), "entry_1".into())));
        assert!(!ka.0.contains(secret) && !ka.1.contains(secret));
        assert_ne!(ka, kb);
        assert_ne!(ka, kc);
        assert_ne!(ka, kd);
        assert_ne!(ka, ke);

        // Length-prefixed plugin id prevents delimiter collisions.
        let p1 = widget_thumb_key("a:b", "c", &res_a);
        let p2 = widget_thumb_key("a", "b:c", &res_a);
        assert_ne!(p1, p2);
    }

    #[test]
    fn reset_source_entries_and_evict_plugin_respect_widget_isolation_and_concurrency() {
        let now = Instant::now();
        let mut cache: ThumbnailCache<u32> = ThumbnailCache::default();
        let src_key = ("nas".to_owned(), "video-1".to_owned());
        let res = RemoteResource {
            url: "https://cdn.example.com/a.jpg".into(),
            headers: Vec::new(),
            origin_grant: None,
        };
        let w_key = widget_thumb_key("demo.a", "inst-1", &res);
        let w_key_other = widget_thumb_key("demo.b", "inst-2", &res);

        cache.pending.insert(
            src_key.clone(),
            PendingThumbnailFetch {
                cancel: None,
                fetch_id: 1,
                plugin_id: "demo.a".into(),
            },
        );
        cache.pending.insert(
            w_key.clone(),
            PendingThumbnailFetch {
                cancel: None,
                fetch_id: 2,
                plugin_id: "demo.a".into(),
            },
        );
        cache.pending.insert(
            w_key_other.clone(),
            PendingThumbnailFetch {
                cancel: None,
                fetch_id: 3,
                plugin_id: "demo.b".into(),
            },
        );
        assert!(!cache.can_start(&("nas".into(), "video-2".into()), now));

        cache.record_cooldown_for_plugin(src_key.clone(), Some("demo.a".into()), now);
        cache.record_cooldown_for_plugin(w_key.clone(), Some("demo.a".into()), now);

        // Resetting source entries clears only source pending/cooldown while preserving widget keys.
        cache.reset_source_entries();
        assert!(!cache.pending.contains_key(&src_key));
        assert!(!cache.cooldown.contains_key(&src_key));
        assert!(cache.pending.contains_key(&w_key));
        assert!(cache.cooldown.contains_key(&w_key));
        assert!(cache.pending.contains_key(&w_key_other));

        // Re-add a source pending/cooldown + widget cancel for demo.a; evicting demo.a must
        // clear BOTH SourcePage and widget pending/cooldown and cancel its tokens without touching demo.b.
        let src_cancel_before = cache.source_cancel.clone();
        let w_cancel_a = cache
            .widget_cancels
            .entry("demo.a".into())
            .or_default()
            .clone();
        let w_cancel_b = cache
            .widget_cancels
            .entry("demo.b".into())
            .or_default()
            .clone();
        cache.pending.insert(
            src_key.clone(),
            PendingThumbnailFetch {
                cancel: None,
                fetch_id: 4,
                plugin_id: "demo.a".into(),
            },
        );
        cache.record_cooldown_for_plugin(src_key.clone(), Some("demo.a".into()), now);

        cache.evict_plugin("demo.a");
        assert!(src_cancel_before.is_cancelled());
        assert!(!cache.source_cancel.is_cancelled());
        assert!(w_cancel_a.is_cancelled());
        assert!(!w_cancel_b.is_cancelled());
        assert!(!cache.pending.contains_key(&src_key));
        assert!(!cache.cooldown.contains_key(&src_key));
        assert!(!cache.pending.contains_key(&w_key));
        assert!(!cache.cooldown.contains_key(&w_key));
        assert!(cache.pending.contains_key(&w_key_other));
    }

    #[test]
    fn evict_lru_updating_existing_key_at_capacity_preserves_other_entries() {
        let mut cache: HashMap<ThumbKey, (u32, u64)> = HashMap::new();
        let mut stamp = 0u64;
        for i in 0..MAX_CACHED_REMOTE_THUMBS {
            let k = ("src".to_owned(), format!("e{i}"));
            let exists = cache.contains_key(&k);
            evict_lru_for_insert(&mut cache, exists, MAX_CACHED_REMOTE_THUMBS, |v| v.1);
            stamp += 1;
            cache.insert(k, (i as u32, stamp));
        }
        assert_eq!(cache.len(), MAX_CACHED_REMOTE_THUMBS);

        // Updating an already-present key at full capacity must NOT evict `("src", "e0")`.
        let update_key = ("src".to_owned(), "e5".to_owned());
        let exists = cache.contains_key(&update_key);
        evict_lru_for_insert(&mut cache, exists, MAX_CACHED_REMOTE_THUMBS, |v| v.1);
        stamp += 1;
        cache.insert(update_key.clone(), (999, stamp));
        assert_eq!(cache.len(), MAX_CACHED_REMOTE_THUMBS);
        assert!(cache.contains_key(&("src".to_owned(), "e0".to_owned())));
        assert_eq!(cache[&update_key].0, 999);

        // Touching `e0` bumps its access stamp so inserting a brand-new key evicts `e1` instead.
        stamp += 1;
        cache
            .get_mut(&("src".to_owned(), "e0".to_owned()))
            .unwrap()
            .1 = stamp;
        let fresh_key = ("src".to_owned(), "brand-new".to_owned());
        let exists = cache.contains_key(&fresh_key);
        evict_lru_for_insert(&mut cache, exists, MAX_CACHED_REMOTE_THUMBS, |v| v.1);
        stamp += 1;
        cache.insert(fresh_key, (1000, stamp));
        assert_eq!(cache.len(), MAX_CACHED_REMOTE_THUMBS);
        assert!(cache.contains_key(&("src".to_owned(), "e0".to_owned())));
        assert!(!cache.contains_key(&("src".to_owned(), "e1".to_owned())));
    }

    #[test]
    fn fetch_ids_are_monotonic_across_resets_and_reject_stale_pending_tickets() {
        let mut cache: ThumbnailCache<u32> = ThumbnailCache::default();
        let key = ("src".to_owned(), "ep1".to_owned());

        let id1 = cache.alloc_fetch_id();
        assert_eq!(id1, 1);
        cache.pending.insert(
            key.clone(),
            PendingThumbnailFetch {
                cancel: None,
                fetch_id: id1,
                plugin_id: "demo.src".into(),
            },
        );

        // Resetting source entries clears pending and advances fetch_id so a late completion
        // carrying `id1` can never remove or overwrite the replacement `id2`.
        cache.reset_source_entries();
        let id2 = cache.alloc_fetch_id();
        assert_eq!(id2, 2);
        cache.pending.insert(
            key.clone(),
            PendingThumbnailFetch {
                cancel: None,
                fetch_id: id2,
                plugin_id: "demo.src".into(),
            },
        );

        let stale_ticket = ThumbnailFetchKey {
            key: key.clone(),
            fetch_id: id1,
        };
        assert_ne!(
            cache
                .pending
                .get(stale_ticket.thumb_key())
                .map(|p| p.fetch_id),
            Some(stale_ticket.fetch_id())
        );
        assert_eq!(cache.pending.get(&key).map(|p| p.fetch_id), Some(id2));

        // Full `reset()` must also preserve monotonic `next_fetch_id` to prevent ABA reuse.
        cache.reset();
        assert!(cache.pending.is_empty());
        let id3 = cache.alloc_fetch_id();
        assert_eq!(id3, 3);
    }

    #[test]
    fn select_visible_covers_preserves_unexpired_cooldown_across_offscreen_scroll() {
        let mut cache: ThumbnailCache<u32> = ThumbnailCache::default();
        let now = Instant::now();
        let key = ("visit-cover".to_owned(), "row-1".to_owned());
        cache.record_cooldown_for_plugin(key.clone(), Some("demo.src".into()), now);
        assert!(cache.cooldown.contains_key(&key));

        // Scrolling offscreen (`visible = []`) must NOT wipe unexpired quota cooldowns,
        // preventing immediate 429/quota retry storms when scrolling 1px back onscreen.
        let selected = cache.select_visible_covers(Vec::new());
        assert!(selected.is_empty());
        assert!(
            cache.cooldown.contains_key(&key),
            "unexpired cooldown must survive offscreen scroll"
        );
    }
}
