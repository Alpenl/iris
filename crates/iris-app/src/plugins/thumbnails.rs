//! Bounded remote plugin thumbnail cache and quota-cooldown scheduler
//! owned alongside [`super::PluginController`], shared between `SourcePage`
//! entries and `Widget::ListItem` thumbnails.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::channel::oneshot::Canceled;
use iris_api::RemoteResource;
use iris_api::v2::{Capability, ErrorCode, Generation, Id};
use iris_base::net::http_client::HttpCancel;
use iris_core::media_uri::MediaUri;
use iris_plugin_host::{
    BackgroundResult, Binding, PluginStatus, RetainedThumbnail, ThumbnailReceiver,
};

use super::PluginController;

pub const MAX_REMOTE_THUMB_CONCURRENT: usize = 3;
pub const QUOTA_RETRY_COOLDOWN: Duration = Duration::from_secs(2);
const MAX_CACHED_REMOTE_THUMBS: usize = 96;

pub type ThumbKey = (String, String);

/// In-flight background thumbnail fetch handle returned by [`ThumbnailCache::begin_fetch`]
/// and [`ThumbnailCache::begin_widget_fetch`].
pub struct StartedThumbnailFetch<T> {
    pub plugin_id: String,
    pub view: Id,
    pub binding: Arc<Binding>,
    pub generation: Generation,
    pub key: ThumbKey,
    pub rx: ThumbnailReceiver<T>,
}

struct CachedThumbnail<T> {
    binding: Arc<Binding>,
    retained: RetainedThumbnail<T>,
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

fn widget_thumb_key(plugin_id: &str, installation_id: &str, resource: &RemoteResource) -> ThumbKey {
    let scope = format!("{}{installation_id}", widget_key_prefix(plugin_id));
    let grant = resource.origin_grant.map_or(0, |id| id.0);
    let hdr_hash = hash_headers(&resource.headers);
    let item = format!("{hdr_hash:016x}:{grant}:{}", resource.url);
    (scope, item)
}

/// Generic LRU cache + concurrency/cooldown tracker for decoded remote plugin thumbnails.
pub struct ThumbnailCache<T> {
    cache: BTreeMap<ThumbKey, CachedThumbnail<T>>,
    order: VecDeque<ThumbKey>,
    pending: BTreeSet<ThumbKey>,
    cooldown: BTreeMap<ThumbKey, Instant>,
    source_cancel: HttpCancel,
    widget_cancel: HttpCancel,
}

impl<T> Default for ThumbnailCache<T> {
    fn default() -> Self {
        Self {
            cache: BTreeMap::new(),
            order: VecDeque::new(),
            pending: BTreeSet::new(),
            cooldown: BTreeMap::new(),
            source_cancel: HttpCancel::default(),
            widget_cancel: HttpCancel::default(),
        }
    }
}

impl<T> Drop for ThumbnailCache<T> {
    fn drop(&mut self) {
        self.source_cancel.cancel();
        self.widget_cancel.cancel();
    }
}

impl<T> ThumbnailCache<T> {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Cancels and drops only `SourcePage` thumbnails while retaining live widget thumbnails.
    pub fn reset_source_entries(&mut self) {
        self.source_cancel.cancel();
        self.source_cancel = HttpCancel::default();
        self.cache.retain(|k, _| is_widget_key(k));
        self.order.retain(is_widget_key);
        self.pending.retain(is_widget_key);
        self.cooldown.retain(|k, _| is_widget_key(k));
    }

    /// Drops cached entries whose owning plugin `Binding` is no longer live, releasing
    /// their `Ledger` `HostBytes` leases immediately.
    pub fn prune_dead(&mut self) {
        let mut removed = false;
        self.cache.retain(|_, entry| {
            let live = entry.binding.is_live();
            if !live {
                removed = true;
            }
            live
        });
        if removed {
            self.order.retain(|k| self.cache.contains_key(k));
        }
    }

    /// Evicts all cached, pending, and cooled-down thumbnail entries for `plugin_id`.
    pub fn evict_plugin(&mut self, plugin_id: &str) {
        let prefix = widget_key_prefix(plugin_id);
        self.cache.retain(|k, entry| {
            entry.binding.installed.plugin_id != plugin_id && !k.0.starts_with(&prefix)
        });
        self.order.retain(|k| self.cache.contains_key(k));
        self.pending.retain(|k| !k.0.starts_with(&prefix));
        self.cooldown.retain(|k, _| !k.0.starts_with(&prefix));
    }

    pub fn can_start(&self, key: &ThumbKey, now: Instant) -> bool {
        self.pending.len() < MAX_REMOTE_THUMB_CONCURRENT
            && !self.pending.contains(key)
            && self.cooldown.get(key).is_none_or(|&until| now >= until)
    }

    pub fn record_cooldown(&mut self, key: ThumbKey, now: Instant) {
        if self.cooldown.len() >= 128 {
            self.cooldown.retain(|_, &mut until| now < until);
            if self.cooldown.len() >= 128
                && let Some(first) = self.cooldown.keys().next().cloned()
            {
                self.cooldown.remove(&first);
            }
        }
        self.cooldown.insert(key, now + QUOTA_RETRY_COOLDOWN);
    }

    fn live_widget_binding(ctrl: &PluginController, plugin_id: &str) -> Option<Arc<Binding>> {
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
            .cloned()
    }

    fn insert_lru(&mut self, key: ThumbKey, binding: Arc<Binding>, retained: RetainedThumbnail<T>) {
        while self.cache.len() >= MAX_CACHED_REMOTE_THUMBS
            && let Some(oldest) = self.order.pop_front()
        {
            self.cache.remove(&oldest);
        }
        self.order.retain(|k| k != &key);
        self.order.push_back(key.clone());
        self.cache
            .insert(key, CachedThumbnail { binding, retained });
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
        let key = (source_id.clone(), entry_id.clone());
        self.cache
            .get(&key)
            .filter(|e| e.binding.is_live() && Arc::ptr_eq(&e.binding, binding))
            .and_then(|e| e.retained.image.as_ref())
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
        if ctrl
            .active_browse_view()
            .is_none_or(|(owner, _)| owner != plugin_id)
        {
            return false;
        }
        let key = (source_id.clone(), entry_id.clone());
        if self.cache.contains_key(&key) || !self.can_start(&key, now) {
            return false;
        }
        ctrl.pages()
            .iter()
            .filter(|p| p.page.source_id == *source_id)
            .flat_map(|p| &p.page.entries)
            .any(|e| e.id == *entry_id && e.thumbnail.is_some())
    }

    pub fn begin_fetch(
        &mut self,
        ctrl: &PluginController,
        uri: &MediaUri,
        now: Instant,
        decode: impl FnOnce(&[u8]) -> Option<T> + Send + 'static,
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
        let binding = ctrl.page_binding()?.clone();
        if !binding.is_live() || binding.installed.plugin_id != *plugin_id {
            return None;
        }
        let key = (source_id.clone(), entry_id.clone());
        if self.cache.contains_key(&key) || !self.can_start(&key, now) {
            return None;
        }
        let (owner, view) = ctrl.active_browse_view()?.clone();
        if owner != *plugin_id {
            return None;
        }
        let resource = ctrl
            .pages()
            .iter()
            .filter(|p| p.page.source_id == *source_id)
            .flat_map(|p| &p.page.entries)
            .find(|e| e.id == *entry_id)
            .and_then(|e| e.thumbnail.clone())?;
        let (generation, rx) = match ctrl.window().spawn_thumbnail_fetch(
            plugin_id,
            binding.clone(),
            resource,
            &self.source_cancel,
            decode,
        ) {
            Ok(Some(started)) => started,
            Ok(None) => return None,
            Err(ErrorCode::QuotaExceeded | ErrorCode::Backpressure) => {
                self.record_cooldown(key, now);
                return None;
            }
            Err(_) => return None,
        };
        self.pending.insert(key.clone());
        Some(StartedThumbnailFetch {
            plugin_id: owner,
            view,
            binding,
            generation,
            key,
            rx,
        })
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
        key: ThumbKey,
        outcome: Result<Result<BackgroundResult<RetainedThumbnail<T>>, ErrorCode>, Canceled>,
        now: Instant,
    ) -> bool {
        self.pending.remove(&key);
        self.prune_dead();
        let view_live = ctrl
            .active_browse_view()
            .is_some_and(|(cur_owner, cur_view)| cur_owner == plugin_id && *cur_view == view);
        if !binding.is_live() || !view_live || ctrl.generation().context != generation.context {
            return false;
        }
        match outcome {
            Ok(Ok(result)) => {
                self.cooldown.remove(&key);
                let retained = result.value;
                let changed = retained.image.is_some();
                self.insert_lru(key, binding.clone(), retained);
                changed
            }
            Ok(Err(ErrorCode::QuotaExceeded | ErrorCode::Backpressure)) => {
                self.record_cooldown(key, now);
                false
            }
            Ok(Err(_)) | Err(_) => false,
        }
    }

    /// Side-effect-free lookup of a cached `Widget::ListItem` thumbnail for a live plugin.
    pub fn cached_widget(
        &self,
        ctrl: &PluginController,
        plugin_id: &str,
        resource: &RemoteResource,
    ) -> Option<&T> {
        let binding = Self::live_widget_binding(ctrl, plugin_id)?;
        let key = widget_thumb_key(plugin_id, &binding.installed.installation_id, resource);
        self.cache
            .get(&key)
            .filter(|e| e.binding.is_live() && Arc::ptr_eq(&e.binding, &binding))
            .and_then(|e| e.retained.image.as_ref())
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
        let key = widget_thumb_key(plugin_id, &binding.installed.installation_id, resource);
        !self.cache.contains_key(&key) && self.can_start(&key, now)
    }

    /// Starts a bounded background fetch for a `Widget::ListItem` thumbnail under the
    /// plugin's own `NetworkGrant` and shared concurrency/cooldown/LRU limits.
    pub fn begin_widget_fetch(
        &mut self,
        ctrl: &PluginController,
        plugin_id: &str,
        resource: RemoteResource,
        now: Instant,
        decode: impl FnOnce(&[u8]) -> Option<T> + Send + 'static,
    ) -> Option<StartedThumbnailFetch<T>>
    where
        T: Send + 'static,
    {
        self.prune_dead();
        let binding = Self::live_widget_binding(ctrl, plugin_id)?;
        let key = widget_thumb_key(plugin_id, &binding.installed.installation_id, &resource);
        if self.cache.contains_key(&key) || !self.can_start(&key, now) {
            return None;
        }
        let (generation, rx) = match ctrl.window().spawn_widget_thumbnail_fetch(
            plugin_id,
            binding.clone(),
            resource,
            &self.widget_cancel,
            decode,
        ) {
            Ok(Some(started)) => started,
            Ok(None) => return None,
            Err(ErrorCode::QuotaExceeded | ErrorCode::Backpressure) => {
                self.record_cooldown(key, now);
                return None;
            }
            Err(_) => return None,
        };
        self.pending.insert(key.clone());
        Some(StartedThumbnailFetch {
            plugin_id: plugin_id.to_owned(),
            view: Id(0),
            binding,
            generation,
            key,
            rx,
        })
    }

    /// Completes a background `Widget::ListItem` thumbnail fetch, returning `true` if UI should repaint.
    #[allow(clippy::type_complexity)]
    pub fn finish_widget_fetch(
        &mut self,
        ctrl: &PluginController,
        binding: &Arc<Binding>,
        generation: Generation,
        key: ThumbKey,
        outcome: Result<Result<BackgroundResult<RetainedThumbnail<T>>, ErrorCode>, Canceled>,
        now: Instant,
    ) -> bool {
        self.pending.remove(&key);
        self.prune_dead();
        if !binding.is_live() || ctrl.generation().context != generation.context {
            return false;
        }
        match outcome {
            Ok(Ok(result)) => {
                self.cooldown.remove(&key);
                let retained = result.value;
                let changed = retained.image.is_some();
                self.insert_lru(key, binding.clone(), retained);
                changed
            }
            Ok(Err(ErrorCode::QuotaExceeded | ErrorCode::Backpressure)) => {
                self.record_cooldown(key, now);
                false
            }
            Ok(Err(_)) | Err(_) => false,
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

        cache.pending.insert(src_key.clone());
        cache.pending.insert(w_key.clone());
        cache.pending.insert(w_key_other.clone());
        assert!(!cache.can_start(&("nas".into(), "video-2".into()), now));

        cache.record_cooldown(src_key.clone(), now);
        cache.record_cooldown(w_key.clone(), now);

        // Resetting source entries clears only source pending/cooldown while preserving widget keys.
        cache.reset_source_entries();
        assert!(!cache.pending.contains(&src_key));
        assert!(!cache.cooldown.contains_key(&src_key));
        assert!(cache.pending.contains(&w_key));
        assert!(cache.cooldown.contains_key(&w_key));
        assert!(cache.pending.contains(&w_key_other));

        // Evicting plugin demo.a clears only demo.a widget keys, preserving demo.b.
        cache.evict_plugin("demo.a");
        assert!(!cache.pending.contains(&w_key));
        assert!(!cache.cooldown.contains_key(&w_key));
        assert!(cache.pending.contains(&w_key_other));
    }
}
