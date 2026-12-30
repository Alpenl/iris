//! One serial worker per active grant holder, never per catalog entry.
//! The epoch clock also releases waiters while another invocation is busy.
use super::{
    Action, CAPACITY, ErrorCode, Job, Mode, Ready, SelectedRelease, Session, SessionId, Ticket,
    WasmJob,
    script::{ScriptAction, ScriptJob, ScriptReady},
};
use crate::{
    Capability,
    manifest::PackageEntry,
    script::{
        Limits, MediaStateKey, PermissionGrant, ScriptCallContext, ScriptExecutor,
        ScriptRuntimeError,
    },
    wasm::{Executor, Ticker},
};
use async_channel::{Receiver, Sender};
use iris_api::v2::{HostCommand, Id, MESSAGE_LIMIT, Reply, ViewerResult};
use iris_base::{
    bounded_json,
    rt::{CancelToken, ThreadRole, spawn_thread, spawn_thread_named},
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

const IDLE: Duration = Duration::from_secs(30);
const EPOCH: Duration = Duration::from_millis(10);

pub(super) struct Lane {
    identity: SessionId,
    selected: SelectedRelease,
    window_id: u64,
    script_closed: Arc<AtomicBool>,
    clock: Arc<Clock>,
    timer: JoinHandle<()>,
    control: JoinHandle<()>,
}

impl Lane {
    pub(super) fn start(
        identity: SessionId,
        selected: SelectedRelease,
        window_id: u64,
        worker: CancelToken,
    ) -> Result<Self, ErrorCode> {
        let script_closed = Arc::new(AtomicBool::new(false));
        let (clock, receiver) = Clock::new(worker, script_closed.clone());
        let alarm = clock.clone();
        let timer = spawn_thread(ThreadRole::WasmEpochTimer, move || alarm.watch())
            .map_err(|_| ErrorCode::Internal)?;
        let commands = clock.clone();
        let closed = script_closed.clone();
        let control = spawn_thread_named(ThreadRole::PluginPoolWorker, "control", move || {
            commands.run(receiver, closed);
        })
        .map_err(|_| {
            clock.close();
            ErrorCode::Internal
        })?;
        Ok(Self {
            identity,
            selected,
            window_id,
            script_closed,
            clock,
            timer,
            control,
        })
    }

    // A previous receipt can disappear while the owner validates its next
    // action. Reserve under the timer's lock, without holding it across any
    // session operations (revocation callbacks may close the lane).
    pub(super) fn reserve(
        &self,
        session: &Session,
        selected: &SelectedRelease,
    ) -> Result<Option<Reservation>, ErrorCode> {
        if !self.identity.belongs_to(session) {
            return Ok(None);
        }
        let mut state = self.clock.lock();
        if self.clock.worker.is_cancelled() || self.clock.sender.is_closed() {
            return Ok(None);
        }
        if !self.selected.same_selection(selected) {
            return Err(ErrorCode::StaleHandle);
        }
        state.tickets.retain(outstanding);
        if state.reserved || state.tickets.len() >= CAPACITY {
            return Err(ErrorCode::Backpressure);
        }
        state.reserved = true;
        state.last = Instant::now();
        Ok(Some(Reservation(self.clock.clone())))
    }

    pub(super) fn matches_window(&self, window_id: u64) -> bool {
        self.window_id == window_id
    }

    pub(super) fn matches_plugin(&self, plugin_id: &str) -> bool {
        self.selected.id().eq_ignore_ascii_case(plugin_id)
    }

    pub(super) fn matches_worker(&self, worker: &CancelToken) -> bool {
        self.clock.worker.same_token(worker)
    }

    pub(super) fn finished(&self) -> bool {
        self.control.is_finished() && self.timer.is_finished()
    }

    pub(super) fn try_reap_idle(&self) -> bool {
        let mut state = self.clock.lock();
        state.tickets.retain(outstanding);
        let idle = !state.reserved && state.active.is_none() && state.tickets.is_empty();
        if idle && (self.clock.sender.is_closed() || (state.one_shot && !state.keep_alive)) {
            self.clock.sender.close();
            self.clock.wake.notify_all();
            return true;
        }
        false
    }

    pub(super) fn stop(&self) {
        self.script_closed.store(true, Ordering::Release);
        self.clock.worker.cancel();
        self.clock.close();
    }

    pub(super) fn join(self) -> Result<(), ErrorCode> {
        let worker = self.control.join();
        let timer = self.timer.join();
        worker.and(timer).map_err(|_| ErrorCode::Internal)
    }
}

pub(super) struct Reservation(Arc<Clock>);

impl Reservation {
    pub(super) fn push(self, job: Job) -> Result<(), ErrorCode> {
        let mut state = self.0.lock();
        if !job.ticket().worker.same_token(&self.0.worker) {
            return Err(ErrorCode::StaleHandle);
        }
        let ticket = Arc::downgrade(job.ticket());
        let one_shot = job.is_one_shot();
        if let Err(error) = self.0.sender.try_send(job) {
            drop(state);
            return Err(if error.is_full() {
                ErrorCode::Backpressure
            } else {
                ErrorCode::Cancelled
            });
        }
        state.tickets.push(ticket);
        state.one_shot = one_shot;
        state.last = Instant::now();
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.lock().reserved = false;
        self.0.wake.notify_one();
    }
}

struct Clock {
    sender: Sender<Job>,
    worker: CancelToken,
    script_closed: Arc<AtomicBool>,
    state: Mutex<State>,
    wake: Condvar,
}

struct State {
    tickets: Vec<Weak<Ticket>>,
    active: Option<(Arc<Ticket>, Option<Ticker>)>,
    reserved: bool,
    one_shot: bool,
    keep_alive: bool,
    last: Instant,
}

// A live unconsumed receipt still counts. Expiry alone cannot remove the
// ticket: the timer must also reach the operation and its linked readers.
fn outstanding(weak: &Weak<Ticket>) -> bool {
    weak.upgrade().is_some_and(|ticket| {
        !ticket.returned.load(Ordering::Acquire) || !ticket.cancel.is_cancelled()
    })
}

impl Clock {
    fn new(worker: CancelToken, script_closed: Arc<AtomicBool>) -> (Arc<Self>, Receiver<Job>) {
        let (sender, receiver) = async_channel::bounded(CAPACITY);
        let clock = Arc::new(Self {
            sender,
            worker,
            script_closed,
            state: Mutex::new(State {
                tickets: Vec::new(),
                active: None,
                reserved: false,
                one_shot: false,
                keep_alive: false,
                last: Instant::now(),
            }),
            wake: Condvar::new(),
        });
        (clock, receiver)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn close(&self) {
        self.script_closed.store(true, Ordering::Release);
        let _state = self.lock();
        self.sender.close();
        self.wake.notify_all();
    }

    fn watch(self: Arc<Self>) {
        let weak = Arc::downgrade(&self);
        let _registration = self.worker.register_callback(Arc::new(move || {
            if let Some(clock) = weak.upgrade() {
                clock.close();
            }
        }));
        loop {
            let mut state = self.lock();
            state.tickets.retain(outstanding);
            let idle = !state.reserved && state.tickets.is_empty() && state.active.is_none();
            let left = IDLE.saturating_sub(state.last.elapsed());
            // A displayed viewer page and a mounted host panel retain the
            // user's session, but neither retains a Wasm guest. A live script
            // panel retains its JS callbacks until explicitly closed/revoked.
            if self.worker.is_cancelled()
                || (idle && !state.keep_alive && (state.one_shot || left.is_zero()))
            {
                self.sender.close();
            }
            if self.sender.is_closed() {
                self.script_closed.store(true, Ordering::Release);
                let active = state.active.clone();
                let waiting = std::mem::take(&mut state.tickets);
                drop(state);
                if let Some((_, Some(ticker))) = active {
                    ticker.stop();
                }
                for ticket in waiting.iter().filter_map(Weak::upgrade) {
                    ticket.respond_error(ErrorCode::Cancelled);
                }
                return;
            }
            let wait_for = if idle {
                if state.keep_alive { IDLE } else { left }
            } else {
                EPOCH
            };
            let (state, _) = self
                .wake
                .wait_timeout(state, wait_for)
                .unwrap_or_else(PoisonError::into_inner);
            let active = state.active.clone();
            let pending: Vec<_> = state.tickets.iter().filter_map(Weak::upgrade).collect();
            drop(state);
            for ticket in pending {
                if let Err(error) = ticket.check() {
                    let expired_running = error == ErrorCode::Timeout
                        && self
                            .lock()
                            .active
                            .as_ref()
                            .is_some_and(|(current, _)| Arc::ptr_eq(&ticket, current));
                    if expired_running {
                        ticket.fault(error);
                    } else {
                        ticket.respond_error(error);
                    }
                    ticket.cancel.cancel();
                }
            }
            if let Some((_, Some(timer))) = active {
                timer.tick();
            }
        }
    }

    fn run(&self, receiver: Receiver<Job>, script_closed: Arc<AtomicBool>) {
        let mut executor = None;
        let mut script = ScriptExecutor::new(script_closed);
        while let Ok(job) = receiver.recv_blocking() {
            let ticket = job.ticket().clone();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match job {
                Job::Wasm(wasm_job) => {
                    let reply = self.invoke_wasm(*wasm_job, &mut executor, &mut script);
                    {
                        let mut state = self.lock();
                        state.active = None;
                        state.last = Instant::now();
                    }
                    ticket.returned.store(true, Ordering::Release);
                    ticket.respond_wasm(reply);
                    false
                }
                Job::Script(script_job) => self.invoke_script(*script_job, &mut script),
            }));
            {
                let mut state = self.lock();
                state.active = None;
                state.last = Instant::now();
            }
            match outcome {
                Ok(faulted) => {
                    ticket.returned.store(true, Ordering::Release);
                    drop(ticket);
                    self.wake.notify_all();
                    if faulted {
                        self.lock().keep_alive = false;
                        script.close();
                        self.close();
                        break;
                    }
                }
                Err(_) => {
                    self.lock().keep_alive = false;
                    script.close();
                    ticket.returned.store(true, Ordering::Release);
                    ticket.fault(ErrorCode::Internal);
                    drop(ticket);
                    self.close();
                    break;
                }
            }
        }
        script.close();
        if let Some(mut executor) = executor {
            executor.shutdown();
        }
    }

    fn invoke_wasm(
        &self,
        job: WasmJob,
        executor: &mut Option<Executor>,
        script: &mut ScriptExecutor,
    ) -> Result<Ready, ErrorCode> {
        let WasmJob {
            installation: (store, selected, trust),
            ticket,
            identity,
            invocation,
            action,
        } = job;
        ticket.check()?;
        let package = store
            .current(selected.id(), &trust)
            .map_err(|_| ErrorCode::Denied)?
            .ok_or(ErrorCode::StaleHandle)?;
        if !package.matches_selection(&selected) || !invocation.manifest_matches(package.manifest())
        {
            return Err(ErrorCode::StaleHandle);
        }
        ticket.check()?;
        let mut viewer_input = None;
        let completion = match action {
            Action::ScriptViewer(reader, token) => {
                viewer_input = Some(token);
                self.lock().active = Some((ticket.clone(), None));
                let locator = reader.locator().map(str::to_owned);
                let store_ref = store.clone();
                let selected_ref = selected.clone();
                let trust_ref = trust.clone();
                let identity_ref = identity.clone();
                invocation.exchange_viewer(|inv| {
                    let ctx = ScriptCallContext {
                        identity: &identity_ref,
                        owner: inv.registration(),
                        scope: inv.scope(),
                        selected: &selected_ref,
                        worker: inv.call().worker(),
                        cancel: inv.call().cancel_token(),
                        deadline: inv.call().deadline(),
                        grants: PermissionGrant::from_capabilities([
                            Capability::ReadSelectedResource,
                        ]),
                        limits: Limits::default(),
                        initial_media: BTreeMap::new(),
                    };
                    let execution = script
                        .open_viewer(&package, store_ref, trust_ref, &ctx, reader)
                        .map_err(|err| err.error_code())?;
                    encode_script_viewer_reply(
                        package.manifest().name.as_str(),
                        locator.as_deref(),
                        &execution.value.output,
                    )
                })
            }
            wasm_action => {
                let engine = match executor {
                    Some(engine) => engine,
                    None => executor.insert(Executor::new()?),
                };
                ticket.check()?;
                self.lock().active = Some((ticket.clone(), Some(engine.ticker())));
                match wasm_action {
                    Action::Command(Mode::PreviewNotifications) => {
                        engine.preview_notifications(&package, &trust, invocation)
                    }
                    Action::Command(Mode::ComparePhotos { .. } | Mode::DockPanel { .. }) => {
                        engine.open_panel(&package, &trust, invocation)
                    }
                    Action::Viewer(work, token) => {
                        viewer_input = Some(token);
                        engine.view_resource(&package, &trust, invocation, work, &store, &selected)
                    }
                    Action::ScriptViewer(..) => unreachable!(),
                }
            }
        };
        self.lock().active = None;
        if let Some(error) = completion.transport_error() {
            ticket.fault(error);
            return Err(error);
        }
        ticket.check()?;
        package.verify(&trust).map_err(|_| ErrorCode::Denied)?;
        if !store
            .selected(selected.id())
            .map_err(|_| ErrorCode::StaleHandle)?
            .is_some_and(|now| now.same_selection(&selected))
        {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(Ready {
            identity,
            selected,
            trust,
            completion,
            ticket,
            viewer_input,
        })
    }

    /// Returns `true` if the lane must fault and shut down after responding.
    fn invoke_script(&self, mut job: ScriptJob, script: &mut ScriptExecutor) -> bool {
        let ticket = job.ticket.clone();
        self.lock().active = Some((ticket.clone(), None));
        let precheck = (|| -> Result<crate::install::InstalledPackage, ScriptRuntimeError> {
            ticket.check()?;
            let (store, selected, trust) = &job.installation;
            let package = store
                .current(selected.id(), trust)
                .map_err(|_| ErrorCode::Denied)?
                .ok_or(ErrorCode::StaleHandle)?;
            if !package.matches_selection(selected)
                || !job.manifest_matches(package.manifest())
                || PackageEntry::from_manifest(package.manifest()) != Ok(PackageEntry::Script)
            {
                return Err(ErrorCode::StaleHandle.into());
            }
            ticket.check()?;
            Ok(package)
        })();
        let package = match precheck {
            Ok(pkg) => pkg,
            Err(err) => {
                {
                    let mut state = self.lock();
                    state.active = None;
                    state.last = Instant::now();
                }
                ticket.returned.store(true, Ordering::Release);
                let fault = err.should_fault_instance();
                if fault {
                    ticket.fault_script(err);
                } else {
                    match job.action {
                        ScriptAction::Command { .. } | ScriptAction::InvokeCallback { .. } => {
                            ticket.respond_script_command(Err(err));
                        }
                        ScriptAction::RenderPanel => ticket.respond_script_panel(Err(err)),
                        ScriptAction::Viewer { .. } => ticket.respond_script_viewer(Err(err)),
                    }
                }
                return fault;
            }
        };

        job.call.dispatched();
        let initial_media = MediaStateKey::from_scope(job.scope)
            .map(|key| {
                job.media_state
                    .snapshot(package.manifest().id.as_str(), key)
            })
            .unwrap_or_default();
        let (store, selected, trust) = job.installation.clone();
        let ctx = ScriptCallContext {
            identity: &job.identity,
            owner: &job.owner,
            scope: job.scope,
            selected: &selected,
            worker: job.call.call().worker(),
            cancel: job.call.call().cancel_token(),
            deadline: job.call.call().deadline(),
            grants: job.grants.clone(),
            limits: job.limits,
            initial_media,
        };

        match job.action {
            ScriptAction::Command { entry } => {
                let res = script
                    .run_command(&package, store.clone(), trust.clone(), &ctx, entry)
                    .and_then(|execution| {
                        verify_post_script(&ticket, &package, &store, &selected, &trust)?;
                        Ok(ScriptReady {
                            identity: job.identity,
                            owner: job.owner,
                            selected,
                            trust,
                            call: job.call.into_call(),
                            primary_access: job.primary_access,
                            extra_grants: job.extra_grants,
                            ticket: ticket.clone(),
                            callback_token: None,
                            viewer_input: None,
                            media_state: job.media_state,
                            execution: Some(execution),
                        })
                    });
                {
                    let mut state = self.lock();
                    state.active = None;
                    state.last = Instant::now();
                }
                ticket.returned.store(true, Ordering::Release);
                match res {
                    Ok(ready) => {
                        ticket.respond_script_command(Ok(ready));
                        false
                    }
                    Err(err) => {
                        let fault = err.should_fault_instance();
                        if fault {
                            ticket.fault_script(err);
                        } else {
                            ticket.respond_script_command(Err(err));
                        }
                        fault
                    }
                }
            }
            ScriptAction::RenderPanel => {
                let res = script
                    .render_panel(&package, store.clone(), trust.clone(), &ctx)
                    .and_then(|execution| {
                        verify_post_script(&ticket, &package, &store, &selected, &trust)?;
                        Ok(ScriptReady {
                            identity: job.identity,
                            owner: job.owner,
                            selected,
                            trust,
                            call: job.call.into_call(),
                            primary_access: job.primary_access,
                            extra_grants: job.extra_grants,
                            ticket: ticket.clone(),
                            callback_token: None,
                            viewer_input: None,
                            media_state: job.media_state,
                            execution: Some(execution),
                        })
                    });
                {
                    let mut state = self.lock();
                    state.active = None;
                    state.last = Instant::now();
                    if res.is_ok() {
                        state.keep_alive = true;
                    }
                }
                ticket.returned.store(true, Ordering::Release);
                match res {
                    Ok(ready) => {
                        ticket.respond_script_panel(Ok(ready));
                        false
                    }
                    Err(err) => {
                        let fault = err.should_fault_instance();
                        if fault {
                            ticket.fault_script(err);
                        } else {
                            ticket.respond_script_panel(Err(err));
                        }
                        fault
                    }
                }
            }
            ScriptAction::InvokeCallback { token, callback_id } => {
                let res = script
                    .invoke_callback(
                        &package,
                        store.clone(),
                        trust.clone(),
                        &ctx,
                        &token,
                        callback_id,
                    )
                    .and_then(|execution| {
                        verify_post_script(&ticket, &package, &store, &selected, &trust)?;
                        Ok(ScriptReady {
                            identity: job.identity,
                            owner: job.owner,
                            selected,
                            trust,
                            call: job.call.into_call(),
                            primary_access: job.primary_access,
                            extra_grants: job.extra_grants,
                            ticket: ticket.clone(),
                            callback_token: Some(token),
                            viewer_input: None,
                            media_state: job.media_state,
                            execution: Some(execution),
                        })
                    });
                {
                    let mut state = self.lock();
                    state.active = None;
                    state.last = Instant::now();
                }
                ticket.returned.store(true, Ordering::Release);
                match res {
                    Ok(ready) => {
                        ticket.respond_script_command(Ok(ready));
                        false
                    }
                    Err(err) => {
                        let fault = err.should_fault_instance();
                        if fault {
                            ticket.fault_script(err);
                        } else {
                            ticket.respond_script_command(Err(err));
                        }
                        fault
                    }
                }
            }
            ScriptAction::Viewer {
                reader,
                input_token,
            } => {
                let res = script
                    .open_viewer(&package, store.clone(), trust.clone(), &ctx, reader)
                    .and_then(|execution| {
                        verify_post_script(&ticket, &package, &store, &selected, &trust)?;
                        Ok(ScriptReady {
                            identity: job.identity,
                            owner: job.owner,
                            selected,
                            trust,
                            call: job.call.into_call(),
                            primary_access: job.primary_access,
                            extra_grants: job.extra_grants,
                            ticket: ticket.clone(),
                            callback_token: None,
                            viewer_input: Some(input_token),
                            media_state: job.media_state,
                            execution: Some(execution),
                        })
                    });
                {
                    let mut state = self.lock();
                    state.active = None;
                    state.last = Instant::now();
                }
                ticket.returned.store(true, Ordering::Release);
                match res {
                    Ok(ready) => {
                        ticket.respond_script_viewer(Ok(ready));
                        false
                    }
                    Err(err) => {
                        let fault = err.should_fault_instance();
                        if fault {
                            ticket.fault_script(err);
                        } else {
                            ticket.respond_script_viewer(Err(err));
                        }
                        fault
                    }
                }
            }
        }
    }
}

fn verify_post_script(
    ticket: &Ticket,
    package: &crate::install::InstalledPackage,
    store: &crate::install::InstallStore,
    selected: &SelectedRelease,
    trust: &crate::catalog::LocalTrust,
) -> Result<(), ScriptRuntimeError> {
    ticket.check()?;
    package.verify(trust).map_err(|_| ErrorCode::Denied)?;
    if !store
        .selected(selected.id())
        .map_err(|_| ErrorCode::StaleHandle)?
        .is_some_and(|now| now.same_selection(selected))
    {
        return Err(ErrorCode::StaleHandle.into());
    }
    Ok(())
}

fn encode_script_viewer_reply(
    fallback_title: &str,
    locator: Option<&str>,
    output: &crate::script::ViewerOutput,
) -> Result<Vec<u8>, ErrorCode> {
    let title = output
        .title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or(fallback_title)
        .to_owned();
    let text = output
        .blocks
        .iter()
        .map(|block| block.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let locator = locator.unwrap_or("page-1").to_owned();
    let result = ViewerResult::Display {
        title,
        text,
        locator,
        previous: None,
        next: None,
    };
    result.validate().map_err(|_| ErrorCode::InvalidArgument)?;
    let reply = Reply::Ok {
        ok: vec![HostCommand::ViewerResult {
            request_id: Id(1),
            result,
        }],
    };
    bounded_json::encode(&reply, MESSAGE_LIMIT).map_err(|_| ErrorCode::QuotaExceeded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::ReplySlot;
    use iris_base::rt::Deadline;

    #[test]
    fn queued_deadline_releases_the_waiter_without_faulting_the_worker() {
        let worker = CancelToken::new();
        let (clock, _receiver) = Clock::new(worker.clone(), Arc::new(AtomicBool::new(false)));
        let (send, result) = async_channel::bounded(1);
        let ticket = Arc::new(Ticket {
            deadline: Deadline::after(Duration::from_millis(20)),
            worker: worker.clone(),
            cancel: CancelToken::new(),
            returned: false.into(),
            send: Mutex::new(Some(ReplySlot::Wasm(send))),
        });
        clock.lock().tickets.push(Arc::downgrade(&ticket));
        let (done, wait) = std::sync::mpsc::sync_channel(1);
        let _registration = ticket
            .cancel
            .register_callback(Arc::new(move || {
                let _ = done.try_send(());
            }))
            .unwrap();
        let timer = clock.clone();
        let handle = spawn_thread(ThreadRole::WasmEpochTimer, move || timer.watch()).unwrap();
        let notified = wait.recv_timeout(Duration::from_secs(3));
        clock.close();
        handle.join().unwrap();
        assert!(notified.is_ok());
        assert!(matches!(result.try_recv(), Ok(Err(ErrorCode::Timeout))));
        assert!(!worker.is_cancelled());
    }

    #[test]
    fn expiry_reaches_a_buffered_receipts_reader_even_if_the_consumer_never_polls() {
        let worker = CancelToken::new();
        let (clock, _receiver) = Clock::new(worker.clone(), Arc::new(AtomicBool::new(false)));
        let ticket = Arc::new(Ticket {
            deadline: Deadline::at(Instant::now()),
            worker: worker.clone(),
            cancel: worker.child().unwrap(),
            returned: true.into(),
            send: Mutex::new(None),
        });
        let io = ticket.cancel.child().unwrap();
        let (done, wait) = std::sync::mpsc::sync_channel(1);
        let _registration = io
            .register_callback(Arc::new(move || {
                let _ = done.try_send(());
            }))
            .unwrap();
        clock.lock().tickets.push(Arc::downgrade(&ticket));
        let timer = clock.clone();
        let handle = spawn_thread(ThreadRole::WasmEpochTimer, move || timer.watch()).unwrap();
        let expired = wait.recv_timeout(Duration::from_secs(3));
        clock.close();
        handle.join().unwrap();
        assert!(expired.is_ok());
        assert!(io.is_cancelled());
        assert!(!worker.is_cancelled());
    }

    #[test]
    fn idle_reclamation_preserves_the_authorization_for_the_next_request() {
        let worker = CancelToken::new();
        let (clock, receiver) = Clock::new(worker.clone(), Arc::new(AtomicBool::new(false)));
        clock.lock().last = Instant::now() - IDLE;
        clock.watch();
        assert!(receiver.is_closed());
        assert!(!worker.is_cancelled());
    }
}
