//! Background-only execution of a verified control command. The application
//! owns the worker and timer. Successful replies still have to pass through
//! the original Runtime::finish before any UI effect is permitted.
mod guest;
mod imports;
mod memory;
mod viewer;
pub(crate) use viewer::ViewerWork;

use crate::{
    grants::{Binding, Scope},
    install::{
        InstallError, InstalledPackage, ReleaseVerifier, VerifiedSource, read_zip_entry_exact,
    },
    manifest::{ManifestIndex, Registration},
    runtime::{
        Completion, Invocation, PHOTO_COMPARE, Runtime, Subscription, declares_panel,
        panel_requested,
    },
};
use guest::{Gate, Guest, State};
use iris_api::{
    WASM_LIMIT,
    v2::{
        COMMAND_LIMIT, Capability, ErrorCode, Generation, HostCommand, HostEvent, Id,
        MESSAGE_LIMIT, Reply,
    },
};
use iris_base::{bounded_json, rt::CancelToken};
use std::{collections::BTreeSet, io::Cursor};
use wasmtime::{Config, Engine, InstancePre, Linker, OptLevel};
use zip::ZipArchive;

/// Call tick from the existing timer, including while the guest is busy.
/// Fuel is an independent upper bound if the timer stops.
#[derive(Clone)]
pub struct Ticker {
    engine: Engine,
    stop: CancelToken,
}

impl Ticker {
    pub fn tick(&self) {
        self.engine.increment_epoch();
    }

    pub fn stop(&self) {
        self.stop.cancel();
        self.tick();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Control,
    PreviewNotifications,
    HostPanel,
    Viewer,
}

/// At most one compiled image and control store. A preview never borrows
/// mutable guest state from an earlier command or retains state afterwards.
struct Active {
    worker: CancelToken,
    owner: Registration,
    scope: Scope,
    source: VerifiedSource,
    digest: [u8; 32],
    code: InstancePre<State>,
    control: Option<(Binding, Guest)>,
}

impl Active {
    fn matches(&self, package: &InstalledPackage, scope: Scope) -> bool {
        self.scope == scope && self.source == *package.source() && self.digest == package.sha256()
    }
}

pub struct Executor {
    timer: Ticker,
    linker: Linker<State>,
    active: Option<Active>,
}

impl Executor {
    /// Cranelift emits Pulley bytecode. There is no native-code fallback.
    pub fn new() -> Result<Self, ErrorCode> {
        let mut config = Config::new();
        config
            .target("pulley64")
            .map_err(|_| ErrorCode::Unsupported)?
            .cranelift_opt_level(OptLevel::None)
            .consume_fuel(true)
            .epoch_interruption(true)
            .wasm_multi_memory(false)
            .wasm_memory64(false)
            .wasm_shared_everything_threads(false)
            .wasm_relaxed_simd(false)
            .max_wasm_stack(512 << 10);
        let engine = Engine::new(&config).map_err(|_| ErrorCode::Internal)?;
        if !engine.is_pulley() {
            return Err(ErrorCode::Unsupported);
        }
        let linker = imports::linker(&engine)?;
        Ok(Self {
            timer: Ticker {
                engine,
                stop: CancelToken::new(),
            },
            linker,
            active: None,
        })
    }

    pub fn ticker(&self) -> Ticker {
        self.timer.clone()
    }

    pub fn shutdown(&mut self) {
        self.timer.stop();
        self.active = None;
    }

    pub fn execute(
        &mut self,
        package: &InstalledPackage,
        trust: &impl ReleaseVerifier,
        invocation: Invocation,
    ) -> Completion {
        self.dispatch(package, trust, invocation, Mode::Control)
    }

    /// Consume at most one bounded event on a previously activated control
    /// store. Background worker only. No guest can be created or reactivated
    /// by playback, and an event cannot authorize even a notification.
    pub fn deliver_playback(
        &mut self,
        package: &InstalledPackage,
        trust: &impl ReleaseVerifier,
        runtime: &mut Runtime,
        index: &ManifestIndex,
        current: Scope,
        subscription: &Subscription,
    ) -> Result<bool, ErrorCode> {
        let active = self.active.as_mut().ok_or(ErrorCode::Denied)?;
        if !active.matches(package, current) || !package.matches_registration(&active.owner) {
            return Err(ErrorCode::StaleHandle);
        }
        let (binding, guest) = active.control.as_mut().ok_or(ErrorCode::Denied)?;
        if binding.access().capability != Capability::ReadState {
            return Err(ErrorCode::Denied);
        }
        let mut attempted = false;
        let result = runtime.deliver_playback(
            index,
            current,
            subscription,
            binding,
            &active.worker,
            |lease, generation, event| {
                attempted = true;
                let input = playback_window(current, generation, event)?;
                package.verify(trust).map_err(|_| ErrorCode::Denied)?;
                guest.rearm(Gate::new(lease, &self.timer))?;
                let bytes = guest.invoke(&input)?;
                package.verify(trust).map_err(|_| ErrorCode::Denied)?;
                response(bytes, package, Mode::Control, Capability::ReadState, None)
                    .map(|(reply, _)| reply)
            },
        );
        if attempted && result.is_err() {
            self.active = None;
        }
        result
    }

    /// Explicit offline preview. Only notification commands can be shown.
    /// No overlay, sidebar, status, persistence or service action is applied.
    pub fn preview_notifications(
        &mut self,
        package: &InstalledPackage,
        trust: &impl ReleaseVerifier,
        invocation: Invocation,
    ) -> Completion {
        self.dispatch(package, trust, invocation, Mode::PreviewNotifications)
    }

    /// A fresh instance receives one Window/Command, with no media snapshot.
    /// A successful response requests a host panel, never guest controls.
    pub(crate) fn open_panel(
        &mut self,
        package: &InstalledPackage,
        trust: &impl ReleaseVerifier,
        invocation: Invocation,
    ) -> Completion {
        self.dispatch(package, trust, invocation, Mode::HostPanel)
    }

    fn dispatch(
        &mut self,
        package: &InstalledPackage,
        trust: &impl ReleaseVerifier,
        invocation: Invocation,
        mode: Mode,
    ) -> Completion {
        invocation.exchange(|job, event| {
            let result = self.run(package, trust, job, event, mode);
            if result.is_err() {
                self.active = None;
            }
            result
        })
    }

    fn run(
        &mut self,
        package: &InstalledPackage,
        trust: &impl ReleaseVerifier,
        job: &Invocation,
        event: HostEvent<()>,
        mode: Mode,
    ) -> Result<Vec<u8>, ErrorCode> {
        let input = request(package, job, event, mode)?;
        self.prepare(package, trust, job)?;
        let active = self.active.as_mut().ok_or(ErrorCode::Internal)?;
        let gate = Gate::new(job.call(), &self.timer);
        let mut guest = match active.control.take() {
            Some((binding, mut guest))
                if mode == Mode::Control && binding.same_grant(job.binding()) =>
            {
                guest.rearm(gate)?;
                guest
            }
            _ => Guest::open(&self.timer.engine, &active.code, gate, mode)?,
        };
        let bytes = guest.invoke(&input)?;
        self.check(package, trust, job)?;
        let (reply, retain) = response(bytes, package, mode, job.capability(), job.command_id())?;
        if retain && let Some(active) = &mut self.active {
            active.control = Some((job.binding().clone(), guest));
        }
        Ok(reply)
    }

    fn prepare(
        &mut self,
        package: &InstalledPackage,
        trust: &impl ReleaseVerifier,
        job: &Invocation,
    ) -> Result<(), ErrorCode> {
        self.check(package, trust, job)?;
        let worker = job.call().worker();
        if self
            .active
            .as_ref()
            .is_some_and(|a| !a.worker.same_token(worker))
        {
            self.active = None;
        }
        if let Some(active) = &self.active {
            if active.owner != *job.registration() || !active.matches(package, job.scope()) {
                return Err(ErrorCode::StaleHandle);
            }
        } else {
            let wasm = entry(package)?;
            self.check(package, trust, job)?;
            // Compilation is synchronous and cannot be interrupted by epochs.
            // Recheck both tokens, absolute deadline and release before use.
            let code = guest::compile_with_linker(&self.linker, &self.timer.engine, &wasm)?;
            self.check(package, trust, job)?;
            self.active = Some(Active {
                worker: worker.clone(),
                owner: job.registration().clone(),
                scope: job.scope(),
                source: package.source().clone(),
                digest: package.sha256(),
                code,
                control: None,
            });
        }
        Ok(())
    }

    fn check(
        &self,
        package: &InstalledPackage,
        trust: &impl ReleaseVerifier,
        job: &Invocation,
    ) -> Result<(), ErrorCode> {
        if self.timer.stop.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        job.check()?;
        package.verify(trust).map_err(|_| ErrorCode::Denied)
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn request(
    package: &InstalledPackage,
    job: &Invocation,
    event: HostEvent<()>,
    mode: Mode,
) -> Result<Vec<u8>, ErrorCode> {
    let manifest = package.manifest();
    if !package.matches_registration(job.registration()) || !job.manifest_matches(package) {
        return Err(ErrorCode::StaleHandle);
    }
    let HostEvent::Command { id, snapshot: None } = &event else {
        return Err(ErrorCode::Unsupported);
    };
    if manifest.entry.as_deref() != Some("plugin.wasm")
        || job.command_id() != Some(id.as_str())
        || !manifest.commands.iter().any(|c| c.id == *id)
    {
        return Err(ErrorCode::Unsupported);
    }
    let allowed = match mode {
        Mode::Control => true,
        Mode::PreviewNotifications => job.capability() == Capability::Notifications,
        Mode::HostPanel => match job.capability() {
            Capability::UiModal => id == PHOTO_COMPARE,
            Capability::UiDockPanel => declares_panel(manifest, id),
            _ => false,
        },
        Mode::Viewer => false,
    };
    if !allowed || !manifest.permissions.contains(&job.capability()) {
        return Err(ErrorCode::Denied);
    }
    window(job.scope(), event)
}

fn playback_window(
    scope: Scope,
    feed_generation: Generation,
    event: HostEvent<()>,
) -> Result<Vec<u8>, ErrorCode> {
    let generation = match &event {
        HostEvent::StateChanged { generation, .. }
        | HostEvent::Tick { generation, .. }
        | HostEvent::Seeked { generation, .. }
        | HostEvent::MediaEnded { generation }
        | HostEvent::MediaClosed { generation } => *generation,
        HostEvent::QueueChanged { .. } => feed_generation,
        _ => return Err(ErrorCode::Denied),
    };
    let Scope::Normal {
        window,
        view,
        media,
        ..
    } = scope
    else {
        return Err(ErrorCode::Denied);
    };
    if generation.media != Id(media) || generation.context != Id(view) {
        return Err(ErrorCode::StaleHandle);
    }
    envelope(window, generation, event)
}

fn window(scope: Scope, event: HostEvent<()>) -> Result<Vec<u8>, ErrorCode> {
    let Scope::Normal {
        window,
        view,
        media,
        ..
    } = scope
    else {
        return Err(ErrorCode::Denied);
    };
    envelope(
        window,
        Generation {
            media: Id(media),
            context: Id(view),
            ..Generation::default()
        },
        event,
    )
}

fn envelope(
    window: u64,
    generation: Generation,
    event: HostEvent<()>,
) -> Result<Vec<u8>, ErrorCode> {
    let message = HostEvent::Window {
        window: Id(window),
        generation,
        body: Box::new(event),
    };
    bounded_json::encode(&message, MESSAGE_LIMIT).map_err(|_| ErrorCode::QuotaExceeded)
}

/// The installer has checked all archive paths, methods, CRCs and uniqueness.
/// Reopen the same immutable bytes, never a path or plugin-supplied locator.
fn entry(package: &InstalledPackage) -> Result<Vec<u8>, ErrorCode> {
    let mut archive = ZipArchive::new(Cursor::new(package.archive_bytes()))
        .map_err(|_| ErrorCode::InvalidArgument)?;
    let mut file = archive
        .by_name("plugin.wasm")
        .map_err(|_| ErrorCode::InvalidArgument)?;
    read_zip_entry_exact(&mut file, WASM_LIMIT).map_err(|err| match err {
        InstallError::Limit => ErrorCode::QuotaExceeded,
        _ => ErrorCode::InvalidArgument,
    })
}

pub(super) fn decode_reply_commands(bytes: &[u8]) -> Result<Option<Vec<HostCommand>>, ErrorCode> {
    let reply: Reply<HostCommand> =
        bounded_json::decode_exact(bytes, MESSAGE_LIMIT).map_err(|_| ErrorCode::InvalidArgument)?;
    match reply {
        Reply::Error { error } => {
            if error.message.len() > 1024 || ErrorCode::from_i32(error.code).is_none() {
                return Err(ErrorCode::InvalidArgument);
            }
            Ok(None)
        }
        Reply::Ok { ok } => Ok(Some(ok)),
    }
}

fn response(
    bytes: Vec<u8>,
    package: &InstalledPackage,
    mode: Mode,
    authority: Capability,
    command_id: Option<&str>,
) -> Result<(Vec<u8>, bool), ErrorCode> {
    let Some(commands) = decode_reply_commands(&bytes)? else {
        // Preserve the wire error. Guest errors cannot claim transport failure.
        return Ok((bytes, false));
    };
    if commands.len() > COMMAND_LIMIT {
        return Err(ErrorCode::QuotaExceeded);
    }
    let declared: BTreeSet<_> = package.manifest().permissions.iter().copied().collect();
    if mode == Mode::HostPanel {
        if !declared.contains(&authority) || !panel_requested(authority, command_id, &commands) {
            return Err(ErrorCode::Denied);
        }
        return Ok((bytes, false));
    }
    let mut notices = Vec::new();
    for command in commands {
        if !command.authorized(&declared) {
            return Err(ErrorCode::Denied);
        }
        match command {
            HostCommand::ShowToast { .. } | HostCommand::ShowOsd { .. }
                if authority == Capability::Notifications =>
            {
                notices.push(command)
            }
            HostCommand::SetOverlay { .. }
            | HostCommand::SetSidebar { .. }
            | HostCommand::SetStatuses { .. }
            | HostCommand::FocusSidebar { .. }
                if mode == Mode::PreviewNotifications => {}
            _ => return Err(ErrorCode::Denied),
        }
    }
    if mode == Mode::Control {
        return Ok((bytes, true));
    }
    if notices.is_empty() {
        return Err(ErrorCode::Unsupported);
    }
    bounded_json::encode(&Reply::Ok { ok: notices }, MESSAGE_LIMIT)
        .map(|bytes| (bytes, false))
        .map_err(|_| ErrorCode::QuotaExceeded)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::{test_exchange, test_module};
