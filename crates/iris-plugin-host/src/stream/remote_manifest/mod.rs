//! Remote HLS playlists are converted to the same validated structured model as
//! guest manifests. Network URLs remain only in authorized resource bindings.
mod hls;
pub(crate) mod hls_parse;
pub(crate) mod live;
use super::{
    manifest,
    remote::{Fetched, RemoteFactory},
};
use crate::ledger::Resource;
use iris_api::v2::{ErrorCode, stream::*};
use iris_base::net::http_client::HttpCancel;
use std::collections::BTreeMap;
use url::Url;

pub(crate) struct Converted {
    pub format: ManifestFormat,
    pub bytes: Vec<u8>,
    pub init_keys: manifest::InitKeyMap,
    pub live: bool,
    pub refresh_after: std::time::Duration,
    _memory: crate::ledger::Reservation,
}
pub(crate) fn convert(
    factory: &RemoteFactory,
    resource: &RemoteResource,
    cancel: &HttpCancel,
) -> Result<Converted, ErrorCode> {
    let fetched = factory.fetch(resource, cancel, manifest::INPUT_LIMIT)?;
    convert_fetched(factory, fetched, cancel)
}

pub(crate) fn convert_fetched(
    factory: &RemoteFactory,
    fetched: Fetched,
    cancel: &HttpCancel,
) -> Result<Converted, ErrorCode> {
    if cancel.is_cancelled() {
        return Err(ErrorCode::Cancelled);
    }
    let _scratch = factory
        .ledger()
        .reserve(factory.owner(), &[(Resource::HostBytes, 32 << 20)])?;
    let mut build = Build {
        factory,
        cancel,
        resources: BTreeMap::new(),
        by_url: BTreeMap::new(),
        cost: 0,
        downloaded: fetched.bytes.len(),
    };
    let text = std::str::from_utf8(&fetched.bytes)
        .map_err(|_| ErrorCode::InvalidArgument)?
        .trim_start_matches('\u{feff}');
    if !text.starts_with("#EXTM3U") {
        return Err(ErrorCode::Unsupported);
    }
    let (document, init_keys) = hls::parse(&fetched, &mut build)?;
    let live = document.live;
    let target = document
        .tracks
        .iter()
        .filter_map(|t| t.segments.iter().map(|s| s.duration_ms.0).max())
        .min()
        .unwrap_or(2000);
    let format = ManifestFormat::VirtualHls;
    let bytes = iris_core::bounded_json::encode(&document, manifest::INPUT_LIMIT)
        .map_err(crate::json_error)?;
    let interval = (target / 2).clamp(250, 5000);
    let retained_bytes = bytes
        .len()
        .saturating_add(init_keys.len().saturating_mul(160)) as u64;
    let memory = factory
        .ledger()
        .reserve(factory.owner(), &[(Resource::HostBytes, retained_bytes)])?;
    Ok(Converted {
        format,
        bytes,
        init_keys,
        live,
        refresh_after: std::time::Duration::from_millis(interval),
        _memory: memory,
    })
}
struct Build<'a> {
    factory: &'a RemoteFactory,
    cancel: &'a HttpCancel,
    resources: BTreeMap<String, ResourceBinding>,
    by_url: BTreeMap<(String, String), String>,
    cost: usize,
    downloaded: usize,
}
impl Build<'_> {
    fn bind(
        &mut self,
        parent: &RemoteResource,
        base: &Url,
        reference: &str,
        kind: ResourceKind,
        extension: ResourceExtension,
    ) -> Result<String, ErrorCode> {
        let resource = self.factory.reference(parent, base, reference)?;
        let key = (format!("{kind:?}:{extension:?}"), resource.url.clone());
        if let Some(id) = self.by_url.get(&key) {
            if self.resources[id].source != (ResourceSource::Remote { request: resource }) {
                return Err(ErrorCode::Denied);
            }
            return Ok(id.clone());
        }
        let cost = 1024
            + resource.url.len() * 2
            + resource
                .headers
                .iter()
                .map(|(k, v)| (k.len() + v.len()) * 2)
                .sum::<usize>();
        self.cost = self
            .cost
            .checked_add(cost)
            .ok_or(ErrorCode::QuotaExceeded)?;
        if self.cost > 16 << 20 || self.resources.len() >= manifest::RESOURCE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        let id = stable_id("r", &format!("{}:{}", key.0, key.1));
        if self.resources.contains_key(&id) {
            return Err(ErrorCode::Internal);
        }
        self.resources.insert(
            id.clone(),
            ResourceBinding {
                id: id.clone(),
                kind,
                extension,
                size: if kind == ResourceKind::Key {
                    Some(iris_api::v2::WireU64(16))
                } else {
                    None
                },
                source: ResourceSource::Remote { request: resource },
            },
        );
        self.by_url.insert(key, id.clone());
        Ok(id)
    }
    fn child(&mut self, parent: &RemoteResource, reference: &str) -> Result<Fetched, ErrorCode> {
        let resource = self.factory.reference(
            parent,
            &Url::parse(&parent.url).map_err(|_| ErrorCode::InvalidArgument)?,
            reference,
        )?;
        let remaining = manifest::INPUT_LIMIT
            .checked_sub(self.downloaded)
            .ok_or(ErrorCode::QuotaExceeded)?;
        let fetched = self.factory.fetch(&resource, self.cancel, remaining)?;
        self.downloaded += fetched.bytes.len();
        Ok(fetched)
    }
}
fn stable_id(prefix: &str, value: &str) -> String {
    let hash = ring::digest::digest(&ring::digest::SHA256, value.as_bytes());
    format!("{prefix}_{}", crate::hex_encode(&hash.as_ref()[..16]))
}

#[cfg(test)]
mod tests;
