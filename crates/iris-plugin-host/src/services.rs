//! Control-store services are composed once per installation and share underlying
//! storage, auth, and lazy artifact temp-root services across host windows.
use super::{
    actor::{Executor, Operation, TaskContext},
    auth::{AuthExecutor, BrowserOpen},
    diagnostics::{DiagnosticsStore, PluginLifecycleTelemetry},
    engine::RuntimeEngine,
    files::{ArtifactCleaner, CleanerQueue, FileExecutor, FileSetup, LocalFiles},
    instance::Blob,
    ledger::{Ledger, Reservation, Resource},
    network::{NetworkExecutor, NetworkGrant},
    pool::IoPool,
    scope::{EventScope, WindowChangeOutcome, WindowScopeTracker},
    storage::{Storage, StorageExecutor},
};
use iris_api::v2::{Capability, ErrorCode, Generation, Id, Role, task::Task};
use iris_core::vault::CredentialVault;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub(crate) struct Resources {
    pub engine: RuntimeEngine,
    pub io: IoPool,
    pub ledger: Ledger,
    pub diagnostics: DiagnosticsStore,
    pub telemetry: Arc<PluginLifecycleTelemetry>,
    pub(crate) cleaner: ArtifactCleaner,
}

impl Resources {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn new() -> Result<Self, ErrorCode> {
        Self::with_telemetry(Arc::new(PluginLifecycleTelemetry::default()))
    }

    pub(crate) fn with_telemetry(
        telemetry: Arc<PluginLifecycleTelemetry>,
    ) -> Result<Self, ErrorCode> {
        Ok(Self {
            engine: RuntimeEngine::with_telemetry(telemetry.clone())?,
            io: IoPool::new()?,
            ledger: Ledger::default(),
            diagnostics: DiagnosticsStore::default(),
            telemetry,
            cleaner: ArtifactCleaner::new(),
        })
    }

    /// Drains pending artifact deletions within bounded retries/time and joins
    /// this host's cleanup worker within bounded timeout.
    pub(crate) fn shutdown(&self) {
        self.cleaner.shutdown();
    }
}

#[derive(Clone)]
pub(crate) struct Setup {
    pub resources: Resources,
    pub state_directory: PathBuf,
    pub temporary_directory: PathBuf,
    pub vault: CredentialVault,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

struct WindowScope {
    network: NetworkExecutor,
    files: FileExecutor,
    _lease: Reservation,
}

struct State {
    scopes: WindowScopeTracker<WindowScope>,
    retired: Vec<WindowScope>,
}

pub(crate) struct ControlServices {
    pub(crate) uploads: crate::selection::Uploads,
    owner: String,
    ledger: Ledger,
    network_grant: NetworkGrant,
    global_network: NetworkExecutor,
    global_files: FileExecutor,
    auth: AuthExecutor,
    storage: StorageExecutor,
    local_files: LocalFiles,
    state: Mutex<State>,
}

impl ControlServices {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        owner: String,
        ledger: Ledger,
        network_grant: NetworkGrant,
        storage: Arc<Storage>,
        capabilities: BTreeSet<Capability>,
        local_files: LocalFiles,
        temporary_directory: PathBuf,
        cleaner: CleanerQueue,
    ) -> Result<Self, ErrorCode> {
        let global_network =
            NetworkExecutor::new_control(network_grant.clone(), ledger.clone(), BTreeSet::new())?;
        let global_files = FileExecutor::with_cleaner(
            FileSetup {
                network: network_grant.clone(),
                ledger: ledger.clone(),
                capabilities: capabilities.clone(),
                temporary_directory,
            },
            cleaner,
        )?;
        let auth = AuthExecutor::new(
            network_grant.clone(),
            ledger.clone(),
            Arc::new(|_, _, _| Err(ErrorCode::Denied)),
        );
        let storage = StorageExecutor::new(storage, network_grant.clone(), capabilities)?;
        Ok(Self {
            owner,
            ledger,
            network_grant,
            uploads: Default::default(),
            global_network,
            global_files,
            auth,
            storage,
            local_files,
            state: Mutex::new(State {
                scopes: WindowScopeTracker::new(),
                retired: Vec::new(),
            }),
        })
    }

    pub(crate) fn open_window(
        &self,
        window: Id,
        generation: Generation,
        browser: BrowserOpen,
    ) -> Result<FileExecutor, ErrorCode> {
        if window.0 == 0 {
            return Err(ErrorCode::InvalidArgument);
        }
        let lease = self.ledger.reserve(
            &self.owner,
            &[(Resource::Handle, 1), (Resource::HostBytes, 4096)],
        )?;
        let network = NetworkExecutor::new_control(
            self.network_grant.for_video_window(),
            self.ledger.clone(),
            BTreeSet::new(),
        )?;
        let files = self.global_files.for_window();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Self::reap(&mut state);
        if state.scopes.is_stopped() {
            return Err(ErrorCode::Cancelled);
        }
        // Retired scopes continue to occupy capacity until all I/O exits.
        if state.retired.len() >= crate::MAX_PLUGIN_WINDOWS {
            return Err(ErrorCode::Backpressure);
        }
        state.scopes.open_window(
            window,
            generation,
            WindowScope {
                network,
                files: files.clone(),
                _lease: lease,
            },
        )?;
        drop(state);
        self.auth.open_window(window, generation, browser);
        self.storage.window_changed(window, Some(generation));
        Ok(files)
    }

    fn reap(state: &mut State) {
        state
            .retired
            .retain(|s| !s.network.is_quiescent() || !s.files.is_quiescent());
    }

    fn check_window_context(
        &self,
        window: Option<Id>,
        generation: Generation,
    ) -> Result<(), ErrorCode> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .scopes
            .check_window_scope(window, Some(generation), EventScope::ContextScoped)?;
        Ok(())
    }

    pub(crate) fn window_network_context(
        &self,
        window: Option<Id>,
        generation: Generation,
    ) -> Result<NetworkExecutor, ErrorCode> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match state.scopes.check_window_scope(
            window,
            Some(generation),
            EventScope::ContextScoped,
        )? {
            None => Ok(self.global_network.clone()),
            Some(scope) => Ok(scope.network.clone()),
        }
    }

    fn window_executors(
        &self,
        window: Option<Id>,
        generation: Option<Generation>,
    ) -> Result<(NetworkExecutor, FileExecutor), ErrorCode> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match state
            .scopes
            .check_window_scope(window, generation, EventScope::Exact)?
        {
            None => Ok((self.global_network.clone(), self.global_files.clone())),
            Some(scope) => Ok((scope.network.clone(), scope.files.clone())),
        }
    }
}

impl Executor for ControlServices {
    fn prepare(
        &self,
        task: Task,
        blobs: &BTreeMap<u64, Arc<Blob>>,
        context: TaskContext,
    ) -> Result<Operation, ErrorCode> {
        if context.owner != self.owner || context.role != Role::Control {
            return Err(ErrorCode::Denied);
        }
        match &task {
            Task::StateRead { .. }
            | Task::StateWrite { .. }
            | Task::StateList { .. }
            | Task::SecretRead { .. }
            | Task::SecretWrite { .. } => {
                self.check_window_context(context.window, context.generation)?;
                self.storage.prepare(task, blobs, context)
            }
            Task::ReadLocalFile { path } => {
                self.check_window_context(context.window, context.generation)?;
                self.local_files.read(path, context)
            }
            Task::BeginAuth { .. } | Task::OpenAuth { .. } => {
                self.check_window_context(context.window, context.generation)?;
                self.auth.prepare(task, blobs, context)
            }
            Task::HttpWriteSelection {
                handle,
                selection,
                invocation_id,
                finish,
            } => {
                let window = context.window.ok_or(ErrorCode::Denied)?;
                let network = self.window_network_context(Some(window), context.generation)?;
                let data = self.uploads.consume(*selection, window, *invocation_id)?;
                network.write_selection(*handle, data, *finish, context)
            }
            Task::OriginLookup { .. }
            | Task::HttpStart { .. }
            | Task::HttpRead { .. }
            | Task::HttpWrite { .. } => {
                let network = self.window_network_context(context.window, context.generation)?;
                network.prepare(task, blobs, context)
            }
            Task::WsConnect { .. }
            | Task::WsRead { .. }
            | Task::WsWrite { .. }
            | Task::TcpConnect { .. }
            | Task::TcpRead { .. }
            | Task::TcpWrite { .. } => {
                let (network, _) =
                    self.window_executors(context.window, Some(context.generation))?;
                network.prepare(task, blobs, context)
            }
            Task::HashCurrentMedia { .. }
            | Task::ReadMediaAudio { .. }
            | Task::ArtifactBegin { .. }
            | Task::ArtifactWrite { .. }
            | Task::ArtifactRead { .. } => {
                let (_, files) = self.window_executors(context.window, Some(context.generation))?;
                files.prepare(task, blobs, context)
            }
        }
    }

    fn close(&self, handle: u64) -> Result<(), ErrorCode> {
        self.close_in(None, handle)
    }

    fn close_in(&self, window: Option<Id>, handle: u64) -> Result<(), ErrorCode> {
        let (network, files) = self.window_executors(window, None)?;
        match network.close(handle) {
            Err(ErrorCode::StaleHandle) => {}
            result => return result,
        }
        match self.auth.close_in(window, handle) {
            Err(ErrorCode::StaleHandle) => {}
            result => return result,
        }
        files.close(handle)
    }

    fn window_changed(&self, window: Id, generation: Option<Generation>) {
        let (old_cancel, target) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match state
                .scopes
                .advance_or_close_window(window, generation, || None)
            {
                WindowChangeOutcome::Noop => return,
                WindowChangeOutcome::Advanced { old_cancel, .. } => {
                    let Some(entry) = state.scopes.get(window) else {
                        return;
                    };
                    (
                        old_cancel,
                        (entry.data.network.clone(), entry.data.files.clone()),
                    )
                }
                WindowChangeOutcome::Closed(entry) => {
                    let target = (entry.data.network.clone(), entry.data.files.clone());
                    let cancel = entry.cancel;
                    state.retired.push(entry.data);
                    (Some(cancel), target)
                }
            }
        };
        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }
        // Never run cancellation callbacks while holding the router lock.
        if let Some(generation) = generation {
            target.0.generation_changed(generation);
            target.1.generation_changed(generation);
        } else {
            target.0.stop();
            target.1.stop();
        }
        self.auth.window_changed(window, generation);
        self.storage.window_changed(window, generation);
    }

    fn generation_changed(&self, generation: Generation) {
        self.global_network.generation_changed(generation);
        self.global_files.generation_changed(generation);
        self.auth.generation_changed(generation);
        self.storage.generation_changed(generation);
    }

    fn stop(&self) {
        let (global_cancel, scope_cancels, scopes): (_, Vec<_>, Vec<_>) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some((global_cancel, active)) = state.scopes.stop() else {
                return;
            };
            let mut cancels = Vec::with_capacity(active.len());
            for (_, entry) in active {
                cancels.push(entry.cancel);
                state.retired.push(entry.data);
            }
            let scopes = state
                .retired
                .iter()
                .map(|s| (s.network.clone(), s.files.clone()))
                .collect();
            (global_cancel, cancels, scopes)
        };
        global_cancel.cancel();
        for cancel in scope_cancels {
            cancel.cancel();
        }
        self.global_network.stop();
        self.global_files.stop();
        self.auth.stop();
        self.storage.stop();
        for (network, files) in scopes {
            network.stop();
            files.stop();
        }
    }

    fn is_quiescent(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Self::reap(&mut state);
        self.global_network.is_quiescent()
            && self.global_files.is_quiescent()
            && self.global_files.root_is_quiescent()
            && self.auth.is_quiescent()
            && self.storage.is_quiescent()
            && self.local_files.is_quiescent()
            && state
                .scopes
                .values()
                .all(|s| s.data.network.is_quiescent() && s.data.files.is_quiescent())
            && state
                .retired
                .iter()
                .all(|s| s.network.is_quiescent() && s.files.is_quiescent())
    }
}

impl Drop for ControlServices {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests;
