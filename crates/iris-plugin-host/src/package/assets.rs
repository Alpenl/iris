//! Content-addressed immutable package asset cache keyed strictly by
//! `(installation_id, content_digest)`. An old or foreign address NEVER falls
//! back to another plugin's or newer digest's same-named asset.
use super::{PACKAGE_LIMIT, Package, Provenance, read_bounded, validate_path};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
};

const MAX_CACHED_PACKAGES: usize = 64;
const MAX_CACHED_ASSET_BYTES: usize = 32 << 20;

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

#[derive(Default)]
struct AssetStoreInner {
    entries: BTreeMap<AssetCacheKey, CachedPackageAssets>,
    order: VecDeque<AssetCacheKey>,
    total_bytes: usize,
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
        if bytes > MAX_CACHED_ASSET_BYTES {
            return;
        }
        let key = AssetCacheKey {
            installation_id: installation_id.to_owned(),
            content_digest,
        };
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = inner.entries.remove(&key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(prev.bytes);
            inner.order.retain(|k| k != &key);
        }
        while inner.entries.len() >= MAX_CACHED_PACKAGES
            || inner.total_bytes.saturating_add(bytes) > MAX_CACHED_ASSET_BYTES
        {
            let Some(oldest) = inner.order.pop_front() else {
                break;
            };
            if let Some(removed) = inner.entries.remove(&oldest) {
                inner.total_bytes = inner.total_bytes.saturating_sub(removed.bytes);
            }
        }
        inner.total_bytes = inner.total_bytes.saturating_add(bytes);
        inner.order.push_back(key.clone());
        inner
            .entries
            .insert(key, CachedPackageAssets { assets, bytes });
    }

    pub(crate) fn invalidate_installation(&self, installation_id: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(removed) = inner.entries.remove(&key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(removed.bytes);
            inner.order.retain(|k| k != &key);
        }
    }

    /// Loads an immutable package asset strictly addressed by
    /// `(installation_id, content_digest, normalized_path)`.
    /// Never falls back to another installation or another digest.
    pub(crate) fn load(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
        normalized_path: &str,
    ) -> Option<Arc<[u8]>> {
        if !crate::crypto::valid_identity(installation_id) {
            return None;
        }
        let path = normalize_asset_path(normalized_path)?;
        let key = AssetCacheKey {
            installation_id: installation_id.to_owned(),
            content_digest,
        };
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = inner.entries.get(&key) {
                return entry.assets.get(path).cloned();
            }
        }
        let objects_dir = self.objects_dir.as_ref()?;
        let object_name = format!(
            "{}-{}.irisplugin",
            installation_id,
            hex_digest(&content_digest)
        );
        let object_path = objects_dir.join(object_name);
        let file =
            iris_core::fs_util::retry_sharing_violation(|| std::fs::File::open(&object_path))
                .ok()?;
        let bytes = read_bounded(file, PACKAGE_LIMIT).ok()?;
        let files = Package::extract_zip_files(&bytes).ok()?;
        let computed = Package::content_digest(&files).ok()?;
        if computed != content_digest {
            return None;
        }
        // Validate package integrity before exposing its assets.
        let pkg = Package::from_files(files, Provenance::AssetLookup(content_digest)).ok()?;
        if pkg.digest != content_digest {
            return None;
        }
        let assets = pkg.assets();
        let found = assets.get(path).cloned();
        self.insert(installation_id, content_digest, assets);
        found
    }
}

pub(crate) fn normalize_asset_path(raw: &str) -> Option<&str> {
    if !raw.starts_with("assets/") || raw.ends_with('/') {
        return None;
    }
    validate_path(raw).ok()?;
    Some(raw)
}

fn hex_digest(digest: &[u8; 32]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}
