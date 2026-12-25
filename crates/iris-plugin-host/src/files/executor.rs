//! Scoped inert artifact staging, current-media hashing and audio reading executor.
mod audio;
mod writer;
use super::{Artifact, ArtifactCleaner, CleanerQueue, TempRoot, hash_media, identity::PinnedFile};
use crate::{
    actor::{Executor, IoOutcome, Operation, TaskContext},
    instance::Blob,
    ledger::{Activity, Ledger, Resource},
    network::NetworkGrant,
    scope::{EventScope, SingleScopeTracker},
};
use iris_api::v2::{
    CHUNK_LIMIT, Capability, ErrorCode, Generation, Id, Role, task::Task,
    task_result::ArtifactResult,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};

pub(crate) struct FileSetup {
    pub network: NetworkGrant,
    pub ledger: Ledger,
    pub capabilities: BTreeSet<Capability>,
    pub temporary_directory: PathBuf,
}

struct ArtifactEntry {
    generation: Generation,
    artifact: Arc<Artifact>,
}

struct State {
    scope: SingleScopeTracker,
    artifacts: BTreeMap<Id, ArtifactEntry>,
    writers: BTreeMap<Id, writer::WriterEntry>,
    current: Option<(Id, Generation, CurrentFile)>,
    audio: Option<audio::AudioSource>,
}

#[derive(Clone)]
enum CurrentFile {
    Pinned(Arc<PinnedFile>),
    Path(PathBuf),
}

struct Shared {
    network: NetworkGrant,
    ledger: Ledger,
    capabilities: BTreeSet<Capability>,
    temp_dir: PathBuf,
    _standalone_cleaner: Option<ArtifactCleaner>,
    cleaner: CleanerQueue,
    root: Mutex<Option<Arc<TempRoot>>>,
}

struct Inner {
    shared: Arc<Shared>,
    state: Mutex<State>,
    activity: Activity,
}

#[derive(Clone)]
pub(crate) struct FileExecutor(Arc<Inner>);

impl FileExecutor {
    pub(crate) fn with_cleaner(setup: FileSetup, cleaner: CleanerQueue) -> Result<Self, ErrorCode> {
        Ok(Self::from_shared(Arc::new(Shared {
            network: setup.network,
            ledger: setup.ledger,
            capabilities: setup.capabilities,
            temp_dir: setup.temporary_directory,
            _standalone_cleaner: None,
            cleaner,
            root: Mutex::new(None),
        })))
    }

    fn from_shared(shared: Arc<Shared>) -> Self {
        Self(Arc::new(Inner {
            shared,
            activity: Activity::default(),
            state: Mutex::new(State {
                scope: SingleScopeTracker::new(),
                artifacts: BTreeMap::new(),
                writers: BTreeMap::new(),
                current: None,
                audio: None,
            }),
        }))
    }

    /// Creates an isolated window-scoped executor sharing the installation's lazy `TempRoot`.
    pub(crate) fn for_window(&self) -> Self {
        Self::from_shared(self.0.shared.clone())
    }

    pub(crate) fn root_is_quiescent(&self) -> bool {
        self.0
            .shared
            .root
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|root| root.is_quiescent())
    }

    pub(super) fn temp_root(&self) -> Result<Arc<TempRoot>, ErrorCode> {
        let mut slot = self.0.shared.root.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = slot.as_ref() {
            return Ok(existing.clone());
        }
        let created = TempRoot::with_cleaner(
            &self.0.shared.temp_dir,
            self.0.shared.network.owner().into(),
            self.0.shared.ledger.clone(),
            self.0.shared.cleaner.clone(),
        )?;
        *slot = Some(created.clone());
        Ok(created)
    }

    /// The native player supplies its current local path; it is never serialized
    /// to the guest. Opening, identity checks and hashing run on the I/O pool.
    pub(crate) fn set_current_path(
        &self,
        media: Id,
        generation: Generation,
        path: Option<PathBuf>,
        audio_track: Option<i64>,
    ) -> Result<(), ErrorCode> {
        if !self.0.shared.capabilities.contains(&Capability::ReadState) {
            return Err(ErrorCode::Denied);
        }
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.scope.is_stopped()
            || state
                .scope
                .generation()
                .is_some_and(|g| !EventScope::MediaScoped.matches(g, generation))
        {
            return Err(ErrorCode::StaleHandle);
        }
        if path.as_ref().is_some_and(|p| !p.is_absolute()) {
            return Err(ErrorCode::Denied);
        }
        let replaced = audio::replace(&mut state.audio, media, path.as_ref(), audio_track);
        state.current = path.map(|p| (media, generation, CurrentFile::Path(p)));
        drop(state);
        if let Some(source) = replaced {
            source.cancel();
        }
        Ok(())
    }

    pub(super) fn bind(&self, context: &TaskContext) -> Result<(), ErrorCode> {
        if context.role != Role::Control || context.owner != self.0.shared.network.owner() {
            return Err(ErrorCode::Denied);
        }
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.scope.bind_with(
            context.instance_id,
            context.generation,
            &context.cancel,
            true,
            |cur, expected| EventScope::Exact.matches(cur, expected),
        )
    }

    fn artifact(&self, id: Id, generation: Generation) -> Result<Arc<Artifact>, ErrorCode> {
        let state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = state.artifacts.get(&id).ok_or(ErrorCode::StaleHandle)?;
        if entry.generation != generation {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(entry.artifact.clone())
    }

    pub(crate) fn approved_artifact(
        &self,
        owner: &str,
        id: Id,
        generation: Generation,
    ) -> Result<Arc<Artifact>, ErrorCode> {
        if owner != self.0.shared.network.owner() {
            return Err(ErrorCode::Denied);
        }
        self.artifact(id, generation)
    }

    pub(super) fn publish(
        &self,
        artifact: Arc<Artifact>,
        result: ArtifactResult,
        context: &TaskContext,
    ) -> Result<IoOutcome, ErrorCode> {
        self.bind(context)?;
        let value = serde_json::to_value(result).map_err(|_| ErrorCode::Internal)?;
        let id = artifact.id;
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.scope.is_stopped() || context.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if state.scope.generation() != Some(context.generation) {
            return Err(ErrorCode::StaleHandle);
        }
        state.artifacts.insert(
            id,
            ArtifactEntry {
                generation: context.generation,
                artifact,
            },
        );
        drop(state);
        let weak = Arc::downgrade(&self.0);
        Ok(IoOutcome::new(value, None).on_discard(move || {
            if let Some(inner) = weak.upgrade() {
                inner
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .artifacts
                    .remove(&id);
            }
        }))
    }
}

impl Executor for FileExecutor {
    fn prepare(
        &self,
        task: Task,
        blobs: &BTreeMap<u64, Arc<Blob>>,
        context: TaskContext,
    ) -> Result<Operation, ErrorCode> {
        self.bind(&context)?;
        if !task.authorized(&self.0.shared.capabilities) {
            return Err(ErrorCode::Denied);
        }
        let this = self.clone();
        let activity = self.0.activity.start();
        match task {
            Task::ArtifactBegin { format } => self.begin_artifact(format, context),
            Task::ArtifactWrite {
                handle,
                blob,
                finish,
            } => self.write_artifact(handle, blob, finish, blobs, context),
            Task::HashCurrentMedia { media, algorithm } => {
                let file = {
                    let state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
                    let (id, generation, file) = state.current.as_ref().ok_or(ErrorCode::Denied)?;
                    if *id != media
                        || !EventScope::MediaScoped.matches(*generation, context.generation)
                    {
                        return Err(ErrorCode::StaleHandle);
                    }
                    file.clone()
                };
                let lease = self.0.shared.ledger.reserve(
                    &context.owner,
                    &[(Resource::FileHash, 1), (Resource::HostBytes, 65536)],
                )?;
                Ok(Operation::blocking(move || {
                    let _activity = activity;
                    let _lease = lease;
                    this.bind(&context)?;
                    let file = match file {
                        CurrentFile::Pinned(file) => file,
                        CurrentFile::Path(path) => {
                            let pinned = Arc::new(PinnedFile::open(&path)?);
                            let mut state = this.0.state.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some((cur_id, cur_gen, cur_file)) = state.current.as_mut()
                                && *cur_id == media
                                && EventScope::MediaScoped.matches(*cur_gen, context.generation)
                            {
                                *cur_file = CurrentFile::Pinned(pinned.clone());
                            }
                            pinned
                        }
                    };
                    let hash = hash_media(&file, algorithm, &context.cancel, |_, _| {})?;
                    this.bind(&context)?;
                    Ok(IoOutcome::new(
                        serde_json::to_value(hash).map_err(|_| ErrorCode::Internal)?,
                        None,
                    ))
                }))
            }
            Task::ReadMediaAudio {
                media,
                track,
                start_ms,
                duration_ms,
            } => self.read_audio(media, track, start_ms.0, duration_ms, activity, context),
            Task::ArtifactRead {
                handle,
                offset,
                len,
            } => {
                if len == 0 || len as usize > CHUNK_LIMIT {
                    return Err(ErrorCode::RangeInvalid);
                }
                let artifact = self.artifact(handle, context.generation)?;
                let count = (len as u64).min(
                    artifact
                        .size()
                        .checked_sub(offset.0)
                        .ok_or(ErrorCode::RangeInvalid)?,
                ) as usize;
                let lease = self
                    .0
                    .shared
                    .ledger
                    .reserve(&context.owner, &[(Resource::HostBytes, count as u64)])?;
                Ok(Operation::blocking(move || {
                    let _activity = activity;
                    let _lease = lease;
                    this.bind(&context)?;
                    let mut bytes = vec![0; count];
                    let n = artifact.read_at(offset.0, &mut bytes, &context.cancel)?;
                    bytes.truncate(n);
                    let blob = Arc::new(Blob::new(&context.ledger, &context.owner, bytes)?);
                    Ok(IoOutcome::new(
                        serde_json::json!({"eof":offset.0+n as u64==artifact.size()}),
                        Some(blob),
                    ))
                }))
            }
            _ => Err(ErrorCode::Unsupported),
        }
    }

    fn close(&self, handle: u64) -> Result<(), ErrorCode> {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(writer) = state.writers.remove(&Id(handle)) {
            writer.cancel.cancel();
            return Ok(());
        }
        if state.artifacts.remove(&Id(handle)).is_some() {
            Ok(())
        } else {
            Err(ErrorCode::StaleHandle)
        }
    }

    fn stop(&self) {
        let (stop_cancel, writers, audio) = {
            let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
            let stop_cancel = state.scope.stop();
            state.artifacts.clear();
            let writers = std::mem::take(&mut state.writers);
            state.current = None;
            (stop_cancel, writers, state.audio.take())
        };
        if let Some(source) = audio {
            source.cancel();
        }
        if let Some(cancel) = stop_cancel {
            cancel.cancel();
        }
        for writer in writers.values() {
            writer.cancel.cancel();
        }
    }

    fn generation_changed(&self, generation: Generation) {
        let (writers, audio) = {
            let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
            state.scope.set_generation(generation);
            state.artifacts.clear();
            let writers = std::mem::take(&mut state.writers);
            // Preserve `current` local file path across seek-only advances so
            // `Task::HashCurrentMedia` remains available without re-registering.
            let mut audio = None;
            if state.current.as_ref().is_some_and(|(_, cur_gen, _)| {
                !EventScope::MediaScoped.matches(*cur_gen, generation)
            }) {
                state.current = None;
                audio = state.audio.take();
            }
            (writers, audio)
        };
        if let Some(source) = audio {
            source.cancel();
        }
        for writer in writers.values() {
            writer.cancel.cancel();
        }
    }

    fn is_quiescent(&self) -> bool {
        self.0.activity.is_idle()
    }
}

#[cfg(test)]
mod tests {
    use super::{ArtifactCleaner, ErrorCode, FileExecutor, FileSetup, Mutex, Shared};
    use std::sync::Arc;

    impl FileExecutor {
        pub(crate) fn new(setup: FileSetup) -> Result<Self, ErrorCode> {
            let cleaner = ArtifactCleaner::new();
            let queue = cleaner.queue();
            Ok(Self::from_shared(Arc::new(Shared {
                network: setup.network,
                ledger: setup.ledger,
                capabilities: setup.capabilities,
                temp_dir: setup.temporary_directory,
                _standalone_cleaner: Some(cleaner),
                cleaner: queue,
                root: Mutex::new(None),
            })))
        }
    }
}
