//! One serial worker per active grant holder, never per catalog entry.
//! The epoch clock also releases waiters while another invocation is busy.
use super::{
    Action, CAPACITY, ErrorCode, Job, Mode, Ready, ReplySlot, SelectedRelease, Session, SessionId,
    Ticket, WasmJob,
    script::{ScriptAction, ScriptJob, ScriptReady},
};
use crate::{
    Capability,
    install::{InstallStore, InstalledPackage},
    manifest::PackageEntry,
    script::{
        Limits, MediaStateKey, PermissionGrant, ScriptCallContext, ScriptExecution, ScriptExecutor,
        ScriptRuntimeError, ScriptSessionToken,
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
        let control = match spawn_thread_named(ThreadRole::PluginPoolWorker, "control", move || {
            commands.run(receiver, closed);
        }) {
            Ok(handle) => handle,
            Err(_) => {
                clock.close();
                let _ = timer.join();
                return Err(ErrorCode::Internal);
            }
        };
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

    #[cfg(test)]
    pub(super) fn keep_alive(&self) -> bool {
        self.clock.lock().keep_alive
    }

    #[cfg(test)]
    pub(super) fn expire_idle_for_test(&self) {
        let mut state = self.clock.lock();
        state.last = Instant::now()
            .checked_sub(IDLE + Duration::from_secs(1))
            .unwrap_or(state.last);
        drop(state);
        self.clock.wake.notify_all();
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
            // user's session, but neither retains a Wasm guest. Live script
            // panels and overlay command state end with their owning grant.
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
                    ticket.fail(ErrorCode::Cancelled, false);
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
                    ticket.fail(error, expired_running);
                    ticket.cancel.cancel();
                }
            }
            if let Some((_, Some(timer))) = active {
                timer.tick();
            }
        }
    }

    fn finish_active(&self, keep_alive: Option<bool>) {
        let mut state = self.lock();
        state.active = None;
        state.last = Instant::now();
        if let Some(keep) = keep_alive {
            state.keep_alive = keep;
        }
    }

    fn run(&self, receiver: Receiver<Job>, script_closed: Arc<AtomicBool>) {
        let mut executor = None;
        let mut script = ScriptExecutor::new(script_closed);
        let mut cached_package: Option<InstalledPackage> = None;
        while let Ok(job) = receiver.recv_blocking() {
            let ticket = job.ticket().clone();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match job {
                Job::Wasm(wasm_job) => {
                    let is_overlay =
                        matches!(wasm_job.action, Action::Command(Mode::Overlay { .. }));
                    let reply = self.invoke_wasm(
                        *wasm_job,
                        &mut executor,
                        &mut script,
                        &mut cached_package,
                    );
                    let keep_alive = is_overlay
                        .then(|| {
                            reply
                                .as_ref()
                                .ok()
                                .map(|ready| ready.completion.has_visible_overlay())
                        })
                        .flatten();
                    self.finish_active(keep_alive);
                    ticket.returned.store(true, Ordering::Release);
                    ticket.send_with(|slot| {
                        if let ReplySlot::Wasm(send) = slot {
                            let _ = send.try_send(reply);
                        }
                    });
                    false
                }
                Job::Script(script_job) => {
                    self.invoke_script(*script_job, &mut script, &mut cached_package)
                }
            }));
            self.finish_active(None);
            ticket.returned.store(true, Ordering::Release);
            let faulted = match outcome {
                Ok(faulted) => faulted,
                Err(_) => {
                    ticket.fail(ErrorCode::Internal, true);
                    true
                }
            };
            drop(ticket);
            if faulted {
                self.lock().keep_alive = false;
                script.close();
                self.close();
                break;
            }
            self.wake.notify_all();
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
        cached_package: &mut Option<InstalledPackage>,
    ) -> Result<Ready, ErrorCode> {
        let WasmJob {
            installation: (store, selected, trust),
            ticket,
            identity,
            invocation,
            action,
        } = job;
        ticket.check()?;
        let package = load_verified_package(cached_package, &store, &selected, &trust)?;
        if !invocation.manifest_matches(package) {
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
                        .open_viewer(package, store_ref, trust_ref, &ctx, reader)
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
                        engine.preview_notifications(package, &trust, invocation)
                    }
                    Action::Command(Mode::Overlay { .. }) => {
                        engine.render_overlay(package, &trust, invocation)
                    }
                    Action::Command(Mode::ComparePhotos { .. } | Mode::DockPanel { .. }) => {
                        engine.open_panel(package, &trust, invocation)
                    }
                    Action::Viewer(work, token) => {
                        viewer_input = Some(token);
                        engine.view_resource(package, &trust, invocation, work, &store, &selected)
                    }
                    Action::ScriptViewer(..) => unreachable!(),
                }
            }
        };
        self.lock().active = None;
        if let Some(error) = completion.transport_error() {
            ticket.fail(error, true);
            return Err(error);
        }
        verify_post_execution(&ticket, package, &store, &selected, &trust)?;
        Ok(Ready {
            identity,
            selected,
            trust,
            completion,
            ticket,
            viewer_input,
        })
    }

    fn finish_script_err(&self, ticket: &Ticket, err: ScriptRuntimeError, fault: bool) -> bool {
        self.finish_active(None);
        ticket.returned.store(true, Ordering::Release);
        ticket.fail(err, fault);
        fault
    }

    fn finish_script<T>(
        &self,
        job: &ScriptJob,
        package: &InstalledPackage,
        tokens: (Option<ScriptSessionToken>, Option<CancelToken>),
        res: Result<ScriptExecution<T>, ScriptRuntimeError>,
        keep_alive_on_ok: Option<bool>,
        respond: impl FnOnce(ReplySlot, Result<ScriptReady<T>, ScriptRuntimeError>),
    ) -> bool {
        let execution = match res {
            Ok(execution) => execution,
            Err(err) => {
                let fault = err.should_fault_lane() || job.ticket.worker.is_cancelled();
                return self.finish_script_err(&job.ticket, err, fault);
            }
        };
        let (store, selected, trust) = &job.installation;
        if let Err(err) = verify_post_execution(&job.ticket, package, store, selected, trust) {
            return self.finish_script_err(
                &job.ticket,
                err.into(),
                job.ticket.worker.is_cancelled(),
            );
        }
        let ready = ScriptReady {
            identity: job.identity.clone(),
            owner: job.owner.clone(),
            selected: selected.clone(),
            trust: trust.clone(),
            call: job.call.clone(),
            primary_access: job.primary_access,
            extra_grants: job.extra_grants.clone(),
            ticket: job.ticket.clone(),
            callback_token: tokens.0,
            viewer_input: tokens.1,
            media_state: job.media_state.clone(),
            execution: Some(execution),
        };
        self.finish_active(keep_alive_on_ok);
        job.ticket.returned.store(true, Ordering::Release);
        job.ticket.send_with(|slot| respond(slot, Ok(ready)));
        false
    }

    /// Returns `true` if the lane must fault and shut down after responding.
    fn invoke_script(
        &self,
        mut job: ScriptJob,
        script: &mut ScriptExecutor,
        cached_package: &mut Option<InstalledPackage>,
    ) -> bool {
        let ticket = job.ticket.clone();
        let package = match precheck_script_job(&ticket, &job, cached_package) {
            Ok(pkg) => pkg,
            Err(err) => return self.finish_script_err(&ticket, err, ticket.worker.is_cancelled()),
        };
        self.lock().active = Some((ticket.clone(), None));
        job.dispatched = true;
        let initial_media = if job.grants.allows_media_state() {
            MediaStateKey::from_scope(job.scope)
                .map(|key| {
                    job.media_state
                        .snapshot(package.manifest().id.as_str(), key)
                })
                .unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        let (store, selected, trust) = job.installation.clone();
        let ctx = ScriptCallContext {
            identity: &job.identity,
            owner: &job.owner,
            scope: job.scope,
            selected: &selected,
            worker: job.call.worker(),
            cancel: job.call.cancel_token(),
            deadline: job.call.deadline(),
            grants: job.grants.clone(),
            limits: job.limits,
            initial_media,
        };
        match std::mem::replace(&mut job.action, ScriptAction::RenderPanel) {
            ScriptAction::Source(input) => self.finish_script(
                &job,
                package,
                (None, None),
                script.browse(package, store, trust, &ctx, input),
                None,
                |s, r| {
                    if let ReplySlot::ScriptSource(tx) = s {
                        let _ = tx.try_send(r);
                    }
                },
            ),
            ScriptAction::Command { entry } => self.finish_script(
                &job,
                package,
                (None, None),
                script.run_command(package, store, trust, &ctx, entry),
                None,
                |s, r| {
                    if let ReplySlot::ScriptCommand(tx) = s {
                        let _ = tx.try_send(r);
                    }
                },
            ),
            ScriptAction::RenderPanel => self.finish_script(
                &job,
                package,
                (None, None),
                script.render_panel(package, store, trust, &ctx),
                Some(true),
                |s, r| {
                    if let ReplySlot::ScriptPanel(tx) = s {
                        let _ = tx.try_send(r);
                    }
                },
            ),
            ScriptAction::InvokeCallback { token, callback_id } => {
                let res = script.invoke_callback(package, store, trust, &ctx, &token, callback_id);
                self.finish_script(&job, package, (Some(token), None), res, None, |s, r| {
                    if let ReplySlot::ScriptCommand(tx) = s {
                        let _ = tx.try_send(r);
                    }
                })
            }
            ScriptAction::Viewer {
                reader,
                input_token,
            } => self.finish_script(
                &job,
                package,
                (None, Some(input_token)),
                script.open_viewer(package, store, trust, &ctx, reader),
                None,
                |s, r| {
                    if let ReplySlot::ScriptViewer(tx) = s {
                        let _ = tx.try_send(r);
                    }
                },
            ),
        }
    }
}

fn precheck_script_job<'a>(
    ticket: &Ticket,
    job: &ScriptJob,
    cached_package: &'a mut Option<InstalledPackage>,
) -> Result<&'a InstalledPackage, ScriptRuntimeError> {
    ticket.check()?;
    let (store, selected, trust) = &job.installation;
    let package = load_verified_package(cached_package, store, selected, trust)?;
    if !job.manifest_matches(package)
        || PackageEntry::from_manifest(package.manifest()) != Ok(PackageEntry::Script)
    {
        return Err(ErrorCode::StaleHandle.into());
    }
    ticket.check()?;
    Ok(package)
}

fn load_verified_package<'a>(
    cache: &'a mut Option<InstalledPackage>,
    store: &InstallStore,
    selected: &SelectedRelease,
    trust: &crate::catalog::LocalTrust,
) -> Result<&'a InstalledPackage, ErrorCode> {
    let reuse = cache
        .as_ref()
        .is_some_and(|pkg| store.verify_cached(pkg, selected, trust).is_ok());
    if !reuse {
        *cache = None;
        let loaded = store
            .current(selected.id(), trust)
            .map_err(|_| ErrorCode::Denied)?
            .ok_or(ErrorCode::StaleHandle)?;
        if !loaded.matches_selection(selected) {
            return Err(ErrorCode::StaleHandle);
        }
        *cache = Some(loaded);
    }
    Ok(cache.as_ref().expect("verified cached package"))
}

fn verify_post_execution(
    ticket: &Ticket,
    package: &InstalledPackage,
    store: &InstallStore,
    selected: &SelectedRelease,
    trust: &crate::catalog::LocalTrust,
) -> Result<(), ErrorCode> {
    ticket.check()?;
    package.verify(trust).map_err(|_| ErrorCode::Denied)?;
    if !store
        .selected(selected.id())
        .map_err(|_| ErrorCode::StaleHandle)?
        .is_some_and(|now| now.same_selection(selected))
    {
        return Err(ErrorCode::StaleHandle);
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
    let total_text = output
        .blocks
        .iter()
        .fold(0usize, |acc, b| acc.saturating_add(b.text.len()))
        .saturating_add(output.blocks.len().saturating_sub(1).saturating_mul(2));
    if total_text > MESSAGE_LIMIT {
        return Err(ErrorCode::QuotaExceeded);
    }
    let mut text = String::with_capacity(total_text);
    for (i, block) in output.blocks.iter().enumerate() {
        if i > 0 {
            text.push_str("\n\n");
        }
        text.push_str(&block.text);
    }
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
