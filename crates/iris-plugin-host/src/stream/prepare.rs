//! Blocking preparation entry for the host's background executor. Only ready
//! loopback resources and typed demuxer profiles reach the application thread.
use super::{
    guest::StreamStore,
    manifest::Profile,
    reader::{MemoryReader, Reader},
    relay::{BoundRelay, Relay},
    remote::RemoteFactory,
    remote_manifest,
    session::{StreamSession, new_session_id},
};
use crate::{
    actor::Spawn,
    engine::{CompiledModule, RuntimeEngine},
    instance::DetachedBlob,
    ledger::{Ledger, Reservation},
    network::{NetworkExecutor, NetworkGrant},
    pool::IoPool,
};
use iris_api::{
    SourceEntryKind,
    v2::{Capability, ErrorCode, Generation, Id, Role, stream::*},
};
use iris_base::net::http_client::HttpCancel;
use iris_core::library::Kind;
use iris_core::photo::Photo;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(crate) struct GuestFactory {
    pub engine: RuntimeEngine,
    pub module: Arc<CompiledModule>,
    pub capabilities: BTreeSet<Capability>,
    pub io: IoPool,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}
pub(crate) struct Preparation {
    pub network: NetworkGrant,
    pub ledger: Ledger,
    pub generation: Generation,
    pub guest: Option<GuestFactory>,
    pub io: Option<IoPool>,
}
#[derive(Clone)]
pub struct AttachmentView {
    pub id: String,
    pub url: String,
    pub label: String,
    pub lang: Option<String>,
    pub default: bool,
    pub audio: bool,
}
pub struct Playback {
    pub(crate) relay: Relay,
    pub url: String,
    pub(crate) profile: Option<Profile>,
    pub kind: Kind,
    pub title: String,
    pub source_id: Option<String>,
    pub entry_id: Option<String>,
    pub is_live: bool,
    pub photo: Option<Box<Photo>>,
    pub attachments: Vec<AttachmentView>,
    pub chapters: Arc<[iris_core::player::Chapter]>,
    pub variants: Vec<iris_api::StreamVariant>,
    pub active_variant: Option<String>,
    pub(crate) notice_lease: Option<Reservation>,
    pub details: Option<Box<iris_api::v2::source::MediaDetails>>,
    pub default_start: Option<iris_api::v2::source::PlaybackStart>,
    pub playlist_index: Option<u32>,
}

impl iris_core::player::ScopedStream for Relay {
    fn root_url(&self) -> anyhow::Result<String> {
        self.session()
            .root_url()
            .map_err(|e| anyhow::anyhow!("scoped stream root url failed: {e:?}"))
    }
    fn is_cancelled(&self) -> bool {
        self.session().cancellation().is_cancelled()
    }
    fn advance_seek(&self) -> anyhow::Result<()> {
        self.session()
            .advance_seek()
            .map(|_| ())
            .map_err(|e| anyhow::anyhow!("scoped stream seek failed: {e:?}"))
    }
    fn stop(&self) {
        Relay::stop(self);
    }
}

impl iris_core::player::ScopedStream for Playback {
    fn root_url(&self) -> anyhow::Result<String> {
        self.relay.root_url()
    }
    fn is_cancelled(&self) -> bool {
        self.relay.is_cancelled()
    }
    fn advance_seek(&self) -> anyhow::Result<()> {
        self.relay.advance_seek()
    }
    fn stop(&self) {
        self.relay.stop();
    }
}

impl Playback {
    /// Adapts a prepared protocol-2 playback into a decoupled [`iris_core::player::ScopedPlayback`].
    pub(crate) fn into_scoped(self: Arc<Self>) -> Arc<iris_core::player::ScopedPlayback> {
        let profile = self.profile.map(|p| match p {
            Profile::Hls => iris_core::player::StreamProfile::Hls,
        });
        let attachments = self
            .attachments
            .iter()
            .map(|a| iris_core::player::ScopedAttachment {
                id: a.id.clone(),
                url: a.url.clone(),
                label: a.label.clone(),
                lang: a.lang.clone(),
                default: a.default,
                audio: a.audio,
            })
            .collect();
        let chapters = (!self.chapters.is_empty()).then(|| {
            (
                self.relay.session().factory.owner().to_owned(),
                self.chapters.clone(),
            )
        });
        Arc::new(iris_core::player::ScopedPlayback {
            url: self.url.clone(),
            profile,
            kind: self.kind,
            title: self.title.clone(),
            is_live: self.is_live,
            photo: self.photo.as_deref().cloned(),
            attachments,
            chapters,
            stream: self,
        })
    }
}

struct AttachmentBatch {
    specs: Vec<(bool, bool, Attachment)>,
    inline: Vec<(usize, bool, bool, Attachment)>,
    in_flight: usize,
    rx: std::sync::mpsc::Receiver<(usize, PreparedAttachment)>,
}

impl AttachmentBatch {
    fn dispatch(
        spec: &StreamSpec,
        io: Option<&crate::pool::IoPool>,
        owner: &str,
        factory: &RemoteFactory,
        cancel: &HttpCancel,
        session_cancel: &HttpCancel,
    ) -> Self {
        let default_audio_idx = spec
            .audio_tracks
            .iter()
            .position(|a| a.default)
            .unwrap_or(0);
        let specs: Vec<(bool, bool, Attachment)> = spec
            .audio_tracks
            .iter()
            .enumerate()
            .map(|(i, a)| (true, i == default_audio_idx, a.clone()))
            .chain(spec.subtitles.iter().map(|s| (false, false, s.clone())))
            .collect();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut in_flight = 0usize;
        let mut inline = Vec::new();
        for (idx, (audio, stash_stream, attachment)) in specs.iter().cloned().enumerate() {
            if let Some(pool) = io {
                let factory_c = factory.clone();
                let cancel_c = cancel.clone();
                let session_cancel_c = session_cancel.clone();
                let tx_c = tx.clone();
                let att_c = attachment.clone();
                let job = Box::new(move || {
                    let res = prepare_attachment(
                        &factory_c,
                        audio,
                        stash_stream,
                        &att_c,
                        &cancel_c,
                        &session_cancel_c,
                    );
                    let _ = tx_c.send((idx, res));
                });
                if pool.try_submit_immediate(Role::Stream, owner, job).is_ok() {
                    in_flight += 1;
                    continue;
                }
            }
            inline.push((idx, audio, stash_stream, attachment));
        }
        Self {
            specs,
            inline,
            in_flight,
            rx,
        }
    }

    fn drain_on_abort(self) {
        for _ in 0..self.in_flight {
            let _ = self.rx.recv();
        }
    }

    fn finish(
        self,
        factory: &RemoteFactory,
        session: &StreamSession,
        has_audio_tracks: bool,
        cancel: &HttpCancel,
    ) -> Result<Vec<AttachmentView>, ErrorCode> {
        let mut results: Vec<Option<PreparedAttachment>> =
            (0..self.specs.len()).map(|_| None).collect();
        for (idx, audio, stash_stream, attachment) in self.inline {
            if cancel.is_cancelled() {
                session.cancel();
                for _ in 0..self.in_flight {
                    let _ = self.rx.recv();
                }
                return Err(ErrorCode::Cancelled);
            }
            results[idx] = Some(prepare_attachment(
                factory,
                audio,
                stash_stream,
                &attachment,
                cancel,
                session.cancellation(),
            ));
        }
        for _ in 0..self.in_flight {
            match self.rx.recv() {
                Ok((idx, res)) => results[idx] = Some(res),
                Err(_) => break,
            }
        }
        let mut attachments = Vec::new();
        for ((audio, _, attachment), prepared) in self.specs.into_iter().zip(results) {
            if cancel.is_cancelled() {
                session.cancel();
                return Err(ErrorCode::Cancelled);
            }
            let route_id = format!("{}_{}", if audio { "audio" } else { "sub" }, attachment.id);
            let (reader, extension) = match prepared.unwrap_or(Err(ErrorCode::Cancelled)) {
                Ok(pair) => pair,
                Err(ErrorCode::Cancelled) => {
                    session.cancel();
                    return Err(ErrorCode::Cancelled);
                }
                Err(ErrorCode::Unsupported) if audio => {
                    session.cancel();
                    return Err(ErrorCode::Unsupported);
                }
                Err(err) => {
                    log::warn!(
                        "skipping failed plugin {} attachment '{}' ({}): {err:?}",
                        if audio { "audio" } else { "subtitle" },
                        attachment.id,
                        attachment.label
                    );
                    continue;
                }
            };
            let url = session.add_attachment(&route_id, extension, reader)?;
            attachments.push(AttachmentView {
                id: attachment.id,
                url,
                label: attachment.label,
                lang: attachment.lang,
                default: attachment.default,
                audio,
            });
        }
        if has_audio_tracks
            && !attachments.iter().any(|t| t.audio && t.default)
            && let Some(first_audio) = attachments.iter_mut().find(|t| t.audio)
        {
            first_audio.default = true;
        }
        Ok(attachments)
    }
}

fn owned_blob(
    blobs: &BTreeMap<Id, DetachedBlob>,
    owner: &str,
    id: Id,
) -> Result<Arc<crate::instance::Blob>, ErrorCode> {
    let blob = blobs.get(&id).ok_or(ErrorCode::StaleHandle)?.data.clone();
    if blob.owner != owner {
        return Err(ErrorCode::Denied);
    }
    Ok(blob)
}

struct PrimaryOutcome {
    is_live: bool,
    photo: Option<Box<Photo>>,
}

struct PrimarySourceCtx<'a> {
    spec: &'a StreamSpec,
    kind: Kind,
    owner: &'a str,
    blobs: &'a BTreeMap<Id, DetachedBlob>,
    factory: &'a RemoteFactory,
    store: Option<&'a Arc<StreamStore>>,
    session: &'a Arc<StreamSession>,
    cancel: &'a HttpCancel,
}

fn prepare_primary_source(ctx: PrimarySourceCtx<'_>) -> Result<PrimaryOutcome, ErrorCode> {
    let PrimarySourceCtx {
        spec,
        kind,
        owner,
        blobs,
        factory,
        store,
        session,
        cancel,
    } = ctx;
    let mut is_live = spec.is_live;
    let mut photo: Option<Box<Photo>> = None;
    match &spec.source {
        StreamSource::DirectHttp {
            primary,
            fallback_urls,
            identity,
        } => {
            let proof = identity
                .as_ref()
                .map(|i| Ok::<_, ErrorCode>((i, owned_blob(blobs, owner, i.hashes)?)))
                .transpose()?;
            let (reader, probe): (Arc<dyn Reader>, Probe) =
                if kind != Kind::Photo && proof.is_none() && fallback_urls.is_empty() {
                    let remote = factory.reader(primary, None)?;
                    let probe = remote
                        .probe_and_stash(ADAPTIVE_PROBE_LIMIT, session.cancellation())
                        .inspect_err(|err| {
                            log::warn!("plugin primary stream probe failed: {err:?}");
                        })?;
                    (remote, probe)
                } else {
                    let reader = factory.direct(primary, fallback_urls, proof)?;
                    let probe_limit = if kind == Kind::Photo {
                        PHOTO_PROBE_LIMIT
                    } else {
                        ADAPTIVE_PROBE_LIMIT
                    };
                    let probe =
                        probe_prefix_eof(&reader, probe_limit, cancel).inspect_err(|err| {
                            log::warn!("plugin primary stream probe failed: {err:?}");
                        })?;
                    (reader, probe)
                };
            let Probe {
                prefix,
                eof,
                final_url,
            } = probe;
            let sniff = &prefix[..prefix.len().min(ADAPTIVE_PROBE_LIMIT)];
            let sniff_eof = eof && prefix.len() <= ADAPTIVE_PROBE_LIMIT;
            if adaptive(sniff) {
                if identity.is_some() || !fallback_urls.is_empty() {
                    return Err(ErrorCode::Unsupported);
                }
                // A complete initial GET already contains the playlist. Relative
                // references must use the response URL after authorized redirects.
                let document = match final_url {
                    Some(url) if sniff_eof => {
                        let fetched = factory.probed_document(primary, &url, prefix)?;
                        remote_manifest::convert_fetched(factory, fetched, cancel)?
                    }
                    _ => remote_manifest::convert(factory, primary, cancel)?,
                };
                session.commit(session.prepare_converted_manifest(Id(0), &document)?)?;
                is_live = document.live;
                remote_manifest::live::attach(session, primary.clone(), &document)?;
            } else if !sniff_eof && adaptive_undecided(sniff) {
                return Err(ErrorCode::Unsupported);
            } else {
                if kind == Kind::Photo {
                    let hint = spec
                        .title
                        .as_deref()
                        .filter(|t| !t.is_empty())
                        .or(Some(primary.url.as_str()));
                    photo = Some(Box::new(iris_core::photo::probe_bytes(&prefix, hint)));
                }
                session.commit(session.prepare_reader(reader)?)?;
            }
        }
        StreamSource::RandomAccess {
            resource_id, size, ..
        } => {
            let reader = store
                .ok_or(ErrorCode::BadState)?
                .reader(resource_id.clone(), size.map(|n| n.0))?;
            // RandomAccess is an opaque byte representation, not an escape
            // hatch for raw playlists. Adaptive output uses VirtualManifest.
            ensure_non_adaptive_prefix(&reader, cancel)?;
            if kind == Kind::Photo {
                match probe_prefix_eof(&reader, PHOTO_PROBE_LIMIT, cancel) {
                    Ok(Probe { prefix: bytes, .. }) => {
                        photo = Some(Box::new(iris_core::photo::probe_bytes(
                            &bytes,
                            spec.title.as_deref().filter(|t| !t.is_empty()),
                        )));
                    }
                    Err(ErrorCode::Cancelled) => return Err(ErrorCode::Cancelled),
                    Err(err) => {
                        log::warn!("plugin random-access photo header probe failed: {err:?}");
                    }
                }
            }
            session.commit(session.prepare_reader(reader)?)?;
        }
        StreamSource::VirtualManifest {
            format, document, ..
        } => {
            session.enable_guest_manifest_updates();
            session.commit(session.prepare_manifest(
                Id(0),
                *format,
                &owned_blob(blobs, owner, *document)?.bytes,
            )?)?;
        }
    }
    Ok(PrimaryOutcome { is_live, photo })
}

impl Preparation {
    fn spawn_stream_store(
        &mut self,
        id: Id,
        source: &StreamSource,
        blobs: &BTreeMap<Id, DetachedBlob>,
        preview_bytes: Option<u32>,
    ) -> Result<Option<Arc<StreamStore>>, ErrorCode> {
        let context = match source {
            StreamSource::RandomAccess { context, .. } => Some(context),
            StreamSource::VirtualManifest { context, .. } => context.as_ref(),
            _ => None,
        };
        let Some(context) = context else {
            return Ok(None);
        };
        let origins: BTreeSet<_> = context.origin_grants.iter().copied().collect();
        self.network.validate_origins(&origins)?;
        let factory = self.guest.take().ok_or(ErrorCode::Unsupported)?;
        let executor = Arc::new(NetworkExecutor::new(
            self.network.clone(),
            self.ledger.clone(),
            origins,
        )?);
        let blob = owned_blob(blobs, self.network.owner(), context.blob)?;
        Ok(Some(Arc::new(StreamStore::spawn(
            Spawn {
                engine: factory.engine,
                module: factory.module,
                role: Role::Stream,
                owner: self.network.owner().into(),
                grants: factory.capabilities,
                ledger: self.ledger.clone(),
                io: factory.io,
                executor,
                generation: self.generation,
                wake: factory.wake,
            },
            id,
            context,
            blob,
            preview_bytes,
        )?)))
    }

    /// Only a bounded in-memory MP4 is exposed to the preview decoder. A
    /// guest gets an isolated store with cache-only HTTP and no other origins.
    pub(crate) fn decode_frame(
        mut self,
        entry: Arc<crate::network::video::Entry>,
        source: Option<&StreamSource>,
        blobs: &BTreeMap<Id, DetachedBlob>,
    ) -> Result<(), ErrorCode> {
        use crate::ledger::Resource;
        use iris_core::player::{SWIPE_FRAME_SIDE, decode_swipe_frame};
        if entry.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        self.network.check_live()?;
        let _work = self.ledger.reserve(
            self.network.owner(),
            &[(Resource::Task, 1), (Resource::HostBytes, 2 << 20)],
        )?;
        let id = new_session_id()?;
        self.network = self.network.for_video_preview(entry.clone())?;
        let preview_bytes = entry.preview_bytes();
        let (guest, identity) = match source {
            None => (None, None),
            Some(
                source @ StreamSource::RandomAccess {
                    resource_id,
                    size,
                    context,
                },
            ) => {
                // Always validate the fresh grant, expiry and context, even
                // when this video was just shown in the other direction.
                let store = self
                    .spawn_stream_store(id, source, blobs, preview_bytes)?
                    .ok_or(ErrorCode::Unsupported)?;
                let identity = if preview_bytes.is_some() {
                    let blob = owned_blob(blobs, self.network.owner(), context.blob)?;
                    Some(crate::network::video::GuestPreview {
                        resource: resource_id.clone(),
                        size: *size,
                        version: context.version,
                        expires: context.expires_unix_ms,
                        transports: context.transports.clone(),
                        digest: blake3::hash(&blob.bytes),
                    })
                } else {
                    None
                };
                (Some((store, resource_id, size.map(|n| n.0))), identity)
            }
            _ => return Err(ErrorCode::Unsupported),
        };
        if entry.reuse_frame(&identity) {
            return Ok(());
        }
        let memory = self.ledger.reserve(
            self.network.owner(),
            &[(Resource::HostBytes, u64::from(SWIPE_FRAME_SIDE).pow(2) * 4)],
        )?;
        // A logical MP4 header may be smaller than the original. Leave room
        // for that difference in the first network block. If the first sample
        // does not fit, make one larger attempt on this same cache-only store.
        let started = std::time::Instant::now();
        for full in [false, true] {
            if entry.cancel.is_cancelled() {
                return Err(ErrorCode::Cancelled);
            }
            let (bytes, more) = if let Some((store, resource, size)) = &guest {
                let limit = if !full && preview_bytes.is_some() {
                    192 << 10
                } else {
                    iris_api::v2::CHUNK_LIMIT
                };
                store.preview_prefix(resource, *size, limit, &entry.cancel)?
            } else {
                entry.bytes(full)?
            };
            if bytes.get(4..8) != Some(b"ftyp") || entry.cancel.is_cancelled() {
                return Err(ErrorCode::Unsupported);
            }
            log::debug!(
                "video frame probe ms={} bytes={}",
                started.elapsed().as_millis(),
                bytes.len()
            );
            let reader = MemoryReader::new(bytes, self.network.owner(), &self.ledger)?;
            let factory = RemoteFactory::new(self.network.clone(), self.ledger.clone())?;
            let bound = BoundRelay::bind()?;
            let session =
                StreamSession::new(id, self.generation, bound.authority()?, factory, None)?;
            entry
                .cancel
                .link(session.cancellation())
                .map_err(|_| ErrorCode::Cancelled)?;
            session.commit(session.prepare_reader(Arc::new(reader))?)?;
            let relay = bound.start(session)?;
            if let Some(frame) = decode_swipe_frame(&relay, &entry.cancel) {
                self.network.check_live()?;
                entry.publish(frame, memory, identity);
                return Ok(());
            }
            if !more || started.elapsed() >= std::time::Duration::from_secs(1) {
                break;
            }
        }
        Err(ErrorCode::IoError)
    }

    pub(crate) fn prepare(
        mut self,
        spec: &StreamSpec,
        blobs: &BTreeMap<Id, DetachedBlob>,
        cancel: &HttpCancel,
    ) -> Result<Playback, ErrorCode> {
        validate(spec)?;
        let id = new_session_id()?;
        let store = self.spawn_stream_store(id, &spec.source, blobs, None)?;
        let io = self.io.clone();
        let owner = self.network.owner().to_owned();
        let mut factory = RemoteFactory::new(self.network.clone(), self.ledger)?;
        factory.io = io.clone();
        let bound = BoundRelay::bind()?;
        let session = StreamSession::new(
            id,
            self.generation,
            bound.authority()?,
            factory.clone(),
            store.clone(),
        )?;
        // The caller's preparation task does not own the admitted playback.
        // A short-lived bridge cancels work before return; the host separately
        // binds the ready relay to installation/window/media lifetime.
        let preparation_cancel = cancel.child().map_err(|_| ErrorCode::Cancelled)?;
        preparation_cancel
            .link(session.cancellation())
            .map_err(|_| ErrorCode::Cancelled)?;
        let kind = match spec.kind {
            Some(SourceEntryKind::Audio) => Kind::Audio,
            Some(SourceEntryKind::Photo) => Kind::Photo,
            _ => Kind::Video,
        };

        // Dispatch attachment preparation (audio tracks + subtitles) onto free
        // Stream-lane workers so their upstream probes overlap with the primary
        // stream probe instead of adding serial RTTs.
        let batch = AttachmentBatch::dispatch(
            spec,
            io.as_ref(),
            &owner,
            &factory,
            cancel,
            session.cancellation(),
        );
        let primary = match prepare_primary_source(PrimarySourceCtx {
            spec,
            kind,
            owner: &owner,
            blobs,
            factory: &factory,
            store: store.as_ref(),
            session: &session,
            cancel,
        }) {
            Ok(outcome) => outcome,
            Err(err) => {
                session.cancel();
                batch.drain_on_abort();
                return Err(err);
            }
        };
        let attachments =
            batch.finish(&factory, &session, !spec.audio_tracks.is_empty(), cancel)?;
        crate::check_cancelled(cancel)?;
        let url = session.root_url()?;
        let profile = session.profile();
        Ok(Playback {
            relay: bound.start(session)?,
            url,
            profile,
            kind,
            title: spec.title.clone().unwrap_or_default(),
            source_id: spec.source_id.clone(),
            entry_id: spec.entry_id.clone(),
            is_live: primary.is_live,
            photo: primary.photo,
            attachments,
            chapters: Arc::default(),
            variants: spec.variants.clone(),
            active_variant: spec.active_variant.clone(),
            notice_lease: None,
            details: None,
            default_start: None,
            playlist_index: None,
        })
    }
}
pub(crate) const ADAPTIVE_PROBE_LIMIT: usize = 4096;
pub(crate) const PHOTO_PROBE_LIMIT: usize = 512 * 1024;

type PreparedAttachment = Result<(Arc<dyn Reader>, &'static str), ErrorCode>;

fn prepare_attachment(
    factory: &RemoteFactory,
    audio: bool,
    stash_stream: bool,
    attachment: &Attachment,
    cancel: &HttpCancel,
    session_cancel: &HttpCancel,
) -> PreparedAttachment {
    if cancel.is_cancelled() || session_cancel.is_cancelled() {
        return Err(ErrorCode::Cancelled);
    }
    if audio {
        let reader = factory.reader(&attachment.resource, None)?;
        if stash_stream {
            let Probe { prefix, eof, .. } =
                reader.probe_and_stash(ADAPTIVE_PROBE_LIMIT, session_cancel)?;
            if adaptive(&prefix) || (!eof && adaptive_undecided(&prefix)) {
                return Err(ErrorCode::Unsupported);
            }
        } else {
            ensure_non_adaptive_prefix(&reader, session_cancel)?;
        }
        Ok((reader, "bin"))
    } else {
        let fetched = factory.fetch_bytes(&attachment.resource, session_cancel, 10 << 20)?;
        let extension = subtitle_format(&fetched.bytes)?;
        let reader = MemoryReader::new(fetched.into_bytes(), factory.owner(), factory.ledger())?;
        Ok((Arc::new(reader) as Arc<dyn Reader>, extension))
    }
}
#[cfg(test)]
pub(crate) fn probe_prefix<R: Reader + ?Sized>(
    reader: &Arc<R>,
    limit: usize,
    cancel: &HttpCancel,
) -> Result<Vec<u8>, ErrorCode> {
    probe_prefix_eof(reader, limit, cancel).map(|probe| probe.prefix)
}
#[derive(Default)]
pub(crate) struct Probe {
    pub prefix: Vec<u8>,
    pub eof: bool,
    // Only a single HTTP response has an unambiguous effective base URL.
    pub final_url: Option<url::Url>,
}

pub(crate) fn probe_prefix_eof<R: Reader + ?Sized>(
    reader: &Arc<R>,
    limit: usize,
    cancel: &HttpCancel,
) -> Result<Probe, ErrorCode> {
    let mut out = Vec::with_capacity(limit.min(ADAPTIVE_PROBE_LIMIT));
    let mut eof = false;
    while out.len() < limit {
        let step_len = (limit - out.len()).min(iris_api::v2::CHUNK_LIMIT) as u32;
        let step = reader.read_at(out.len() as u64, step_len, cancel)?;
        if step.blob.bytes.is_empty() {
            eof = step.eof;
            break;
        }
        out.extend_from_slice(&step.blob.bytes);
        if step.eof {
            eof = true;
            break;
        }
    }
    Ok(Probe {
        prefix: out,
        eof,
        final_url: None,
    })
}
pub(crate) fn ensure_non_adaptive_prefix<R: Reader + ?Sized>(
    reader: &Arc<R>,
    cancel: &HttpCancel,
) -> Result<(), ErrorCode> {
    let mut out = Vec::with_capacity(ADAPTIVE_PROBE_LIMIT);
    let mut eof = false;
    while out.len() < ADAPTIVE_PROBE_LIMIT && adaptive_undecided(&out) {
        let step = reader.read_at(
            out.len() as u64,
            (ADAPTIVE_PROBE_LIMIT - out.len()) as u32,
            cancel,
        )?;
        if step.blob.bytes.is_empty() {
            eof = step.eof;
            break;
        }
        out.extend_from_slice(&step.blob.bytes);
        if adaptive(&out) {
            return Err(ErrorCode::Unsupported);
        }
        if step.eof {
            eof = true;
            break;
        }
    }
    if adaptive(&out) || (!eof && adaptive_undecided(&out)) {
        return Err(ErrorCode::Unsupported);
    }
    Ok(())
}
pub(crate) fn adaptive(bytes: &[u8]) -> bool {
    iris_base::net::loopback_http::is_adaptive_manifest(bytes)
}
pub(crate) fn adaptive_undecided(bytes: &[u8]) -> bool {
    iris_base::net::loopback_http::is_adaptive_prefix_undecided(bytes)
}
pub(crate) fn subtitle_format(bytes: &[u8]) -> Result<&'static str, ErrorCode> {
    if bytes.len() > 10 << 20 {
        return Err(ErrorCode::QuotaExceeded);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| {
            log::warn!("stream prepare invalid argument: reason=subtitle_non_utf8");
            ErrorCode::InvalidArgument
        })?
        .trim_start_matches('\u{feff}')
        .trim_ascii();
    if text.is_empty() || text.contains('\0') || text.lines().any(|l| l.len() > 8192) {
        log::warn!("stream prepare invalid argument: reason=subtitle_invalid_text");
        return Err(ErrorCode::InvalidArgument);
    }
    if text
        .strip_prefix("WEBVTT")
        .is_some_and(|tail| tail.starts_with(['\r', '\n', ' ', '\t']))
    {
        return Ok("vtt");
    }
    if text.starts_with("[Script Info]")
        && text.contains("[Events]")
        && !text.lines().any(|line| {
            let section = line.trim();
            section.eq_ignore_ascii_case("[Fonts]") || section.eq_ignore_ascii_case("[Graphics]")
        })
    {
        return Ok("ass");
    }
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    let second = lines.next().unwrap_or("");
    let timing = if first.bytes().all(|b| b.is_ascii_digit()) {
        second
    } else {
        first
    };
    if let Some((start, end)) = timing.split_once(" --> ")
        && timestamp(start)
        && timestamp(end)
    {
        return Ok("srt");
    }
    Err(ErrorCode::Unsupported)
}
fn timestamp(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 12
        && b[2] == b':'
        && b[5] == b':'
        && matches!(b[8], b',' | b'.')
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 2 | 5 | 8) || c.is_ascii_digit())
}
fn validate(spec: &StreamSpec) -> Result<(), ErrorCode> {
    if spec.kind == Some(SourceEntryKind::Folder) {
        log::warn!("stream prepare invalid argument: reason=invalid_spec_kind");
        return Err(ErrorCode::InvalidArgument);
    }
    if let Some(title) = &spec.title {
        crate::validation::media_title(title)?;
    }
    if spec.variants.len() > 64 || spec.audio_tracks.len() > 16 || spec.subtitles.len() > 32 {
        log::warn!("stream prepare invalid argument: reason=invalid_spec_attachment_counts");
        return Err(ErrorCode::InvalidArgument);
    }
    for list in [&spec.audio_tracks, &spec.subtitles] {
        let mut ids = BTreeSet::new();
        if list.iter().filter(|t| t.default).count() > 1 {
            log::warn!("stream prepare invalid argument: reason=multiple_default_attachments");
            return Err(ErrorCode::InvalidArgument);
        }
        for attachment in list {
            super::manifest::logical(&attachment.id).inspect_err(|err| {
                if *err == ErrorCode::InvalidArgument {
                    log::warn!("stream prepare invalid argument: reason=invalid_attachment_id");
                }
            })?;
            if attachment.id.len() > 110
                || !ids.insert(&attachment.id)
                || attachment.label.len() > 256
                || attachment.label.chars().any(char::is_control)
                || crate::validation::validate_optional_lang(attachment.lang.as_deref()).is_err()
            {
                log::warn!("stream prepare invalid argument: reason=invalid_attachment_metadata");
                return Err(ErrorCode::InvalidArgument);
            }
        }
    }
    Ok(())
}
