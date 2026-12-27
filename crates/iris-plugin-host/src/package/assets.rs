//! Content-addressed immutable package asset cache keyed strictly by
//! `(installation_id, content_digest)`. An old or foreign address NEVER falls
//! back to another plugin's or newer digest's same-named asset.
use super::{Package, validate_path};
use crate::ledger::Ledger;
use std::{
    borrow::Borrow,
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

const MAX_CACHED_PACKAGES: usize = 64;
const MAX_CACHED_ASSET_BYTES: usize = 32 << 20;
const MAX_TOMBSTONES: usize = 1024;

pub(crate) type PackageAssetMap = Arc<BTreeMap<String, Arc<[u8]>>>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct AssetCacheKey {
    installation_id: String,
    content_digest: [u8; 32],
}

struct CachedPackageAssets {
    assets: PackageAssetMap,
    bytes: usize,
}

struct BoundedTombstones<T> {
    set: BTreeSet<T>,
    order: VecDeque<T>,
}

impl<T> Default for BoundedTombstones<T> {
    fn default() -> Self {
        Self {
            set: BTreeSet::new(),
            order: VecDeque::new(),
        }
    }
}

impl<T: Clone + Ord> BoundedTombstones<T> {
    fn contains<Q>(&self, key: &Q) -> bool
    where
        T: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.set.contains(key)
    }

    fn remove<Q>(&mut self, key: &Q)
    where
        T: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        if self.set.remove(key) {
            self.order.retain(|item| item.borrow() != key);
        }
    }

    fn insert(&mut self, key: T) {
        if self.set.contains(&key) {
            self.order.retain(|item| item != &key);
            self.order.push_back(key);
            return;
        }
        while self.set.len() >= MAX_TOMBSTONES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.set.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.set.insert(key);
    }
}

#[derive(Default)]
struct AssetStoreInner {
    entries: BTreeMap<AssetCacheKey, CachedPackageAssets>,
    order: VecDeque<AssetCacheKey>,
    total_bytes: usize,
    epoch_floor: u64,
    invalidation_epochs: BTreeMap<String, u64>,
    epoch_order: VecDeque<String>,
    tombstoned_installations: BoundedTombstones<String>,
    tombstoned_versions: BoundedTombstones<AssetCacheKey>,
}

impl AssetStoreInner {
    fn is_tombstoned(&self, key: &AssetCacheKey) -> bool {
        self.tombstoned_installations
            .contains(key.installation_id.as_str())
            || self.tombstoned_versions.contains(key)
    }

    fn epoch_for(&self, installation_id: &str) -> u64 {
        self.invalidation_epochs
            .get(installation_id)
            .copied()
            .unwrap_or(self.epoch_floor)
    }

    fn bump_invalidation_epoch(&mut self, installation_id: &str) {
        let next = self.epoch_for(installation_id).wrapping_add(1);
        if self.invalidation_epochs.contains_key(installation_id) {
            self.epoch_order.retain(|id| id != installation_id);
        } else {
            while self.invalidation_epochs.len() >= MAX_TOMBSTONES {
                let Some(oldest) = self.epoch_order.pop_front() else {
                    break;
                };
                if let Some(evicted) = self.invalidation_epochs.remove(&oldest) {
                    self.epoch_floor = self.epoch_floor.max(evicted);
                }
            }
        }
        self.epoch_order.push_back(installation_id.to_owned());
        self.invalidation_epochs
            .insert(installation_id.to_owned(), next);
    }

    fn insert_entry(&mut self, key: AssetCacheKey, assets: PackageAssetMap, bytes: usize) {
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
            self.order.retain(|k| k != &key);
        }
        while self.entries.len() >= MAX_CACHED_PACKAGES
            || self.total_bytes.saturating_add(bytes) > MAX_CACHED_ASSET_BYTES
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.order.push_back(key.clone());
        self.entries
            .insert(key, CachedPackageAssets { assets, bytes });
    }
}

#[derive(Clone)]
pub(crate) struct AssetStore {
    objects_dir: Option<PathBuf>,
    inner: Arc<Mutex<AssetStoreInner>>,
}

impl Default for AssetStore {
    fn default() -> Self {
        Self::new(None)
    }
}

impl AssetStore {
    pub(crate) fn new(objects_dir: Option<PathBuf>) -> Self {
        Self {
            objects_dir,
            inner: Arc::new(Mutex::new(AssetStoreInner::default())),
        }
    }

    pub(crate) fn insert(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
        assets: PackageAssetMap,
    ) {
        if !crate::crypto::valid_identity(installation_id) {
            return;
        }
        let bytes = assets
            .iter()
            .map(|(k, v)| k.len().saturating_add(v.len()))
            .sum::<usize>();
        let key = AssetCacheKey {
            installation_id: installation_id.to_owned(),
            content_digest,
        };
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.tombstoned_installations.remove(installation_id);
        inner.tombstoned_versions.remove(&key);
        if bytes <= MAX_CACHED_ASSET_BYTES {
            inner.insert_entry(key, assets, bytes);
        }
    }

    pub(crate) fn allow_version(&self, installation_id: &str, content_digest: [u8; 32]) {
        if !crate::crypto::valid_identity(installation_id) {
            return;
        }
        let key = AssetCacheKey {
            installation_id: installation_id.to_owned(),
            content_digest,
        };
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.tombstoned_installations.remove(installation_id);
        inner.tombstoned_versions.remove(&key);
    }

    pub(crate) fn invalidate_installation(&self, installation_id: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.bump_invalidation_epoch(installation_id);
        inner
            .tombstoned_installations
            .insert(installation_id.to_owned());
        let to_remove: Vec<AssetCacheKey> = inner
            .entries
            .keys()
            .filter(|k| k.installation_id == installation_id)
            .cloned()
            .collect();
        for key in to_remove {
            if let Some(removed) = inner.entries.remove(&key) {
                inner.total_bytes = inner.total_bytes.saturating_sub(removed.bytes);
            }
            inner.order.retain(|k| k != &key);
        }
    }

    pub(crate) fn invalidate_version(&self, installation_id: &str, content_digest: [u8; 32]) {
        let key = AssetCacheKey {
            installation_id: installation_id.to_owned(),
            content_digest,
        };
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.bump_invalidation_epoch(installation_id);
        inner.tombstoned_versions.insert(key.clone());
        if let Some(removed) = inner.entries.remove(&key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(removed.bytes);
            inner.order.retain(|k| k != &key);
        }
    }

    /// Loads an immutable package asset strictly addressed by
    /// `(installation_id, content_digest, normalized_path)`.
    /// Never falls back to another installation or another digest, rejects
    /// tombstoned/invalidated versions, and charges right-sized transient ZIP
    /// decode directly to `installation_id` in `ledger`.
    pub(crate) fn load(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
        normalized_path: &str,
        ledger: &Ledger,
        is_active: impl Fn() -> bool,
    ) -> Option<Arc<[u8]>> {
        if !crate::crypto::valid_identity(installation_id) {
            return None;
        }
        let path = normalize_asset_path(normalized_path)?;
        if !is_active() {
            return None;
        }
        let key = AssetCacheKey {
            installation_id: installation_id.to_owned(),
            content_digest,
        };
        let observed_epoch = {
            let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.is_tombstoned(&key) {
                return None;
            }
            if let Some(entry) = inner.entries.get(&key) {
                return entry.assets.get(path).cloned();
            }
            inner.epoch_for(installation_id)
        };
        let objects_dir = self.objects_dir.as_ref()?;
        let object_name = format!(
            "{}-{}.irisplugin",
            installation_id,
            crate::hex_encode(&content_digest)
        );
        let object_path = objects_dir.join(object_name);
        let assets =
            Package::extract_verified_assets(&object_path, content_digest, installation_id, ledger)
                .ok()?;
        let found = assets.get(path).cloned();
        if !is_active() {
            return None;
        }
        let cached_bytes = assets
            .iter()
            .map(|(k, v)| k.len().saturating_add(v.len()))
            .sum::<usize>();
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.epoch_for(installation_id) != observed_epoch || inner.is_tombstoned(&key) {
            return None;
        }
        if cached_bytes <= MAX_CACHED_ASSET_BYTES {
            inner.insert_entry(key, assets, cached_bytes);
        }
        found
    }

    #[cfg(test)]
    pub(crate) fn is_cached(&self, installation_id: &str, content_digest: [u8; 32]) -> bool {
        let key = AssetCacheKey {
            installation_id: installation_id.to_owned(),
            content_digest,
        };
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .contains_key(&key)
    }
}

pub(crate) fn normalize_asset_path(raw: &str) -> Option<&str> {
    if !raw.starts_with("assets/") || raw.ends_with('/') {
        return None;
    }
    validate_path(raw).ok()?;
    Some(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::Resource;
    use crate::package::Provenance;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn build_asset_archive(id: &str, svg: &str) -> (Vec<u8>, [u8; 32]) {
        let manifest = serde_json::json!({
            "id": id,
            "name": "Asset Fixture",
            "version": "1.0.0",
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": null,
            "permissions": [],
            "workbench": {
                "view": "assets/view.json",
                "icons": { "icon": "assets/icon.svg" }
            }
        });
        let view = serde_json::to_vec(&iris_api::WorkbenchViewDoc::new(
            iris_api::ViewNode::Viewport { id: "stage".into() },
        ))
        .unwrap();
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in [
            ("plugin.json", serde_json::to_vec(&manifest).unwrap()),
            ("assets/view.json", view),
            ("assets/icon.svg", svg.as_bytes().to_vec()),
        ] {
            writer
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(&data).unwrap();
        }
        let bytes = writer.finish().unwrap().into_inner();
        let pkg = Package::from_zip(&bytes, Provenance::User).unwrap();
        (bytes, pkg.digest)
    }

    #[test]
    fn asset_store_enforces_tombstones_concurrent_invalidation_and_host_bytes_budget() {
        let root = std::env::temp_dir().join(format!(
            "iris-asset-store-test-{}",
            crate::instance::next_id().unwrap()
        ));
        let objects = root.join("objects");
        std::fs::create_dir_all(&objects).unwrap();

        let (bytes, digest) = build_asset_archive(
            "vendor.asset_gate",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg>"#,
        );
        let inst_id = "0123456789abcdef0123456789abcdef";
        let obj_path = objects.join(format!(
            "{inst_id}-{}.irisplugin",
            crate::hex_encode(&digest)
        ));
        std::fs::write(&obj_path, &bytes).unwrap();

        let store = AssetStore::new(Some(objects));
        let ledger = Ledger::default();

        // 1. Exhausted Ledger HostBytes rejects transient ZIP decode before opening archive.
        let _drain = ledger
            .reserve(inst_id, &[(Resource::HostBytes, 128 << 20)])
            .unwrap();
        assert!(
            store
                .load(inst_id, digest, "assets/icon.svg", &ledger, || true)
                .is_none(),
            "exhausted HostBytes budget must fail closed on asset decode"
        );
        assert!(!store.is_cached(inst_id, digest));
        drop(_drain);

        // 2. Concurrent invalidation during load (between pre-check and insert) rejects caching.
        let calls = AtomicUsize::new(0);
        let res = store.load(inst_id, digest, "assets/icon.svg", &ledger, || {
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                store.invalidate_version(inst_id, digest);
            }
            true
        });
        assert!(
            res.is_none(),
            "invalidation racing with ZIP decode must reject cache insertion"
        );
        assert!(!store.is_cached(inst_id, digest));

        // 3. Tombstoned version refuses disk resurrection even if object file remains on disk.
        assert!(
            store
                .load(inst_id, digest, "assets/icon.svg", &ledger, || true)
                .is_none(),
            "tombstoned version must not resurrect from disk"
        );
        assert!(!store.is_cached(inst_id, digest));

        // 4. Re-allowing version permits loading and caching, then installation tombstone blocks it.
        store.allow_version(inst_id, digest);
        let loaded = store
            .load(inst_id, digest, "assets/icon.svg", &ledger, || true)
            .expect("re-allowed active asset must load");
        assert!(std::str::from_utf8(&loaded).unwrap().contains("<rect"));
        assert!(store.is_cached(inst_id, digest));
        assert_eq!(
            ledger.used(None, Resource::HostBytes),
            0,
            "transient ZIP decode reservation must be released after load"
        );

        store.invalidate_installation(inst_id);
        assert!(!store.is_cached(inst_id, digest));
        assert!(
            store
                .load(inst_id, digest, "assets/icon.svg", &ledger, || true)
                .is_none(),
            "tombstoned installation must never reload from disk"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn asset_store_evicts_tombstones_fifo_and_isolates_cross_plugin_invalidation() {
        let root = std::env::temp_dir().join(format!(
            "iris-asset-fifo-test-{}",
            crate::instance::next_id().unwrap()
        ));
        let objects = root.join("objects");
        std::fs::create_dir_all(&objects).unwrap();

        let (bytes_a, digest_a) = build_asset_archive(
            "vendor.asset_a",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><circle cx="8" cy="8" r="4"/></svg>"#,
        );
        let inst_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let inst_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        std::fs::write(
            objects.join(format!(
                "{inst_a}-{}.irisplugin",
                crate::hex_encode(&digest_a)
            )),
            &bytes_a,
        )
        .unwrap();

        let store = AssetStore::new(Some(objects));
        let ledger = Ledger::default();

        // 1. Cross-plugin concurrent invalidation: plugin B invalidating while plugin A is
        //    decoding from disk must NOT abort plugin A's load or cache insertion!
        let calls = AtomicUsize::new(0);
        let loaded_a = store
            .load(inst_a, digest_a, "assets/icon.svg", &ledger, || {
                if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                    store.invalidate_installation(inst_b);
                    store.invalidate_version(inst_b, [0xBB; 32]);
                }
                true
            })
            .expect("plugin B invalidation must not abort plugin A load");
        assert!(std::str::from_utf8(&loaded_a).unwrap().contains("<circle"));
        assert!(store.is_cached(inst_a, digest_a));

        // 2. FIFO tombstone eviction: exceeding `MAX_TOMBSTONES` (1,024) evicts ONLY the
        //    oldest tombstones instead of `.clear()` wiping all 1,024 tombstones at once!
        let store_fifo = AssetStore::new(None);
        let make_inst = |i: usize| format!("{i:032x}");
        let total = MAX_TOMBSTONES + 8;
        for i in 0..total {
            store_fifo.invalidate_installation(&make_inst(i));
            let mut dig = [0u8; 32];
            dig[..8].copy_from_slice(&(i as u64).to_le_bytes());
            store_fifo.invalidate_version(inst_a, dig);
        }
        {
            let inner = store_fifo
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            assert_eq!(inner.tombstoned_installations.set.len(), MAX_TOMBSTONES);
            assert_eq!(inner.tombstoned_versions.set.len(), MAX_TOMBSTONES);
            for evicted_idx in 0..8 {
                assert!(
                    !inner
                        .tombstoned_installations
                        .contains(make_inst(evicted_idx).as_str())
                );
                let mut dig = [0u8; 32];
                dig[..8].copy_from_slice(&(evicted_idx as u64).to_le_bytes());
                assert!(!inner.tombstoned_versions.contains(&AssetCacheKey {
                    installation_id: inst_a.to_owned(),
                    content_digest: dig,
                }));
            }
            for retained_idx in 8..total {
                assert!(
                    inner
                        .tombstoned_installations
                        .contains(make_inst(retained_idx).as_str())
                );
                let mut dig = [0u8; 32];
                dig[..8].copy_from_slice(&(retained_idx as u64).to_le_bytes());
                assert!(inner.tombstoned_versions.contains(&AssetCacheKey {
                    installation_id: inst_a.to_owned(),
                    content_digest: dig,
                }));
            }
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
