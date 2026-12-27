use super::{RemoteFactory, identity_encoding};
use crate::{
    ledger::{Reservation, Resource},
    network::{
        Origin, TransportKind, normalize_url,
        raw::{self, RawState},
    },
};
use iris_api::v2::{ErrorCode, stream::RemoteResource};
use iris_base::net::http_client::HttpCancel;
use std::time::{Duration, Instant};
use url::Url;
pub(crate) struct Fetched {
    pub resource: RemoteResource,
    pub bytes: Vec<u8>,
    _memory: Reservation,
}
impl Fetched {
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        let Self { bytes, _memory, .. } = self;
        drop(_memory);
        bytes
    }
}
pub(crate) struct FetchedBytes {
    pub bytes: Vec<u8>,
    _memory: Reservation,
}
impl FetchedBytes {
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        let Self { bytes, _memory } = self;
        drop(_memory);
        bytes
    }
}
pub(crate) struct Thumbnail {
    data: FetchedBytes,
}
impl Thumbnail {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.data.bytes
    }
}
impl RemoteFactory {
    /// Background host image fetch. The same Origin/DNS/redirect/credential
    /// policy as playback is enforced; the caller must separately bound decode.
    pub(crate) fn fetch_thumbnail(
        &self,
        resource: &RemoteResource,
        cancel: &HttpCancel,
    ) -> Result<Thumbnail, ErrorCode> {
        self.fetch_bytes(resource, cancel, 4 << 20)
            .map(|data| Thumbnail { data })
    }
    pub(crate) fn reference(
        &self,
        parent: &RemoteResource,
        base: &Url,
        reference: &str,
    ) -> Result<RemoteResource, ErrorCode> {
        if reference.is_empty()
            || reference.len() > 4096
            || reference.chars().any(|c| c.is_control() || c == '\\')
        {
            log::warn!("remote document invalid argument: reason=invalid_reference_string");
            return Err(ErrorCode::InvalidArgument);
        }
        let target = base.join(reference).map_err(|_| {
            log::warn!("remote document invalid argument: reason=invalid_reference_join");
            ErrorCode::InvalidArgument
        })?;
        let target = normalize_url(target.as_str(), TransportKind::Http)?;
        let same =
            Origin::of(&normalize_url(&parent.url, TransportKind::Http)?)? == Origin::of(&target)?;
        let resource = RemoteResource {
            url: target.to_string(),
            headers: parent
                .headers
                .iter()
                .filter(|(k, _)| {
                    same || ["accept", "user-agent"]
                        .iter()
                        .any(|s| k.eq_ignore_ascii_case(s))
                })
                .cloned()
                .collect(),
            origin_grant: if same { parent.origin_grant } else { None },
        };
        let grant =
            self.grant
                .request(&resource.url, TransportKind::Http, resource.origin_grant)?;
        grant.check_credentials(&target, &resource.headers)?;
        Ok(resource)
    }
    fn fetch_raw(
        &self,
        resource: &RemoteResource,
        cancel: &HttpCancel,
        limit: usize,
    ) -> Result<(Url, Vec<u8>, Reservation), ErrorCode> {
        if limit == 0 || limit > 16 << 20 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let mut memory = self.ledger.reserve(
            self.owner(),
            &[(Resource::HostBytes, (limit * 2 + 65536) as u64)],
        )?;
        let reader = self.reader(resource, None)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut response =
            reader
                .target
                .open_range("GET", None, false, 2 << 20, cancel, deadline)?;
        let RawState::Response(raw) = &response.state else {
            return Err(ErrorCode::Internal);
        };
        if raw.status != 200 {
            return Err(if matches!(raw.status, 401 | 403) {
                ErrorCode::AuthFailed
            } else {
                ErrorCode::IoError
            });
        }
        identity_encoding(&raw.headers)?;
        if raw::content_length(&raw.headers)?.is_some_and(|n| n > limit as u64) {
            return Err(ErrorCode::QuotaExceeded);
        }
        let final_url = raw.url.clone();
        let mut bytes = Vec::new();
        let mut chunk = [0; 16384];
        loop {
            let n = response.state.read(&mut chunk, deadline)?;
            if n == 0 {
                break;
            }
            if bytes.len() + n > limit {
                return Err(ErrorCode::QuotaExceeded);
            }
            bytes.extend_from_slice(&chunk[..n]);
        }
        bytes.shrink_to_fit();
        memory.replace(&[(Resource::HostBytes, (bytes.len() + 256) as u64)])?;
        Ok((final_url, bytes, memory))
    }
    /// Fetches a bounded standalone resource (subtitles, thumbnails) following
    /// request-scoped cross-origin redirects without minting a new `NetworkGrant`
    /// base resource for child references.
    pub(crate) fn fetch_bytes(
        &self,
        resource: &RemoteResource,
        cancel: &HttpCancel,
        limit: usize,
    ) -> Result<FetchedBytes, ErrorCode> {
        let (_, bytes, memory) = self.fetch_raw(resource, cancel, limit)?;
        Ok(FetchedBytes {
            bytes,
            _memory: memory,
        })
    }
    pub(crate) fn probed_document(
        &self,
        resource: &RemoteResource,
        final_url: &Url,
        bytes: Vec<u8>,
    ) -> Result<Fetched, ErrorCode> {
        let memory = self.ledger.reserve(
            self.owner(),
            &[(Resource::HostBytes, bytes.capacity() as u64)],
        )?;
        self.document(resource, final_url, bytes, memory)
    }
    pub(crate) fn fetch(
        &self,
        resource: &RemoteResource,
        cancel: &HttpCancel,
        limit: usize,
    ) -> Result<Fetched, ErrorCode> {
        let (final_url, bytes, memory) = self.fetch_raw(resource, cancel, limit)?;
        self.document(resource, &final_url, bytes, memory)
    }
    fn document(
        &self,
        resource: &RemoteResource,
        final_url: &Url,
        bytes: Vec<u8>,
        memory: Reservation,
    ) -> Result<Fetched, ErrorCode> {
        let final_resource = self.reference(resource, final_url, final_url.as_str())?;
        Ok(Fetched {
            resource: final_resource,
            bytes,
            _memory: memory,
        })
    }
}
