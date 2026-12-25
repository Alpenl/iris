use super::{Binding, Commands, PluginStatus, RuntimeDependency, RuntimeState, SourceSnapshot};
use crate::{
    actor::Status,
    diagnostics::PluginLifecycleTelemetry,
    installation::{Installed, UpdateCommitState},
    instance::Blob,
    package::ValidatedWorkbenchBundle,
    requests::RequestTicket,
    runtime::Control,
};
use iris_api::v2::{ErrorCode, Generation, HostEvent, Id, SourceEntrySummary};
use iris_base::rt::CancelToken;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub(super) struct PendingSend {
    pub queue_revision: u64,
    pub(super) media_trigger: Option<super::MediaTrigger>,
    pub window: Id,
    pub event: HostEvent<serde_json::Value>,
    pub generation: Generation,
    pub request: Option<Arc<RequestTicket>>,
    pub origin: crate::hub::EventOrigin,
    pub attachment: Option<(Id, Arc<Blob>)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FailureKind {
    #[default]
    Hard,
    InitRetryable,
    RuntimeAutoPaused,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FaultState {
    #[default]
    Clear,
    Suspended {
        consecutive_init_failures: u32,
        last_error: Option<i32>,
    },
    Failed {
        code: ErrorCode,
        kind: FailureKind,
    },
}

impl FaultState {
    pub(super) fn is_suspended(self) -> bool {
        matches!(self, Self::Suspended { .. })
    }

    pub(super) fn is_runtime_auto_paused(self) -> bool {
        matches!(
            self,
            Self::Failed {
                kind: FailureKind::RuntimeAutoPaused,
                ..
            }
        )
    }

    pub(super) fn failure_code(self) -> Option<ErrorCode> {
        match self {
            Self::Failed { code, .. } => Some(code),
            Self::Clear | Self::Suspended { .. } => None,
        }
    }

    pub(super) fn blocks_auto_start(self) -> bool {
        !matches!(self, Self::Clear)
    }

    pub(super) fn clear_if_retryable(&mut self) {
        if matches!(
            self,
            Self::Failed {
                kind: FailureKind::InitRetryable,
                ..
            }
        ) {
            *self = Self::Clear;
        }
    }

    pub(super) fn clear_non_suspended(&mut self) {
        if !self.is_suspended() {
            *self = Self::Clear;
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) enum StandbyState {
    #[default]
    Active,
    Standby {
        since: Instant,
        since_ms: u64,
        missed_windows: BTreeSet<Id>,
    },
}

impl StandbyState {
    pub(super) fn is_standby(&self) -> bool {
        matches!(self, Self::Standby { .. })
    }

    pub(super) fn since(&self) -> Option<(Instant, u64)> {
        match self {
            Self::Active => None,
            Self::Standby {
                since, since_ms, ..
            } => Some((*since, *since_ms)),
        }
    }

    pub(super) fn enter(&mut self, telemetry: &PluginLifecycleTelemetry) -> bool {
        if matches!(self, Self::Standby { .. }) {
            return false;
        }
        *self = Self::Standby {
            since: Instant::now(),
            since_ms: now_ms(),
            missed_windows: BTreeSet::new(),
        };
        telemetry.inc_standby_instances();
        true
    }

    pub(super) fn mark_missed_snapshot(&mut self, window: Id) {
        if let Self::Standby { missed_windows, .. } = self {
            missed_windows.insert(window);
        }
    }

    pub(super) fn remove_window(&mut self, window: Id) {
        if let Self::Standby { missed_windows, .. } = self {
            missed_windows.remove(&window);
        }
    }

    /// Transitions to `Active`, decrementing telemetry when leaving standby.
    /// Returns `(was_standby, missed_windows)`.
    pub(super) fn leave(&mut self, telemetry: &PluginLifecycleTelemetry) -> (bool, BTreeSet<Id>) {
        match std::mem::replace(self, Self::Active) {
            Self::Active => (false, BTreeSet::new()),
            Self::Standby { missed_windows, .. } => {
                telemetry.dec_standby_instances();
                (true, missed_windows)
            }
        }
    }
}

pub(super) struct PendingUninstall {
    pub window: Id,
    pub keep_data: bool,
    // Transferred to the disk job only after every writer has stopped.
    pub record: Option<Installed>,
}

pub(super) struct RunningRuntime {
    pub control: Control,
    pub binding: Option<Arc<Binding>>,
    pub sources: Option<Arc<SourceSnapshot>>,
    pub init_confirmed: bool,
    pub standby: StandbyState,
}

#[derive(Default)]
pub(super) enum RuntimeSlot {
    #[default]
    Idle,
    Loading {
        ticket: Id,
        cancel: CancelToken,
    },
    Running(Box<RunningRuntime>),
}

#[derive(Default)]
pub(super) struct PluginWindows {
    pub want: BTreeSet<Id>,
    pub ui: BTreeSet<Id>,
    pub attached: BTreeSet<Id>,
    pub pending_sends: VecDeque<PendingSend>,
    pub global_updates: Vec<Commands>,
    pub in_flight_transfers: usize,
}

pub(super) struct Plugin {
    pub record: Result<Installed, ErrorCode>,
    pub manifest: Option<Arc<iris_api::v2::Manifest>>,
    pub workbench: Option<Arc<ValidatedWorkbenchBundle>>,
    pub source_summaries: BTreeMap<String, Vec<SourceEntrySummary>>,
    pub enabled: bool,
    pub restart: bool,
    pub fault: FaultState,
    pub uninstalling: Option<PendingUninstall>,
    pub runtime: RuntimeSlot,
    pub windows: PluginWindows,
}

impl Plugin {
    pub(super) fn new(
        record: Result<Installed, ErrorCode>,
        manifest: Option<Arc<iris_api::v2::Manifest>>,
        workbench: Option<Arc<ValidatedWorkbenchBundle>>,
        source_summaries: BTreeMap<String, Vec<SourceEntrySummary>>,
        enabled: bool,
        fault: FaultState,
    ) -> Self {
        let is_declarative = manifest.as_ref().is_some_and(|m| m.entry.is_none());
        Self {
            record,
            manifest,
            workbench,
            source_summaries,
            enabled,
            restart: enabled && is_declarative && !fault.blocks_auto_start(),
            fault,
            uninstalling: None,
            runtime: RuntimeSlot::Idle,
            windows: PluginWindows::default(),
        }
    }

    pub(super) fn is_uninstalling(&self) -> bool {
        self.uninstalling.is_some()
    }

    pub(crate) fn is_declarative(&self) -> bool {
        self.manifest.as_ref().is_some_and(|m| m.entry.is_none())
    }

    pub(super) fn running(&self) -> Option<&RunningRuntime> {
        match &self.runtime {
            RuntimeSlot::Running(running) => Some(running),
            RuntimeSlot::Idle | RuntimeSlot::Loading { .. } => None,
        }
    }

    pub(super) fn running_mut(&mut self) -> Option<&mut RunningRuntime> {
        match &mut self.runtime {
            RuntimeSlot::Running(running) => Some(running),
            RuntimeSlot::Idle | RuntimeSlot::Loading { .. } => None,
        }
    }

    pub(super) fn control(&self) -> Option<&Control> {
        self.running().map(|r| &r.control)
    }

    pub(super) fn control_mut(&mut self) -> Option<&mut Control> {
        self.running_mut().map(|r| &mut r.control)
    }

    pub(super) fn binding(&self) -> Option<&Arc<Binding>> {
        self.running().and_then(|r| r.binding.as_ref())
    }

    pub(super) fn sources(&self) -> Option<&Arc<SourceSnapshot>> {
        self.running().and_then(|r| r.sources.as_ref())
    }

    pub(super) fn is_loading(&self) -> bool {
        matches!(self.runtime, RuntimeSlot::Loading { .. })
    }

    pub(super) fn is_idle(&self) -> bool {
        matches!(self.runtime, RuntimeSlot::Idle)
    }

    pub(super) fn init_confirmed(&self) -> bool {
        self.running().is_some_and(|r| r.init_confirmed)
    }

    pub(super) fn standby_since(&self) -> Option<(Instant, u64)> {
        self.running().and_then(|r| r.standby.since())
    }

    pub(crate) fn clear_standby(
        &mut self,
        telemetry: &PluginLifecycleTelemetry,
    ) -> (bool, BTreeSet<Id>) {
        self.running_mut()
            .map_or((false, BTreeSet::new()), |r| r.standby.leave(telemetry))
    }

    pub(crate) fn stop_with_telemetry(&mut self, telemetry: &PluginLifecycleTelemetry) {
        match &mut self.runtime {
            RuntimeSlot::Idle => {}
            RuntimeSlot::Loading { cancel, .. } => {
                cancel.cancel();
            }
            RuntimeSlot::Running(running) => {
                running.standby.leave(telemetry);
                if let Some(binding) = running.binding.take() {
                    binding.revoked.cancel();
                }
                running.control.stop();
                running.sources = None;
                running.init_confirmed = false;
            }
        }
        self.windows.attached.clear();
        self.windows.want.clear();
        self.windows.ui.clear();
        self.windows.pending_sends.clear();
        self.windows.global_updates.clear();
    }

    pub(super) fn stop_and_retire(
        &mut self,
        telemetry: &PluginLifecycleTelemetry,
        retiring: &mut Vec<Control>,
    ) {
        self.stop_with_telemetry(telemetry);
        match std::mem::replace(&mut self.runtime, RuntimeSlot::Idle) {
            RuntimeSlot::Idle | RuntimeSlot::Loading { .. } => {}
            RuntimeSlot::Running(running) => {
                if !running.control.is_quiescent() {
                    retiring.push(running.control);
                }
            }
        }
    }

    pub(super) fn reap_quiescent_control(&mut self, has_window: bool) -> bool {
        // The actor publishes Stopping during cleanup, then its final status,
        // then done (Release). Read done (Acquire) before deciding whether the
        // status permits reaping. Otherwise a trap can look like a normal stop
        // and disappear before the hub records the fault or suspends retries.
        if self.control().is_some_and(Control::is_quiescent) && self.wants_control_reap(has_window)
        {
            if let Some(binding) = self.binding() {
                binding.revoked.cancel();
            }
            self.runtime = RuntimeSlot::Idle;
            return true;
        }
        false
    }

    pub(crate) fn wants_control_reap(&self, has_window: bool) -> bool {
        let Some(running) = self.running() else {
            return false;
        };
        let status = running.control.status();
        !matches!(status, Status::Ready | Status::Initializing)
            && (matches!(status, Status::Stopping | Status::Stopped)
                || running.binding.as_ref().is_none_or(|b| !b.is_live())
                || self.is_uninstalling()
                || self.restart
                || !self.enabled
                || !has_window)
    }

    pub(super) fn derive_states(
        &self,
        dependency: RuntimeDependency,
    ) -> (PluginStatus, RuntimeState) {
        if self.is_uninstalling() {
            return (PluginStatus::Stopping, RuntimeState::Disabled);
        }
        if !self.enabled {
            return (PluginStatus::Disabled, RuntimeState::Disabled);
        }
        if let Some(states) = derive_fault_states(self.fault) {
            return states;
        }
        match &self.runtime {
            RuntimeSlot::Idle => (PluginStatus::Dormant, RuntimeState::Dormant),
            RuntimeSlot::Loading { .. } => (PluginStatus::Loading, RuntimeState::Loading),
            RuntimeSlot::Running(running) => derive_running_states(running, dependency),
        }
    }
}

fn derive_fault_states(fault: FaultState) -> Option<(PluginStatus, RuntimeState)> {
    match fault {
        FaultState::Clear => None,
        FaultState::Suspended {
            consecutive_init_failures,
            last_error,
        } => Some((
            PluginStatus::FaultSuspended,
            RuntimeState::FaultSuspended {
                consecutive_init_failures,
                last_error,
            },
        )),
        FaultState::Failed { code, .. } => Some((
            PluginStatus::Failed(code),
            RuntimeState::SecurityBlocked { code },
        )),
    }
}

fn derive_running_states(
    running: &RunningRuntime,
    dependency: RuntimeDependency,
) -> (PluginStatus, RuntimeState) {
    let control = &running.control;
    let control_status = control.status();
    let awaiting_first_use = control.has_wasm()
        && control.installed().commit_state == UpdateCommitState::PendingFirstUse
        && !running.init_confirmed;
    let status = match control_status {
        Status::Initializing => PluginStatus::Loading,
        Status::Ready if awaiting_first_use => PluginStatus::Loading,
        Status::Ready => PluginStatus::Ready,
        Status::Stopping => PluginStatus::Stopping,
        Status::Stopped => PluginStatus::Dormant,
        Status::Failed(error) => PluginStatus::Failed(error),
    };
    let runtime_state = if !control.has_wasm() {
        match control_status {
            Status::Initializing => RuntimeState::Loading,
            Status::Ready => RuntimeState::DeclarativeApplied,
            Status::Stopping | Status::Stopped => RuntimeState::Dormant,
            Status::Failed(code) => RuntimeState::SecurityBlocked { code },
        }
    } else {
        derive_wasm_runtime_state(
            control_status,
            awaiting_first_use,
            &running.standby,
            dependency,
        )
    };
    (status, runtime_state)
}

fn derive_wasm_runtime_state(
    control_status: Status,
    awaiting_first_use: bool,
    standby: &StandbyState,
    dependency: RuntimeDependency,
) -> RuntimeState {
    match control_status {
        Status::Initializing => RuntimeState::Loading,
        Status::Ready if awaiting_first_use => RuntimeState::Loading,
        Status::Ready => match standby.since() {
            Some((_, since_ms)) => RuntimeState::Standby { since_ms },
            None => RuntimeState::Running {
                reasons: dependency.reasons(),
            },
        },
        Status::Stopping | Status::Stopped => RuntimeState::Dormant,
        Status::Failed(code) => RuntimeState::SecurityBlocked { code },
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
