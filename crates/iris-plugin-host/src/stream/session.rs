//! Atomic manifest generations and reusable, unguessable session capabilities.
use super::{
    guest::StreamStore,
    manifest::{self, Profile},
    range::Range,
    reader::{MemoryReader, Reader},
    remote::RemoteFactory,
};
use crate::{
    instance::{Blob, next_id},
    ledger::{Activity, ActivityLease, Reservation, Resource},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use iris_api::v2::{ErrorCode, Generation, Id, stream::*};
use iris_base::net::http_client::HttpCancel;
use iris_core::player::LoudnessScan;
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

#[derive(Clone, PartialEq, Eq)]
enum Definition {
    Bound(ResourceBinding),
    Document(Profile),
    Direct,
    Attachment,
}
struct Entry {
    token: String,
    extension: String,
    definition: Definition,
    reader: Arc<dyn Reader>,
    probed: AtomicBool,
    cancel: HttpCancel,
    _memory: Reservation,
}
struct Snapshot {
    revision: Id,
    profile: Option<Profile>,
    resources: BTreeMap<String, Arc<Entry>>,
    tokens: BTreeMap<String, Arc<Entry>>,
}
impl Snapshot {
    fn build(
        revision: Id,
        profile: Option<Profile>,
        resources: BTreeMap<String, Arc<Entry>>,
    ) -> Result<Arc<Self>, ErrorCode> {
        if resources.len() > manifest::RESOURCE_LIMIT || !resources.contains_key(manifest::ROOT) {
            return Err(ErrorCode::QuotaExceeded);
        }
        let tokens: BTreeMap<_, _> = resources
            .values()
            .map(|e| (format!("{}.{}", e.token, e.extension), e.clone()))
            .collect();
        if tokens.len() != resources.len() {
            return Err(ErrorCode::Internal);
        }
        Ok(Arc::new(Self {
            revision,
            profile,
            resources,
            tokens,
        }))
    }

    fn cancel_retired(&self, current: &Self) {
        for (key, entry) in &self.tokens {
            if !current.tokens.contains_key(key) {
                entry.cancel.cancel();
            }
        }
    }
}
pub(crate) struct Prepared {
    stamp: Id,
    expected: Id,
    snapshot: Arc<Snapshot>,
}

const PROBE_BUDGET: u64 = 64 << 20;
const PROBE_RANGE: u64 = 256 << 10;

/// Short-lived alias for the selected entry. Closing the analysis cancels
/// only its HTTP reads, including ranges already queued by the demuxer.
struct AudioProbe {
    key: String,
    entry: Arc<Entry>,
    cancel: HttpCancel,
    remaining: AtomicU64,
    max_range: u64,
}

pub(crate) struct Access {
    pub reader: Arc<dyn Reader>,
    pub cancel: HttpCancel,
    pub profile: Option<Profile>,
    entry: Arc<Entry>,
    probe: Option<Arc<AudioProbe>>,
    _activity: ActivityLease,
}
impl Access {
    /// An open-ended range must not stream the rest of a large video on
    /// each seek. Limit the response *before* requesting bytes upstream.
    /// Charging a minimum of one probe window also bounds the request count.
    pub(super) fn bound_probe_range(&self, range: &mut Range) -> Result<(), ErrorCode> {
        let Some(probe) = &self.probe else {
            return Ok(());
        };
        let len = range.len.as_mut().ok_or(ErrorCode::RangeInvalid)?;
        if range.partial {
            *len = (*len).min(probe.max_range);
        }
        let charge = (*len).max(PROBE_RANGE);
        if *len > probe.max_range
            || probe
                .remaining
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    n.checked_sub(charge)
                })
                .is_err()
        {
            probe.cancel.cancel();
            return Err(ErrorCode::Cancelled);
        }
        Ok(())
    }

    pub(super) fn is_unsized_remote_segment(&self) -> bool {
        matches!(
            self.entry.definition,
            Definition::Bound(ResourceBinding {
                kind: ResourceKind::Media | ResourceKind::Init,
                source: ResourceSource::Remote { .. },
                size: None,
                ..
            })
        )
    }
    pub(super) fn is_probed(&self) -> bool {
        self.entry.probed.load(Ordering::Acquire)
    }
    pub(super) fn mark_probed(&self) {
        self.entry.probed.store(true, Ordering::Release);
    }
}
impl Drop for Access {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

enum SessionBackend {
    /// Direct or remote-manifest session without a guest `StreamStore`.
    Direct { generation: Mutex<Generation> },
    /// Guest `StreamStore`-backed session; `store` is the sole truth source for `Generation`.
    Guest {
        store: Arc<StreamStore>,
        seek_cancel: Mutex<HttpCancel>,
    },
}

pub(crate) struct StreamSession {
    pub id: Id,
    backend: SessionBackend,
    pub factory: RemoteFactory,
    authority: SocketAddr,
    authority_str: String,
    prefix: String,
    state: Mutex<Arc<Snapshot>>,
    audio_probe: Mutex<Weak<AudioProbe>>,
    cancel: HttpCancel,
    stamp: Id,
    activity: Activity,
    guest_manifest_updates: AtomicBool,
    refresh: Mutex<Option<Arc<dyn Refresh>>>,
    _reservation: Reservation,
}
impl StreamSession {
    pub(crate) fn new(
        id: Id,
        generation: Generation,
        authority: SocketAddr,
        factory: RemoteFactory,
        store: Option<Arc<StreamStore>>,
    ) -> Result<Arc<Self>, ErrorCode> {
        if !authority.ip().is_loopback() || authority.port() == 0 || id.0 == 0 {
            return Err(ErrorCode::InvalidArgument);
        }
        let reservation = factory.ledger().reserve(
            factory.owner(),
            &[
                (Resource::PlaybackSession, 1),
                (Resource::HostBytes, 64 << 10),
            ],
        )?;
        let backend = match store {
            Some(store) => SessionBackend::Guest {
                store,
                seek_cancel: Mutex::new(HttpCancel::default()),
            },
            None => SessionBackend::Direct {
                generation: Mutex::new(generation),
            },
        };
        Ok(Arc::new(Self {
            id,
            backend,
            factory,
            authority,
            authority_str: authority.to_string(),
            prefix: format!("/v2/{}/", id.0),
            state: Mutex::new(Arc::new(Snapshot {
                revision: Id(0),
                profile: None,
                resources: BTreeMap::new(),
                tokens: BTreeMap::new(),
            })),
            cancel: HttpCancel::default(),
            audio_probe: Mutex::default(),
            stamp: Id(next_id()?),
            activity: Activity::default(),
            guest_manifest_updates: AtomicBool::new(false),
            refresh: Mutex::new(None),
            _reservation: reservation,
        }))
    }
    pub(crate) fn enable_guest_manifest_updates(&self) {
        self.guest_manifest_updates.store(true, Ordering::Release);
    }
    pub(crate) fn allows_guest_manifest_updates(&self) -> bool {
        self.guest_manifest_updates.load(Ordering::Acquire)
            && self
                .refresh
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
    }
    pub(crate) fn cancel(&self) {
        self.cancel.cancel();
        if let SessionBackend::Guest { store, .. } = &self.backend {
            store.stop();
        }
        // Free resident resources now; outstanding Access objects continue to
        // own their reservations until the consumers actually return.
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *state = Arc::new(Snapshot {
            revision: state.revision,
            profile: state.profile,
            resources: BTreeMap::new(),
            tokens: BTreeMap::new(),
        });
    }
    pub(crate) fn cancellation(&self) -> &HttpCancel {
        &self.cancel
    }
    pub(crate) fn authority(&self) -> SocketAddr {
        self.authority
    }
    pub(crate) fn authority_str(&self) -> &str {
        &self.authority_str
    }
    pub(crate) fn revision(&self) -> Id {
        self.snapshot().revision
    }
    /// Background only. Reconstruct a URL from our snapshot, never from track metadata.
    pub(crate) fn loudness_curve(
        &self,
        external: Option<&str>,
        track: i64,
        duration: f64,
        cancel: &iris_base::rt::CancelToken,
    ) -> Option<Vec<f32>> {
        if cancel.is_cancelled() || self.cancel.is_cancelled() {
            return None;
        }
        let snapshot = self.snapshot();
        let (entry, aid) = if let Some(path) = external {
            let entry = snapshot.resources.values().find(|entry| {
                entry.definition == Definition::Attachment
                    && entry.extension == "bin"
                    && self.url(&entry.token, &entry.extension) == path
            })?;
            (entry, 1)
        } else {
            let entry = snapshot.resources.get(manifest::ROOT)?;
            if entry.definition != Definition::Direct {
                return None;
            }
            (entry, track)
        };
        let signal = entry.cancel.child().ok()?;
        cancel.link(&signal).ok()?;
        let bytes = entry.reader.size(&signal).ok()??;
        let token = token().ok()?;
        let probe = Arc::new(AudioProbe {
            key: format!("{token}.{}", entry.extension),
            entry: entry.clone(),
            cancel: signal,
            remaining: AtomicU64::new(PROBE_BUDGET),
            max_range: if LoudnessScan::relay_needs_probes(bytes, duration) {
                PROBE_RANGE
            } else {
                bytes
            },
        });
        {
            let mut active = self.audio_probe.lock().unwrap_or_else(|e| e.into_inner());
            if probe.cancel.is_cancelled() {
                return None;
            }
            *active = Arc::downgrade(&probe);
        }
        let url = self.url(&token, &entry.extension);
        let curve = LoudnessScan::relay_curve(&url, aid, duration, bytes, &probe.cancel)
            .filter(|_| !probe.cancel.is_cancelled());
        probe.cancel.cancel();
        curve
    }
    pub(crate) fn root_url(&self) -> Result<String, ErrorCode> {
        let state = self.snapshot();
        let root = state
            .resources
            .get(manifest::ROOT)
            .ok_or(ErrorCode::BadState)?;
        Ok(self.url(&root.token, &root.extension))
    }
    pub(crate) fn profile(&self) -> Option<Profile> {
        self.snapshot().profile
    }
    fn snapshot(&self) -> Arc<Snapshot> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn url(&self, token: &str, ext: &str) -> String {
        format!("http://{}/v2/{}/{token}.{ext}", self.authority, self.id.0)
    }
    pub(crate) fn open(
        &self,
        path: &str,
        request_cancel: &HttpCancel,
    ) -> Result<Access, ErrorCode> {
        if path.len() > 256 || self.cancel.is_cancelled() || request_cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        let key = path.strip_prefix(&self.prefix).ok_or(ErrorCode::Denied)?;
        let activity = self.activity.start();
        let state = self.snapshot();
        let mut refreshed = false;
        if state
            .tokens
            .get(key)
            .is_some_and(|entry| matches!(entry.definition, Definition::Document(_)))
        {
            let refresh = self
                .refresh
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(refresh) = refresh {
                let cancel = self.cancel.child().map_err(|_| ErrorCode::Cancelled)?;
                request_cancel
                    .link(&cancel)
                    .map_err(|_| ErrorCode::Cancelled)?;
                refresh.refresh(&cancel)?;
                crate::check_cancelled(request_cancel)?;
                refreshed = true;
            }
        }
        let state = if refreshed { self.snapshot() } else { state };
        let (entry, probe, cancel) = if let Some(entry) = state.tokens.get(key) {
            (entry.clone(), None, entry.cancel.child())
        } else {
            let probe = self
                .audio_probe
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .upgrade()
                .filter(|probe| probe.key == key)
                .ok_or(ErrorCode::StaleHandle)?;
            let signal = probe.cancel.child();
            (probe.entry.clone(), Some(probe), signal)
        };
        let cancel = cancel.map_err(|_| ErrorCode::Cancelled)?;
        if let SessionBackend::Guest { seek_cancel, .. } = &self.backend {
            seek_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .link(&cancel)
                .map_err(|_| ErrorCode::Cancelled)?;
        }
        request_cancel
            .link(&cancel)
            .map_err(|_| ErrorCode::Cancelled)?;
        let profile = match entry.definition {
            Definition::Document(profile) => Some(profile),
            _ => None,
        };
        Ok(Access {
            reader: entry.reader.clone(),
            cancel,
            profile,
            entry,
            probe,
            _activity: activity,
        })
    }
    pub(crate) fn prepare_manifest(
        &self,
        expected: Id,
        format: ManifestFormat,
        bytes: &[u8],
    ) -> Result<Prepared, ErrorCode> {
        self.prepare_manifest_with_init_keys(expected, format, bytes, None)
    }

    pub(crate) fn prepare_converted_manifest(
        &self,
        expected: Id,
        converted: &super::remote_manifest::Converted,
    ) -> Result<Prepared, ErrorCode> {
        self.prepare_manifest_with_init_keys(
            expected,
            converted.format,
            &converted.bytes,
            Some(&converted.init_keys),
        )
    }

    fn prepare_manifest_with_init_keys(
        &self,
        expected: Id,
        format: ManifestFormat,
        bytes: &[u8],
        init_keys: Option<&manifest::InitKeyMap>,
    ) -> Result<Prepared, ErrorCode> {
        crate::check_cancelled(&self.cancel)?;
        let previous = self.snapshot();
        if previous.revision != expected {
            return Err(ErrorCode::StaleHandle);
        }
        let _scratch = self
            .factory
            .ledger()
            .reserve(self.factory.owner(), &[(Resource::HostBytes, 32 << 20)])?;
        let tokens = RefCell::new(BTreeMap::<String, (String, String)>::new());
        let local = |id: &str, ext: ResourceExtension| {
            let ext = extension(ext).to_owned();
            let mut tokens = tokens.borrow_mut();
            let value = tokens.entry(id.into()).or_insert_with(|| {
                previous
                    .resources
                    .get(id)
                    .filter(|e| e.extension == ext)
                    .map(|e| (e.token.clone(), ext.clone()))
                    .unwrap_or_default()
            });
            if value.0.is_empty() {
                *value = (token()?, ext);
            }
            Ok(self.url(&value.0, &value.1))
        };
        let mut compiled = manifest::compile_with_init_keys(format, bytes, init_keys, &local)?;
        let mut changed = false;
        for (id, binding) in &compiled.resources {
            if let Some(old) = previous.resources.get(id)
                && old.definition != Definition::Bound(binding.clone())
            {
                let ext = extension(binding.extension).to_owned();
                tokens.borrow_mut().insert(id.clone(), (token()?, ext));
                changed = true;
            }
        }
        if changed {
            compiled = manifest::compile_with_init_keys(format, bytes, init_keys, &local)?;
        }
        let mut resources: BTreeMap<_, _> = previous
            .resources
            .iter()
            .filter(|(_, e)| e.definition == Definition::Attachment)
            .map(|(id, e)| (id.clone(), e.clone()))
            .collect();
        for (id, binding) in compiled.resources {
            let definition = Definition::Bound(binding.clone());
            let entry = if let Some(old) = previous
                .resources
                .get(&id)
                .filter(|e| e.definition == definition)
            {
                old.clone()
            } else {
                let size = if binding.kind == ResourceKind::Key {
                    Some(16)
                } else {
                    binding.size.map(|n| n.0)
                };
                let reader = match &binding.source {
                    ResourceSource::Remote { request } => {
                        self.factory.reader(request, size)? as Arc<dyn Reader>
                    }
                    ResourceSource::Guest { resource_id } => match &self.backend {
                        SessionBackend::Guest { store, .. } => {
                            store.reader(resource_id.clone(), size)?
                        }
                        SessionBackend::Direct { .. } => return Err(ErrorCode::Denied),
                    },
                };
                let (token, extension) = tokens.borrow()[&id].clone();
                self.entry(token, extension, definition, reader, None)?
            };
            resources.insert(id, entry);
        }
        for doc in compiled.documents {
            let (ext, kind) = match doc.profile {
                Profile::Hls => ("m3u8", ResourceExtension::M3u8),
            };
            local(&doc.id, kind)?;
            let (token, extension) = tokens
                .borrow_mut()
                .entry(doc.id.clone())
                .or_insert((token()?, ext.into()))
                .clone();
            let reader = Arc::new(MemoryReader::new(
                doc.bytes,
                self.factory.owner(),
                self.factory.ledger(),
            )?);
            let old = previous.resources.get(&doc.id).filter(|e| e.token == token);
            resources.insert(
                doc.id,
                self.entry(
                    token,
                    extension,
                    Definition::Document(doc.profile),
                    reader,
                    old.map(|e| e.cancel.clone()),
                )?,
            );
        }
        self.prepared(expected, Some(compiled.profile), resources)
    }
    /// Caller has already selected safe demuxer behavior or converted a detected
    /// remote manifest. Opaque sources retain access-references=no in mpv.
    pub(crate) fn prepare_reader(&self, reader: Arc<dyn Reader>) -> Result<Prepared, ErrorCode> {
        if self.revision() != Id(0) {
            return Err(ErrorCode::BadState);
        }
        let entry = self.entry(token()?, "bin".into(), Definition::Direct, reader, None)?;
        self.prepared(
            Id(0),
            None,
            BTreeMap::from([(manifest::ROOT.into(), entry)]),
        )
    }
    pub(crate) fn add_attachment(
        &self,
        id: &str,
        extension: &str,
        reader: Arc<dyn Reader>,
    ) -> Result<String, ErrorCode> {
        manifest::logical(id)?;
        if !matches!(extension, "bin" | "srt" | "vtt" | "ass") {
            return Err(ErrorCode::InvalidArgument);
        }
        let previous = self.snapshot();
        let mut resources = previous.resources.clone();
        let entry = self.entry(
            token()?,
            extension.into(),
            Definition::Attachment,
            reader,
            None,
        )?;
        let url = self.url(&entry.token, &entry.extension);
        resources.insert(format!("__iris_attachment_{id}"), entry);
        self.replace_attachments(resources)?;
        Ok(url)
    }
    pub(crate) fn set_refresh(&self, refresh: Arc<dyn Refresh>) -> Result<(), ErrorCode> {
        crate::check_cancelled(&self.cancel)?;
        *self.refresh.lock().unwrap_or_else(|e| e.into_inner()) = Some(refresh);
        Ok(())
    }
    pub(crate) fn remove_attachment(&self, id: &str) -> Result<(), ErrorCode> {
        let previous = self.snapshot();
        let mut resources = previous.resources.clone();
        if resources
            .remove(&format!("__iris_attachment_{id}"))
            .is_none()
        {
            return Ok(());
        }
        self.replace_attachments(resources)
    }
    fn replace_attachments(
        &self,
        mut resources: BTreeMap<String, Arc<Entry>>,
    ) -> Result<(), ErrorCode> {
        let old = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            crate::check_cancelled(&self.cancel)?;
            // Keep concurrent manifest updates while updating only attachment entries.
            resources.retain(|k, _| k.starts_with("__iris_attachment_"));
            for (k, v) in &state.resources {
                if !k.starts_with("__iris_attachment_") {
                    resources.insert(k.clone(), v.clone());
                }
            }
            let next = Snapshot::build(state.revision, state.profile, resources)?;
            std::mem::replace(&mut *state, next)
        };
        old.cancel_retired(&self.snapshot());
        Ok(())
    }
    fn entry(
        &self,
        token: String,
        extension: String,
        definition: Definition,
        reader: Arc<dyn Reader>,
        cancel: Option<HttpCancel>,
    ) -> Result<Arc<Entry>, ErrorCode> {
        let retained = match &definition {
            Definition::Bound(ResourceBinding {
                source: ResourceSource::Remote { request },
                ..
            }) => {
                request.url.len()
                    + request
                        .headers
                        .iter()
                        .map(|(k, v)| k.len() + v.len())
                        .sum::<usize>()
            }
            _ => 0,
        };
        let memory = self.factory.ledger().reserve(
            self.factory.owner(),
            &[
                (Resource::StreamEntry, 1),
                (Resource::HostBytes, 2048 + retained as u64),
            ],
        )?;
        let cancel =
            cancel.map_or_else(|| self.cancel.child().map_err(|_| ErrorCode::Cancelled), Ok)?;
        let skip_probe = matches!(
            definition,
            Definition::Document(_)
                | Definition::Direct
                | Definition::Bound(ResourceBinding {
                    kind: ResourceKind::Key,
                    ..
                })
        );
        Ok(Arc::new(Entry {
            token,
            extension,
            definition,
            reader,
            probed: AtomicBool::new(skip_probe),
            cancel,
            _memory: memory,
        }))
    }
    fn prepared(
        &self,
        expected: Id,
        profile: Option<Profile>,
        resources: BTreeMap<String, Arc<Entry>>,
    ) -> Result<Prepared, ErrorCode> {
        let revision = Id(expected.0.checked_add(1).ok_or(ErrorCode::QuotaExceeded)?);
        Ok(Prepared {
            stamp: self.stamp,
            expected,
            snapshot: Snapshot::build(revision, profile, resources)?,
        })
    }
    pub(crate) fn commit(&self, prepared: Prepared) -> Result<Id, ErrorCode> {
        if prepared.stamp != self.stamp {
            return Err(ErrorCode::Denied);
        }
        let (old, committed) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            crate::check_cancelled(&self.cancel)?;
            if state.revision != prepared.expected
                || state.profile.is_some() && state.profile != prepared.snapshot.profile
            {
                return Err(ErrorCode::StaleHandle);
            }
            // Preserve attachments added or removed concurrently while this
            // manifest revision was being compiled (mirroring `replace_attachments`).
            let mut resources: BTreeMap<_, _> = prepared
                .snapshot
                .resources
                .iter()
                .filter(|(k, _)| !k.starts_with("__iris_attachment_"))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (k, v) in &state.resources {
                if k.starts_with("__iris_attachment_") {
                    resources.insert(k.clone(), v.clone());
                }
            }
            let committed = Snapshot::build(
                prepared.snapshot.revision,
                prepared.snapshot.profile,
                resources,
            )?;
            let old = std::mem::replace(&mut *state, committed.clone());
            (old, committed)
        };
        old.cancel_retired(&committed);
        Ok(committed.revision)
    }
    pub(crate) fn refresh_context(
        &self,
        expected: Id,
        context: &StreamContext,
        blob: Arc<Blob>,
    ) -> Result<(), ErrorCode> {
        crate::check_cancelled(&self.cancel)?;
        match &self.backend {
            SessionBackend::Guest { store, .. } => store.refresh(expected, context, blob),
            SessionBackend::Direct { .. } => Err(ErrorCode::BadState),
        }
    }
    pub(crate) fn generation(&self) -> Generation {
        match &self.backend {
            SessionBackend::Direct { generation } => {
                *generation.lock().unwrap_or_else(|e| e.into_inner())
            }
            SessionBackend::Guest { store, .. } => store.generation(),
        }
    }
    /// A guest StreamStore has its own context version (set by StreamInit).
    /// Only the media and seek epochs belong to the playback window there.
    pub(crate) fn prepared_for(&self, window: Generation) -> bool {
        let prepared = self.generation();
        match &self.backend {
            SessionBackend::Direct { .. } => prepared == window,
            SessionBackend::Guest { .. } => {
                prepared.media == window.media && prepared.seek == window.seek
            }
        }
    }

    pub(crate) fn advance_seek(&self) -> Result<Generation, ErrorCode> {
        match &self.backend {
            SessionBackend::Direct { generation } => {
                let mut state = generation.lock().unwrap_or_else(|e| e.into_inner());
                let seek = Id(state
                    .seek
                    .0
                    .checked_add(1)
                    .ok_or(ErrorCode::QuotaExceeded)?);
                state.seek = seek;
                Ok(*state)
            }
            SessionBackend::Guest { store, seek_cancel } => {
                let (old_cancel, updated) = {
                    let mut cancel_slot = seek_cancel.lock().unwrap_or_else(|e| e.into_inner());
                    let current = store.generation();
                    let seek = Id(current
                        .seek
                        .0
                        .checked_add(1)
                        .ok_or(ErrorCode::QuotaExceeded)?);
                    store.advance_seek(seek)?;
                    let old_cancel = std::mem::take(&mut *cancel_slot);
                    (old_cancel, store.generation())
                };
                old_cancel.cancel();
                Ok(updated)
            }
        }
    }
}
impl Drop for StreamSession {
    fn drop(&mut self) {
        self.cancel();
    }
}
/// Runs on relay workers, never inside a Store or an application event callback.
pub(crate) trait Refresh: Send + Sync {
    fn refresh(&self, cancel: &HttpCancel) -> Result<(), ErrorCode>;
}
fn token() -> Result<String, ErrorCode> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| ErrorCode::Internal)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
pub(crate) fn new_session_id() -> Result<Id, ErrorCode> {
    next_id().map(Id)
}
fn extension(ext: ResourceExtension) -> &'static str {
    match ext {
        ResourceExtension::Mp4 => "mp4",
        ResourceExtension::M4a => "m4a",
        ResourceExtension::M4s => "m4s",
        ResourceExtension::Ts => "ts",
        ResourceExtension::Aac => "aac",
        ResourceExtension::Webm => "webm",
        ResourceExtension::Vtt => "vtt",
        ResourceExtension::Srt => "srt",
        ResourceExtension::Ass => "ass",
        ResourceExtension::Key => "key",
        ResourceExtension::M3u8 => "m3u8",
    }
}

#[cfg(test)]
mod tests {
    use super::StreamSession;

    impl StreamSession {
        pub(crate) fn is_quiescent(&self) -> bool {
            let store_quiescent = match &self.backend {
                super::SessionBackend::Guest { store, .. } => store.is_quiescent(),
                super::SessionBackend::Direct { .. } => true,
            };
            self.activity.is_idle() && self.factory.is_quiescent() && store_quiescent
        }
    }
}
