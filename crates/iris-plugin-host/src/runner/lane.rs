//! One serial worker per active grant holder, never per catalog entry.
//! The epoch clock also releases waiters while another invocation is busy.
use super::{
    Action, CAPACITY, ErrorCode, Job, Mode, Ready, SelectedRelease, Session, SessionId, Ticket,
};
use crate::wasm::{Executor, Ticker};
use async_channel::{Receiver, Sender};
use iris_base::rt::{CancelToken, ThreadRole, spawn_thread, spawn_thread_named};
use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak, atomic::Ordering},
    thread::JoinHandle,
    time::{Duration, Instant},
};

const IDLE: Duration = Duration::from_secs(30);
const EPOCH: Duration = Duration::from_millis(10);

pub(super) struct Lane {
    identity: SessionId,
    selected: SelectedRelease,
    clock: Arc<Clock>,
    timer: JoinHandle<()>,
    control: JoinHandle<()>,
}

impl Lane {
    pub(super) fn start(
        identity: SessionId,
        selected: SelectedRelease,
        worker: CancelToken,
    ) -> Result<Self, ErrorCode> {
        let (clock, receiver) = Clock::new(worker);
        let alarm = clock.clone();
        let timer = spawn_thread(ThreadRole::WasmEpochTimer, move || alarm.watch())
            .map_err(|_| ErrorCode::Internal)?;
        let commands = clock.clone();
        let control = spawn_thread_named(ThreadRole::PluginPoolWorker, "control", move || {
            commands.run(receiver);
        })
        .map_err(|_| {
            clock.close();
            ErrorCode::Internal
        })?;
        Ok(Self {
            identity,
            selected,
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

    pub(super) fn finished(&self) -> bool {
        self.control.is_finished() && self.timer.is_finished()
    }

    pub(super) fn stop(&self) {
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
        if !job.ticket.worker.same_token(&self.0.worker) {
            return Err(ErrorCode::StaleHandle);
        }
        let ticket = Arc::downgrade(&job.ticket);
        let one_shot = matches!(
            job.action,
            Action::Viewer(..) | Action::Command(Mode::ComparePhotos { .. })
        );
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
    state: Mutex<State>,
    wake: Condvar,
}

struct State {
    tickets: Vec<Weak<Ticket>>,
    active: Option<(Arc<Ticket>, Ticker)>,
    reserved: bool,
    one_shot: bool,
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
    fn new(worker: CancelToken) -> (Arc<Self>, Receiver<Job>) {
        let (sender, receiver) = async_channel::bounded(CAPACITY);
        let clock = Arc::new(Self {
            sender,
            worker,
            state: Mutex::new(State {
                tickets: Vec::new(),
                active: None,
                reserved: false,
                one_shot: false,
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
            // A displayed viewer page and a mounted comparison retain the
            // user's session, but neither retains a guest. Return the two
            // threads once the last receipt has been consumed or discarded.
            if self.worker.is_cancelled() || (idle && (state.one_shot || left.is_zero())) {
                self.sender.close();
            }
            if self.sender.is_closed() {
                let active = state.active.clone();
                let waiting = std::mem::take(&mut state.tickets);
                drop(state);
                if let Some((_, ticker)) = active {
                    ticker.stop();
                }
                for ticket in waiting.iter().filter_map(Weak::upgrade) {
                    ticket.respond(Err(ErrorCode::Cancelled));
                }
                return;
            }
            let (state, _) = self
                .wake
                .wait_timeout(state, if idle { left } else { EPOCH })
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
                        ticket.respond(Err(error));
                    }
                    ticket.cancel.cancel();
                }
            }
            if let Some((_, timer)) = active {
                timer.tick();
            }
        }
    }

    fn run(&self, receiver: Receiver<Job>) {
        let mut executor = None;
        while let Ok(job) = receiver.recv_blocking() {
            let ticket = job.ticket.clone();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.invoke(job, &mut executor)
            }));
            {
                let mut state = self.lock();
                state.active = None;
                state.last = Instant::now();
            }
            match result {
                Ok(reply) => {
                    ticket.respond(reply);
                    ticket.returned.store(true, Ordering::Release);
                }
                Err(_) => {
                    ticket.fault(ErrorCode::Internal);
                    self.close();
                    break;
                }
            }
        }
        if let Some(mut executor) = executor {
            executor.shutdown();
        }
    }

    fn invoke(&self, job: Job, executor: &mut Option<Executor>) -> Result<Ready, ErrorCode> {
        let Job {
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
        let engine = match executor {
            Some(engine) => engine,
            None => executor.insert(Executor::new()?),
        };
        ticket.check()?;
        self.lock().active = Some((ticket.clone(), engine.ticker()));
        let mut viewer_input = None;
        let completion = match action {
            Action::Command(Mode::PreviewNotifications) => {
                engine.preview_notifications(&package, &trust, invocation)
            }
            Action::Command(Mode::ComparePhotos { .. }) => {
                engine.compare_photos(&package, &trust, invocation)
            }
            Action::Viewer(work, token) => {
                viewer_input = Some(token);
                engine.view_resource(&package, &trust, invocation, work, &store, &selected)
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_base::rt::Deadline;

    #[test]
    fn queued_deadline_releases_the_waiter_without_faulting_the_worker() {
        let worker = CancelToken::new();
        let (clock, _receiver) = Clock::new(worker.clone());
        let (send, result) = async_channel::bounded(1);
        let ticket = Arc::new(Ticket {
            deadline: Deadline::after(Duration::from_millis(20)),
            worker: worker.clone(),
            cancel: CancelToken::new(),
            returned: false.into(),
            send: Mutex::new(Some(send)),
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
        let (clock, _receiver) = Clock::new(worker.clone());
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
        let (clock, receiver) = Clock::new(worker.clone());
        clock.lock().last = Instant::now() - IDLE;
        clock.watch();
        assert!(receiver.is_closed());
        assert!(!worker.is_cancelled());
    }
}
